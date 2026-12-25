//! Power Options — plans, idle timeouts, buttons and lid, hibernation, battery health
//! and reports, and session actions. State is read by background loaders and every
//! change goes through one `Job`, after which the real state is read again.

use std::ffi::c_void;
use std::time::Duration;

use eframe::egui::{Align, Button, Layout, RichText, Ui, vec2};

use crate::modules::Module;
use crate::sys::{self, Hive, Job, Loader};
use crate::ui_kit::*;

const ULTIMATE_GUID: &str = "e9a42b02-d5df-448d-aa00-03f14749eb61";
const ULTIMATE_NAME: &str = "Ultimate Performance";
const SESSION_POWER_KEY: &str = r"SYSTEM\CurrentControlSet\Control\Session Manager\Power";
const POLICY_KEY: &str = r"SOFTWARE\Policies\Microsoft\Windows\System";
const COMBO_WIDTH: f32 = 128.0;

// ---------------------------------------------------------------- data

pub(super) struct Plan {
    pub guid: String,
    pub name: String,
    pub active: bool,
}

struct Battery {
    percent: u32,
    status: u32,
    /// Estimated minutes left; Windows only knows this while running on battery.
    minutes_left: Option<u32>,
}

struct Health {
    design_mwh: u32,
    full_mwh: u32,
    cycles: Option<u32>,
    maker: String,
}

/// A power setting of the active plan that this page can change.
#[derive(Clone, Copy, PartialEq)]
enum Setting {
    DisplayOff,
    Sleep,
    Hibernate,
    PowerButton,
    SleepButton,
    Lid,
    BatterySaver,
}

const SETTINGS: [Setting; 7] = [
    Setting::DisplayOff,
    Setting::Sleep,
    Setting::Hibernate,
    Setting::PowerButton,
    Setting::SleepButton,
    Setting::Lid,
    Setting::BatterySaver,
];

impl Setting {
    /// powercfg aliases of the subgroup and the setting.
    fn alias(self) -> (&'static str, &'static str) {
        match self {
            Self::DisplayOff => ("SUB_VIDEO", "VIDEOIDLE"),
            Self::Sleep => ("SUB_SLEEP", "STANDBYIDLE"),
            Self::Hibernate => ("SUB_SLEEP", "HIBERNATEIDLE"),
            Self::PowerButton => ("SUB_BUTTONS", "PBUTTONACTION"),
            Self::SleepButton => ("SUB_BUTTONS", "SBUTTONACTION"),
            Self::Lid => ("SUB_BUTTONS", "LIDACTION"),
            Self::BatterySaver => ("SUB_ENERGYSAVER", "ESBATTTHRESHOLD"),
        }
    }

    /// Name used by `powercfg /change`, for the idle timeouts only.
    fn timeout_name(self) -> Option<&'static str> {
        match self {
            Self::DisplayOff => Some("monitor-timeout"),
            Self::Sleep => Some("standby-timeout"),
            Self::Hibernate => Some("hibernate-timeout"),
            _ => None,
        }
    }
}

/// Timeouts are in seconds (0 = never); the others are powercfg option numbers.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Pair {
    plugged_in: u32,
    on_battery: u32,
}

#[derive(Clone, Copy, Default)]
struct Caps {
    lid: bool,
    sleep_button: bool,
    /// Classic S3 sleep.
    s3: bool,
    hibernate_supported: bool,
    hibernate_on: bool,
    /// Modern Standby: the PC sleeps by switching its screen off.
    modern_standby: bool,
}

struct Info {
    plans: Vec<Plan>,
    batteries: Vec<Battery>,
    values: [Option<Pair>; SETTINGS.len()],
    caps: Caps,
    fast_startup: bool,
    fast_startup_managed: bool,
}

impl Info {
    fn value(&self, s: Setting) -> Option<Pair> {
        self.values[s as usize]
    }
}

fn load() -> Info {
    let mut script = String::from("'#plans';powercfg /list;");
    for (i, s) in SETTINGS.iter().enumerate() {
        // /qh also lists settings hidden from the classic dialog (buttons, lid, saver).
        let (group, name) = s.alias();
        script.push_str(&format!("'#{i}';powercfg /qh SCHEME_CURRENT {group} {name};"));
    }
    script.push_str(
        "'#battery';Get-CimInstance Win32_Battery | ForEach-Object { \
         \"$($_.EstimatedChargeRemaining)|$($_.BatteryStatus)|$($_.EstimatedRunTime)\" }",
    );
    let mut info = parse(&sys::ps(&script));
    info.caps = read_caps();
    let policy = sys::reg_u32(Hive::Machine, POLICY_KEY, "HiberbootEnabled");
    info.fast_startup_managed = policy.is_some();
    info.fast_startup = policy
        .or_else(|| sys::reg_u32(Hive::Machine, SESSION_POWER_KEY, "HiberbootEnabled"))
        .is_some_and(|v| v != 0);
    info
}

/// powercfg's wording is translated, so only GUIDs, brackets, `*` and hex numbers are used.
fn parse(out: &str) -> Info {
    let mut info = Info {
        plans: Vec::new(),
        batteries: Vec::new(),
        values: [None; SETTINGS.len()],
        caps: Caps::default(),
        fast_startup: false,
        fast_startup_managed: false,
    };
    let mut hex: [Vec<u32>; SETTINGS.len()] = Default::default();
    let mut part = "";
    for line in out.lines().map(str::trim) {
        if let Some(name) = line.strip_prefix('#') {
            part = name;
            continue;
        }
        match part {
            "plans" => info.plans.extend(parse_plan(line)),
            "battery" => info.batteries.extend(parse_battery(line)),
            _ => {
                if let Some(values) = part.parse().ok().and_then(|i: usize| hex.get_mut(i)) {
                    values.extend(trailing_hex(line));
                }
            }
        }
    }
    for (i, values) in hex.iter().enumerate() {
        info.values[i] = pair(SETTINGS[i], values);
    }
    info
}

/// `Power Scheme GUID: 381b4222-…  (Balanced) *`
pub(super) fn parse_plan(line: &str) -> Option<Plan> {
    let guid = line.split_whitespace().find(|w| {
        w.len() == 36
            && w.matches('-').count() == 4
            && w.chars().all(|c| c == '-' || c.is_ascii_hexdigit())
    })?;
    let rest = line.split_once(guid)?.1.trim_end();
    let name = match (rest.find('('), rest.rfind(')')) {
        (Some(a), Some(b)) if a + 1 < b => rest[a + 1..b].trim(),
        _ => "Unnamed plan",
    };
    Some(Plan { guid: guid.to_string(), name: name.to_string(), active: rest.ends_with('*') })
}

fn trailing_hex(line: &str) -> Option<u32> {
    let hex = line.split_whitespace().next_back()?.strip_prefix("0x")?;
    u32::from_str_radix(hex, 16).ok()
}

/// The last two numbers of a query are the plugged-in and on-battery values.
fn pair(setting: Setting, values: &[u32]) -> Option<Pair> {
    let [.., plugged_in, on_battery] = *values else { return None };
    // Windows also stores "never" as a timeout of many years.
    let fix = |v: u32| {
        if setting.timeout_name().is_some() && v > 60 * 60 * 24 * 365 { 0 } else { v }
    };
    Some(Pair { plugged_in: fix(plugged_in), on_battery: fix(on_battery) })
}

fn parse_battery(line: &str) -> Option<Battery> {
    let mut parts = line.split('|').map(|p| p.trim().parse::<u32>().ok());
    let percent = parts.next()??.min(100);
    let status = parts.next().flatten().unwrap_or(0);
    // Windows reports a huge placeholder when it has no estimate.
    let minutes_left = parts.next().flatten().filter(|m| (1..6000).contains(m));
    Some(Battery { percent, status, minutes_left })
}

/// Design capacity is often missing from WMI, but powercfg's own report always has it.
fn load_health() -> Vec<Health> {
    let out = sys::ps(
        "if(Get-CimInstance Win32_Battery){\
         $f=Join-Path $env:TEMP \"rcp-battery-$PID.xml\";\
         powercfg /batteryreport /xml /output $f | Out-Null;\
         $x=New-Object Xml.XmlDocument;$x.Load($f);\
         $x.BatteryReport.Batteries.Battery | ForEach-Object { \
         \"$($_.DesignCapacity)|$($_.FullChargeCapacity)|$($_.CycleCount)|$($_.Manufacturer) $($_.Id)\" };\
         Remove-Item -LiteralPath $f}",
    );
    out.lines()
        .filter_map(|line| {
            let f: Vec<&str> = line.split('|').map(str::trim).collect();
            let [design, full, cycles, maker] = f[..] else { return None };
            Some(Health {
                design_mwh: design.parse().ok().filter(|v| *v > 0)?,
                full_mwh: full.parse().ok()?,
                cycles: cycles.parse().ok().filter(|v| *v > 0),
                maker: maker.to_string(),
            })
        })
        .collect()
}

// ---------------------------------------------------------------- Windows calls

#[link(name = "ntdll")]
unsafe extern "system" {
    fn NtPowerInformation(
        level: i32,
        input: *const c_void,
        input_len: u32,
        output: *mut c_void,
        output_len: u32,
    ) -> i32;
}

#[link(name = "user32")]
unsafe extern "system" {
    fn PostMessageW(hwnd: *mut c_void, msg: u32, wparam: usize, lparam: isize) -> i32;
}

/// What the hardware can do (SYSTEM_POWER_CAPABILITIES; one byte per flag).
fn read_caps() -> Caps {
    const SYSTEM_POWER_CAPABILITIES: i32 = 4;
    const SIZE: usize = 76;
    let mut raw = [0u32; SIZE / 4];
    // SAFETY: the output buffer is 4-aligned and exactly as long as the length passed.
    let status = unsafe {
        NtPowerInformation(
            SYSTEM_POWER_CAPABILITIES,
            std::ptr::null(),
            0,
            raw.as_mut_ptr().cast(),
            SIZE as u32,
        )
    };
    if status != 0 {
        return Caps::default();
    }
    let flag = |i: usize| raw[i / 4].to_le_bytes()[i % 4] != 0;
    Caps {
        sleep_button: flag(1),
        lid: flag(2),
        s3: flag(5),
        hibernate_supported: flag(6),
        hibernate_on: flag(6) && flag(8),
        modern_standby: flag(20),
    }
}

/// Ask every window to switch the screen off. BLOCKS briefly, so that letting go of the
/// mouse button after the click doesn't wake the screen again — use inside a `Job`.
pub(super) fn turn_off_display() -> Result<(), String> {
    const HWND_BROADCAST: usize = 0xffff;
    const WM_SYSCOMMAND: u32 = 0x112;
    const SC_MONITORPOWER: usize = 0xF170;
    std::thread::sleep(Duration::from_millis(900));
    // SAFETY: posts a message that carries no pointers.
    let sent =
        unsafe { PostMessageW(HWND_BROADCAST as *mut c_void, WM_SYSCOMMAND, SC_MONITORPOWER, 2) };
    if sent == 0 { Err("Windows did not accept the request".into()) } else { Ok(()) }
}

fn powercfg(args: &[&str]) -> Result<String, String> {
    sys::run_result("powercfg.exe", args)
        .map_err(|e| e.lines().next().unwrap_or("powercfg failed").to_string())
}

pub(super) fn set_active(guid: &str) -> Result<(), String> {
    powercfg(&["/setactive", guid])?;
    let now = sys::run("powercfg.exe", &["/getactivescheme"]);
    if now.to_ascii_lowercase().contains(&guid.to_ascii_lowercase()) {
        Ok(())
    } else {
        Err("Windows didn't switch the plan. It may be managed by your organisation.".into())
    }
}

fn read_setting(s: Setting) -> Option<Pair> {
    let (group, name) = s.alias();
    let out = sys::run("powercfg.exe", &["/qh", "SCHEME_CURRENT", group, name]);
    pair(s, &out.lines().filter_map(trailing_hex).collect::<Vec<_>>())
}

fn write_setting(s: Setting, on_battery: bool, value: u32) -> Result<String, String> {
    let source = if on_battery { "dc" } else { "ac" };
    if let Some(name) = s.timeout_name() {
        let minutes = (value / 60).to_string();
        powercfg(&["/change", &format!("{name}-{source}"), &minutes])?;
    } else {
        let (group, name) = s.alias();
        let verb = format!("/set{source}valueindex");
        powercfg(&[&verb, "SCHEME_CURRENT", group, name, &value.to_string()])?;
        powercfg(&["/setactive", "SCHEME_CURRENT"])?;
    }
    let now = read_setting(s).map(|p| if on_battery { p.on_battery } else { p.plugged_in });
    if now == Some(value) {
        Ok("Power setting saved".into())
    } else {
        Err("Windows kept the old value. It may be managed by your organisation.".into())
    }
}

/// Copy `base` and give the copy its own name. Returns nothing half-made on failure.
fn create_plan(base: &str, name: &str) -> Result<(), String> {
    let out = powercfg(&["/duplicatescheme", base])?;
    let guid = out
        .lines()
        .find_map(parse_plan)
        .ok_or("Windows did not create the plan")?
        .guid;
    powercfg(&["/changename", &guid, name]).map(drop).inspect_err(|_| {
        let _ = powercfg(&["/delete", &guid]);
    })
}

fn set_hibernation(on: bool) -> Result<String, String> {
    let word = if on { "on" } else { "off" };
    sys::ps_elevated(&format!(
        "$o = & powercfg.exe /hibernate {word} | Out-String\r\n\
         if ($LASTEXITCODE -ne 0) {{ throw \"Windows could not turn hibernation {word}. $o\".Trim() }}"
    ))?;
    if read_caps().hibernate_on == on {
        Ok(format!("Hibernation is {word}"))
    } else {
        Err(format!("Windows could not turn hibernation {word}"))
    }
}

fn set_fast_startup(on: bool) -> Result<String, String> {
    sys::ps_elevated(&format!(
        "Set-ItemProperty -LiteralPath 'HKLM:\\{SESSION_POWER_KEY}' -Name HiberbootEnabled -Type DWord -Value {}",
        u32::from(on)
    ))?;
    Ok(format!("Fast startup is {}", if on { "on" } else { "off" }))
}

/// Path for a report the user is about to open; an older one is replaced.
fn report_path(name: &str) -> Result<String, String> {
    let dir = std::env::temp_dir().join("RustControlPanel");
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    Ok(dir.join(format!("{name}-{stamp}.html")).display().to_string())
}

fn open_report(path: &str) -> Result<String, String> {
    if !std::path::Path::new(path).exists() {
        return Err("Windows did not write the report".into());
    }
    sys::spawn("explorer.exe", &[path]);
    Ok("Report opened in your browser".into())
}

fn battery_report() -> Result<String, String> {
    let path = report_path("battery-report")?;
    powercfg(&["/batteryreport", "/output", &path])?;
    open_report(&path)
}

fn energy_report() -> Result<String, String> {
    let path = report_path("energy-report")?;
    // The exit code also reflects problems found, so the file is what counts.
    sys::ps_elevated(&format!(
        "& powercfg.exe /energy /duration 60 /output '{}' | Out-Null",
        sys::psq(&path)
    ))?;
    open_report(&path)
}

fn sleep_now(caps: Caps) -> Result<String, String> {
    if caps.s3 || !caps.modern_standby {
        sys::ps_result(
            "Add-Type -AssemblyName System.Windows.Forms;\
             if (-not [Windows.Forms.Application]::SetSuspendState('Suspend', $false, $false)) \
             { throw 'Windows refused to sleep' }",
        )?;
    } else {
        turn_off_display()?;
    }
    Ok("Sleep requested".into())
}

// ---------------------------------------------------------------- text

/// Shared by timeouts and battery estimates.
fn minutes_text(minutes: u32) -> String {
    match (minutes / 60, minutes % 60) {
        (0, m) => format!("{m} min"),
        (h, 0) if h == 1 => "1 hour".into(),
        (h, 0) => format!("{h} hours"),
        (h, m) => format!("{h} h {m} min"),
    }
}

fn seconds_text(seconds: u32) -> String {
    match seconds {
        0 => "Never".into(),
        s if s < 60 => format!("{s} sec"),
        s => minutes_text(s / 60),
    }
}

fn timeout_options() -> Vec<(u32, String)> {
    [1, 2, 3, 5, 10, 15, 20, 30, 45, 60, 120, 180, 240, 300, 0]
        .map(|m: u32| (m * 60, seconds_text(m * 60)))
        .to_vec()
}

fn action_options(setting: Setting, hibernate_on: bool) -> Vec<(u32, String)> {
    let mut v = vec![(0, "Do nothing".to_string()), (1, "Sleep".into())];
    if hibernate_on {
        v.push((2, "Hibernate".into()));
    }
    v.push((3, "Shut down".into()));
    if setting != Setting::Lid {
        v.push((4, "Display off".into()));
    }
    v
}

fn saver_options() -> Vec<(u32, String)> {
    let mut v = vec![(0, "Never".to_string())];
    v.extend([10, 20, 30, 40, 50].map(|n: u32| (n, format!("At {n}%"))));
    v.push((100, "Always".into()));
    v
}

/// Icon and plain-language description; the well-known plans have fixed GUIDs.
fn plan_info(plan: &Plan) -> (&'static str, &'static str) {
    match plan.guid.get(..8).unwrap_or_default().to_ascii_lowercase().as_str() {
        "381b4222" => (icons::SCALES, "Full speed when you need it, saves energy when you don't"),
        "8c5e7fda" => (icons::GAUGE, "Favours speed, uses more energy"),
        "a1841308" => (icons::LEAF, "Saves energy by slowing the PC down where possible"),
        _ if is_ultimate(plan) => (icons::ROCKET_LAUNCH, "Highest speed, highest energy use"),
        _ => (icons::LIGHTNING, "Custom plan"),
    }
}

fn is_ultimate(plan: &Plan) -> bool {
    plan.guid.eq_ignore_ascii_case(ULTIMATE_GUID) || plan.name == ULTIMATE_NAME
}

/// Why `name` can't be used for a plan, if it can't. `own` is the plan being renamed.
fn name_problem(name: &str, plans: &[Plan], own: Option<&str>) -> Option<&'static str> {
    let name = name.trim();
    if name.is_empty() {
        Some("Type a name")
    } else if name.chars().count() > 60 {
        Some("Use 60 characters or fewer")
    } else if name.starts_with(['-', '/', '@']) || name.contains(['"', '\\']) || name.contains(char::is_control) {
        Some("Names can't start with - / @ or contain quotes or \\")
    } else if plans
        .iter()
        .any(|p| Some(p.guid.as_str()) != own && p.name.eq_ignore_ascii_case(name))
    {
        Some("Another plan already has this name")
    } else {
        None
    }
}

impl Battery {
    /// Windows' BatteryStatus code: 1, 4 and 5 are discharging, 6 to 9 are charging.
    fn on_battery(&self) -> bool {
        matches!(self.status, 1 | 4 | 5)
    }

    fn status_text(&self) -> &'static str {
        match self.status {
            1 | 4 | 5 => "On battery",
            3 => "Fully charged",
            6..=9 => "Charging",
            2 | 11 if self.percent >= 95 => "Plugged in, fully charged",
            2 | 11 => "Plugged in",
            _ => "Status unknown",
        }
    }

    fn icon(&self) -> &'static str {
        match self.percent {
            _ if !self.on_battery() => icons::BATTERY_CHARGING,
            0..=10 => icons::BATTERY_EMPTY,
            11..=35 => icons::BATTERY_LOW,
            36..=65 => icons::BATTERY_MEDIUM,
            66..=90 => icons::BATTERY_HIGH,
            _ => icons::BATTERY_FULL,
        }
    }
}

// ---------------------------------------------------------------- page

/// Something the user asked for with a click. `Ask` goes through the dialog first.
enum Cmd {
    Activate { guid: String, name: String },
    StartRename { guid: String, name: String },
    CancelRename,
    Rename { guid: String, name: String },
    Create { base: String, name: String },
    UnlockUltimate,
    Set { setting: Setting, on_battery: bool, value: u32 },
    HibernateOn,
    FastStartup(bool),
    BatteryReport,
    EnergyReport,
    Ask(Action),
}

enum Action {
    Delete { guid: String, name: String },
    RestoreDefaults,
    HibernateOff,
    Sleep,
    Hibernate,
    Restart,
    ShutDown,
}

pub struct Page {
    info: Loader<Info>,
    health: Loader<Vec<Health>>,
    job: Job,
    banner: Banner,
    confirm: Confirm<Action>,
    /// Plan being renamed: GUID and the text typed so far.
    rename: Option<(String, String)>,
    new_name: String,
    new_base: usize,
    had_focus: bool,
}

pub fn new() -> Box<dyn Module> {
    Box::new(Page {
        info: Loader::new(load),
        health: Loader::new(load_health),
        job: Job::default(),
        banner: Banner::default(),
        confirm: Confirm::default(),
        rename: None,
        new_name: String::new(),
        new_base: 0,
        had_focus: true,
    })
}

impl Page {
    fn run(&mut self, ui: &Ui, cmd: Cmd) {
        match cmd {
            Cmd::StartRename { guid, name } => self.rename = Some((guid, name)),
            Cmd::CancelRename => self.rename = None,
            Cmd::Activate { guid, name } => {
                self.job.start(&format!("Switching to {name}…"), move || {
                    set_active(&guid).map(|()| format!("{name} is now active"))
                });
            }
            Cmd::Rename { guid, name } => {
                self.job.start("Renaming the plan…", move || {
                    powercfg(&["/changename", &guid, &name]).map(|_| format!("Renamed to {name}"))
                });
                self.rename = None;
            }
            Cmd::Create { base, name } => {
                self.job.start("Creating the plan…", move || {
                    create_plan(&base, &name).map(|()| format!("{name} was created"))
                });
                self.new_name.clear();
            }
            Cmd::UnlockUltimate => {
                self.job.start("Adding Ultimate Performance…", || {
                    create_plan(ULTIMATE_GUID, ULTIMATE_NAME)
                        .map(|()| format!("{ULTIMATE_NAME} was added to your plans"))
                });
            }
            Cmd::Set { setting, on_battery, value } => {
                let started = self
                    .job
                    .start("Saving…", move || write_setting(setting, on_battery, value));
                // Show the choice right away; the reload afterwards has the final word.
                if started
                    && let Some(p) = self
                        .info
                        .get_mut(ui)
                        .and_then(|i| i.values[setting as usize].as_mut())
                {
                    *(if on_battery { &mut p.on_battery } else { &mut p.plugged_in }) = value;
                }
            }
            Cmd::HibernateOn => {
                self.job.start("Turning hibernation on…", || set_hibernation(true));
            }
            Cmd::FastStartup(on) => {
                self.job.start("Changing fast startup…", move || set_fast_startup(on));
            }
            Cmd::BatteryReport => {
                self.job.start("Writing the battery report…", battery_report);
            }
            Cmd::EnergyReport => {
                self.job.start("Watching energy use for 60 seconds…", energy_report);
            }
            Cmd::Ask(action) => self.ask(action),
        }
    }

    fn ask(&mut self, action: Action) {
        const SAVE: &str = "Save your work first. Apps with unsaved work may ask what to do.";
        let (title, body, ok, danger) = match &action {
            Action::Delete { name, .. } => (
                "Delete power plan?",
                format!("“{name}” and its settings will be removed from this PC. This can't be undone."),
                "Delete",
                true,
            ),
            Action::RestoreDefaults => (
                "Restore all power plans?",
                "Every plan goes back to its Windows defaults, and plans you created are deleted. This can't be undone.".into(),
                "Restore",
                true,
            ),
            Action::HibernateOff => (
                "Turn off hibernation?",
                "The hibernation file is deleted to free disk space. Hibernate and fast startup stop working until you turn it on again.".into(),
                "Turn off",
                true,
            ),
            Action::Sleep => (
                "Put this PC to sleep?",
                "Your apps stay open. Downloads and remote connections may pause.".into(),
                "Sleep",
                false,
            ),
            Action::Hibernate => (
                "Hibernate this PC?",
                "Open apps are saved to disk and the PC switches off. They come back when you turn it on.".into(),
                "Hibernate",
                false,
            ),
            Action::Restart => ("Restart this PC?", SAVE.into(), "Restart", true),
            Action::ShutDown => ("Shut down this PC?", SAVE.into(), "Shut down", true),
        };
        self.confirm.ask(title, &body, ok, danger, action);
    }

    fn confirmed(&mut self, ui: &Ui, action: Action) {
        let caps = self.info.get(ui).map(|i| i.caps).unwrap_or_default();
        match action {
            Action::Delete { guid, name } => {
                self.job.start("Deleting the plan…", move || {
                    powercfg(&["/delete", &guid]).map(|_| format!("{name} was deleted"))
                });
            }
            Action::RestoreDefaults => {
                self.rename = None;
                self.job.start("Restoring the default plans…", || {
                    // Some PCs allow this for everyone, others only for administrators.
                    powercfg(&["/restoredefaultschemes"]).or_else(|_| {
                        sys::ps_elevated(
                            "& powercfg.exe /restoredefaultschemes | Out-Null\r\n\
                             if ($LASTEXITCODE -ne 0) { throw 'Windows could not restore the plans' }",
                        )
                    })?;
                    Ok("Default power plans restored".into())
                });
            }
            Action::HibernateOff => {
                self.job.start("Turning hibernation off…", || set_hibernation(false));
            }
            Action::Sleep => {
                self.job.start("Going to sleep…", move || sleep_now(caps));
            }
            Action::Hibernate => {
                self.job.start("Hibernating…", || {
                    sys::run_result("shutdown.exe", &["/h"]).map(|_| "Hibernation requested".into())
                });
            }
            // No countdown: a delay would make Windows close apps without asking.
            Action::Restart => {
                self.job.start("Restarting…", || {
                    sys::run_result("shutdown.exe", &["/r", "/t", "0"]).map(|_| "Restart requested".into())
                });
            }
            Action::ShutDown => {
                self.job.start("Shutting down…", || {
                    sys::run_result("shutdown.exe", &["/s", "/t", "0"]).map(|_| "Shut down requested".into())
                });
            }
        }
    }
}

/// Small frameless icon button for list rows.
fn icon_button(ui: &mut Ui, glyph: &str, tip: &str, danger: bool) -> bool {
    let p = pal(ui);
    let color = if danger { p.red } else { p.text2 };
    ui.add(Button::new(RichText::new(glyph).size(17.0).color(color)).frame(false))
        .on_hover_text(tip)
        .clicked()
}

fn plans_section(
    ui: &mut Ui,
    plans: &[Plan],
    rename: &mut Option<(String, String)>,
    busy: bool,
    cmd: &mut Option<Cmd>,
) {
    section(ui, "Power plan", |ui| {
        if plans.is_empty() {
            empty_state(ui, icons::LIGHTNING, "No power plans found");
        }
        for plan in plans {
            let ids = || (plan.guid.clone(), plan.name.clone());
            if let Some((_, text)) = rename.as_mut().filter(|(g, _)| *g == plan.guid) {
                let problem = name_problem(text, plans, Some(&plan.guid));
                row_with(ui, "New name", problem.unwrap_or_default(), |ui| {
                    ui.add_enabled_ui(!busy && problem.is_none(), |ui| {
                        if primary_button(ui, "Save").clicked() {
                            let name = text.trim().to_string();
                            *cmd = Some(Cmd::Rename { guid: plan.guid.clone(), name });
                        }
                    });
                    if button(ui, "Cancel").clicked() {
                        *cmd = Some(Cmd::CancelRename);
                    }
                    text_field(ui, text, "Plan name", 200.0);
                });
                continue;
            }
            let (icon, desc) = plan_info(plan);
            item_row(ui, icon, &plan.name, desc, |ui| {
                ui.add_enabled_ui(!busy, |ui| {
                    if !plan.active {
                        if icon_button(ui, icons::TRASH, "Delete this plan", true) {
                            let (guid, name) = ids();
                            *cmd = Some(Cmd::Ask(Action::Delete { guid, name }));
                        }
                        ui.add_space(2.0);
                    }
                    if icon_button(ui, icons::PENCIL_SIMPLE, "Rename this plan", false) {
                        let (guid, name) = ids();
                        *cmd = Some(Cmd::StartRename { guid, name });
                    }
                    if !plan.active && button(ui, "Activate").clicked() {
                        let (guid, name) = ids();
                        *cmd = Some(Cmd::Activate { guid, name });
                    }
                });
                if plan.active {
                    let green = pal(ui).green;
                    badge(ui, "Active", green);
                }
            });
        }
    });
}

/// Pop-up menu over numbered options. A current value outside the list is added to it.
fn value_dropdown(ui: &mut Ui, id: &str, current: u32, mut options: Vec<(u32, String)>, unlisted: String) -> Option<u32> {
    if !options.iter().any(|o| o.0 == current) {
        options.insert(0, (current, unlisted));
    }
    let labels: Vec<&str> = options.iter().map(|o| o.1.as_str()).collect();
    let mut selected = options.iter().position(|o| o.0 == current).unwrap_or(0);
    ui.spacing_mut().combo_width = COMBO_WIDTH;
    dropdown(ui, id, &mut selected, &labels).then(|| options[selected].0)
}

/// Column captions above the pairs of pop-up menus.
fn pair_header(ui: &mut Ui) {
    let p = pal(ui);
    ui.allocate_ui_with_layout(
        vec2(ui.available_width(), 26.0),
        Layout::right_to_left(Align::Max),
        |ui| {
            ui.spacing_mut().item_spacing.x = 8.0;
            for text in ["Plugged in", "On battery"] {
                ui.allocate_ui_with_layout(
                    vec2(COMBO_WIDTH, 20.0),
                    Layout::left_to_right(Align::Center),
                    |ui| {
                        ui.set_min_width(COMBO_WIDTH);
                        ui.add_space(4.0);
                        ui.label(RichText::new(text).size(12.0).color(p.text2));
                    },
                );
            }
        },
    );
}

/// Row with one pop-up menu per power source (just one on PCs without a battery).
fn pair_row(
    ui: &mut Ui,
    icon: &str,
    label: &str,
    setting: Setting,
    info: &Info,
    options: &dyn Fn() -> Vec<(u32, String)>,
    busy: bool,
    cmd: &mut Option<Cmd>,
) {
    item_row(ui, icon, label, "", |ui| {
        let Some(value) = info.value(setting) else {
            let color = pal(ui).text2;
            ui.colored_label(color, "Not available on this PC");
            return;
        };
        ui.add_enabled_ui(!busy, |ui| {
            for (on_battery, current) in [(false, value.plugged_in), (true, value.on_battery)] {
                if on_battery && info.batteries.is_empty() {
                    continue;
                }
                let unlisted = if setting.timeout_name().is_some() {
                    seconds_text(current)
                } else if current == 2 {
                    "Hibernate".into()
                } else {
                    "Other".into()
                };
                let id = format!("{label}{on_battery}");
                if let Some(value) = value_dropdown(ui, &id, current, options(), unlisted) {
                    *cmd = Some(Cmd::Set { setting, on_battery, value });
                }
            }
        });
    });
}

fn timeouts_section(ui: &mut Ui, info: &Info, busy: bool, cmd: &mut Option<Cmd>) {
    section(ui, "When you're not using this PC", |ui| {
        if !info.batteries.is_empty() {
            pair_header(ui);
        }
        let mut add = |ui: &mut Ui, icon, label, setting| {
            pair_row(ui, icon, label, setting, info, &timeout_options, busy, cmd);
        };
        add(ui, icons::MONITOR, "Turn off the display after", Setting::DisplayOff);
        add(ui, icons::MOON, "Put the PC to sleep after", Setting::Sleep);
        if info.caps.hibernate_on {
            add(ui, icons::SNOWFLAKE, "Hibernate after", Setting::Hibernate);
        }
    });
}

fn buttons_section(ui: &mut Ui, info: &Info, busy: bool, cmd: &mut Option<Cmd>) {
    section(ui, "Buttons and lid", |ui| {
        if !info.batteries.is_empty() {
            pair_header(ui);
        }
        let mut add = |ui: &mut Ui, icon, label, setting| {
            let options = || action_options(setting, info.caps.hibernate_on);
            pair_row(ui, icon, label, setting, info, &options, busy, cmd);
        };
        add(ui, icons::POWER, "When I press the power button", Setting::PowerButton);
        if info.caps.sleep_button {
            add(ui, icons::MOON, "When I press the sleep button", Setting::SleepButton);
        }
        if info.caps.lid {
            add(ui, icons::LAPTOP, "When I close the lid", Setting::Lid);
        }
    });
    if let Some(plan) = info.plans.iter().find(|p| p.active) {
        hint(ui, &format!("These settings belong to the active plan, {}.", plan.name));
    }
}

fn charge_section(ui: &mut Ui, info: &Info, busy: bool, cmd: &mut Option<Cmd>) {
    if info.batteries.is_empty() {
        return;
    }
    section(ui, "Battery", |ui| {
        for (i, b) in info.batteries.iter().enumerate() {
            let title =
                if info.batteries.len() > 1 { format!("Battery {}", i + 1) } else { "Charge".into() };
            let status = match b.minutes_left.filter(|_| b.on_battery()) {
                Some(m) => format!("{} · about {} left", b.status_text(), minutes_text(m)),
                None => b.status_text().to_string(),
            };
            item_row(ui, b.icon(), &title, &status, |ui| {
                let p = pal(ui);
                let color = match b.percent {
                    _ if !b.on_battery() => p.green,
                    0..=10 => p.red,
                    11..=20 => p.orange,
                    _ => p.green,
                };
                badge(ui, &format!("{}%", b.percent), color);
            });
        }
        if let Some(value) = info.value(Setting::BatterySaver) {
            item_row(ui, icons::LEAF, "Turn on battery saver", "When the charge drops to this level", |ui| {
                ui.add_enabled_ui(!busy, |ui| {
                    let current = value.on_battery;
                    let other = format!("At {current}%");
                    if let Some(value) = value_dropdown(ui, "saver", current, saver_options(), other) {
                        *cmd = Some(Cmd::Set { setting: Setting::BatterySaver, on_battery: true, value });
                    }
                });
            });
        }
    });
}

fn health_section(ui: &mut Ui, health: Option<&Vec<Health>>, has_battery: bool, busy: bool, cmd: &mut Option<Cmd>) {
    section(ui, if has_battery { "Battery health and reports" } else { "Reports" }, |ui| {
        match health {
            _ if !has_battery => {}
            None => loading(ui, "Measuring battery health…"),
            Some(list) if list.is_empty() => row(ui, "Battery health", "Not reported by this battery"),
            Some(list) => {
                for h in list {
                    let percent = (h.full_mwh as f32 / h.design_mwh as f32 * 100.0).round().min(100.0);
                    let wh = |mwh: u32| mwh as f32 / 1000.0;
                    let mut detail =
                        format!("Holds {:.1} of its original {:.1} Wh", wh(h.full_mwh), wh(h.design_mwh));
                    if !h.maker.is_empty() {
                        detail += &format!(" · {}", h.maker);
                    }
                    item_row(ui, icons::HEARTBEAT, "Battery health", &detail, |ui| {
                        let p = pal(ui);
                        let color = match percent as u32 {
                            80.. => p.green,
                            60..=79 => p.orange,
                            _ => p.red,
                        };
                        badge(ui, &format!("{percent}%"), color);
                    });
                    if let Some(n) = h.cycles {
                        row(ui, "Charge cycles", &n.to_string());
                    }
                }
            }
        }
        if has_battery {
            item_row(ui, icons::FILE_TEXT, "Battery report", "Capacity history and recent usage, opens in your browser", |ui| {
                ui.add_enabled_ui(!busy, |ui| {
                    if button(ui, "Create").clicked() {
                        *cmd = Some(Cmd::BatteryReport);
                    }
                });
            });
        }
        item_row(ui, icons::CHART_LINE, "Energy report", "Watches this PC for 60 seconds to find energy problems", |ui| {
            ui.add_enabled_ui(!busy, |ui| {
                if button(ui, "Create").clicked() {
                    *cmd = Some(Cmd::EnergyReport);
                }
            });
            admin_badge(ui);
        });
    });
}

fn startup_section(ui: &mut Ui, info: &Info, busy: bool, cmd: &mut Option<Cmd>) {
    let caps = info.caps;
    section(ui, "Hibernation and startup", |ui| {
        if caps.hibernate_supported {
            row_with(ui, "Hibernation", "Saves open apps to disk so the PC can switch off completely", |ui| {
                let mut on = caps.hibernate_on;
                ui.add_enabled_ui(!busy, |ui| {
                    if toggle(ui, &mut on).changed() {
                        *cmd = Some(if on { Cmd::HibernateOn } else { Cmd::Ask(Action::HibernateOff) });
                    }
                });
                admin_badge(ui);
            });
        } else {
            row(ui, "Hibernation", "Not supported on this PC");
        }
        let (desc, available) = if info.fast_startup_managed {
            ("Managed by your organisation", false)
        } else if !caps.hibernate_on {
            ("Turn on hibernation to use this", false)
        } else {
            ("Starts faster after a shutdown. Doesn't affect Restart", true)
        };
        row_with(ui, "Fast startup", desc, |ui| {
            let mut on = info.fast_startup && (available || info.fast_startup_managed);
            ui.add_enabled_ui(!busy && available, |ui| {
                if toggle(ui, &mut on).changed() {
                    *cmd = Some(Cmd::FastStartup(on));
                }
            });
            if available {
                admin_badge(ui);
            }
        });
    });
}

fn session_section(ui: &mut Ui, caps: Caps, busy: bool, cmd: &mut Option<Cmd>) {
    section(ui, "Sleep, restart or shut down", |ui| {
        ui.add_space(9.0);
        ui.add_enabled_ui(!busy, |ui| {
            let mut items = vec![(icons::MOON, "Sleep", Action::Sleep)];
            if caps.hibernate_on {
                items.push((icons::SNOWFLAKE, "Hibernate", Action::Hibernate));
            }
            items.push((icons::ARROW_CLOCKWISE, "Restart", Action::Restart));
            items.push((icons::POWER, "Shut down", Action::ShutDown));
            ui.columns(items.len(), |cols| {
                for (ui, (glyph, label, action)) in cols.iter_mut().zip(items) {
                    let text = RichText::new(format!("{glyph}  {label}")).size(13.0);
                    let button = Button::new(text).corner_radius(7).min_size(vec2(0.0, 34.0));
                    ui.with_layout(Layout::top_down_justified(Align::Center), |ui| {
                        if ui.add(button).clicked() {
                            *cmd = Some(Cmd::Ask(action));
                        }
                    });
                }
            });
        });
        ui.add_space(9.0);
    });
}

fn manage_section(
    ui: &mut Ui,
    plans: &[Plan],
    name: &mut String,
    base: &mut usize,
    busy: bool,
    cmd: &mut Option<Cmd>,
) {
    section(ui, "Create a power plan", |ui| {
        text_row(ui, "Name", "", name, "My plan");
        *base = (*base).min(plans.len().saturating_sub(1));
        let names: Vec<&str> = plans.iter().map(|p| p.name.as_str()).collect();
        row_with(ui, "Copy settings from", "", |ui| {
            ui.spacing_mut().combo_width = 238.0;
            dropdown(ui, "new-plan-base", base, &names);
        });
        let problem = name_problem(name, plans, None);
        // Don't complain before anything was typed.
        let desc = problem.filter(|_| !name.is_empty()).unwrap_or("Activate it afterwards to change its settings");
        row_with(ui, "New plan", desc, |ui| {
            ui.add_enabled_ui(!busy && problem.is_none() && !plans.is_empty(), |ui| {
                if primary_button(ui, "Create plan").clicked() {
                    *cmd = Some(Cmd::Create {
                        base: plans[*base].guid.clone(),
                        name: name.trim().to_string(),
                    });
                }
            });
        });
    });
    section(ui, "Advanced", |ui| {
        if !plans.iter().any(is_ultimate) {
            item_row(ui, icons::ROCKET_LAUNCH, "Unlock Ultimate Performance", "Adds Windows' hidden high-speed plan to your list", |ui| {
                ui.add_enabled_ui(!busy, |ui| {
                    if button(ui, "Unlock").clicked() {
                        *cmd = Some(Cmd::UnlockUltimate);
                    }
                });
            });
        }
        item_row(ui, icons::ARROW_COUNTER_CLOCKWISE, "Restore plan defaults", "Resets every plan and deletes the ones you created", |ui| {
            ui.add_enabled_ui(!busy, |ui| {
                if danger_button(ui, "Restore…").clicked() {
                    *cmd = Some(Cmd::Ask(Action::RestoreDefaults));
                }
            });
            admin_badge(ui);
        });
    });
}

fn related_section(ui: &mut Ui) {
    section(ui, "Related settings", |ui| {
        if nav_row(ui, icons::SLIDERS_HORIZONTAL, "Advanced power settings", "Every setting of the active plan, in the Windows dialog") {
            sys::spawn("control.exe", &["powercfg.cpl,,3"]);
        }
        if nav_row(ui, icons::BATTERY_CHARGING, "Power and battery", "Power mode and battery usage by app") {
            sys::open("ms-settings:powersleep");
        }
        if nav_row(ui, icons::PASSWORD, "Sign-in options", "Ask for a password when the PC wakes up") {
            sys::open("ms-settings:signinoptions");
        }
    });
}

impl Module for Page {
    fn ui(&mut self, ui: &mut Ui) {
        if self.banner.track(ui, &mut self.job).is_some() {
            // Also after a failure: the menus may be showing a value that wasn't saved.
            self.info.reload(load);
        }
        // Pick up changes made in a Windows dialog once the user comes back.
        let focus = ui.input(|i| i.focused);
        if focus && !self.had_focus && !self.job.busy() && !self.info.is_loading() {
            self.info.reload(load);
        }
        self.had_focus = focus;

        if let Some(action) = self.confirm.show(ui) {
            self.confirmed(ui, action);
        }

        let busy = self.job.busy();
        let mut cmd = None;
        let health = self.health.get(ui);
        match self.info.get(ui) {
            None => section(ui, "Power plan", |ui| loading(ui, "Reading power settings…")),
            Some(info) => {
                let has_battery = !info.batteries.is_empty();
                plans_section(ui, &info.plans, &mut self.rename, busy, &mut cmd);
                timeouts_section(ui, info, busy, &mut cmd);
                buttons_section(ui, info, busy, &mut cmd);
                charge_section(ui, info, busy, &mut cmd);
                health_section(ui, health, has_battery, busy, &mut cmd);
                session_section(ui, info.caps, busy, &mut cmd);
                startup_section(ui, info, busy, &mut cmd);
                manage_section(ui, &info.plans, &mut self.new_name, &mut self.new_base, busy, &mut cmd);
            }
        }
        related_section(ui);

        if let Some(cmd) = cmd {
            self.run(ui, cmd);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_plans_and_values() {
        let info = parse(
            "#plans\nExisting Power Schemes (* Active)\n\
             Power Scheme GUID: 381b4222-f694-41f0-9685-ff5bb260df2e  (Balanced) *\n\
             Power Scheme GUID: 8c5e7fda-e8bf-4a96-9a85-a6e23a8c635c  (Fast (mine))\n\
             #0\nMinimum: 0x00000000\nMaximum: 0xffffffff\nIncrement: 0x00000001\nAC: 0x00000258\nDC: 0x00000000\n\
             #2\nAC: 0x00000000\nDC: 0x7fffffff\n#5\nPossible Setting Index: 000\nAC: 0x00000001\nDC: 0x00000002\n\
             #6\nPower Scheme GUID: 381b4222-f694-41f0-9685-ff5bb260df2e  (Balanced)\n\
             #battery\n100|2|71582788",
        );
        assert_eq!(info.plans.len(), 2);
        assert!(info.plans[0].active && !info.plans[1].active);
        assert_eq!(info.plans[1].name, "Fast (mine)");
        assert_eq!(info.value(Setting::DisplayOff), Some(Pair { plugged_in: 600, on_battery: 0 }));
        assert_eq!(info.value(Setting::Hibernate), Some(Pair { plugged_in: 0, on_battery: 0 }));
        assert_eq!(info.value(Setting::Lid), Some(Pair { plugged_in: 1, on_battery: 2 }));
        assert_eq!(info.value(Setting::BatterySaver), None);
        assert_eq!(info.batteries[0].minutes_left, None);
    }

    #[test]
    fn rejects_bad_names() {
        let plans = [Plan { guid: "a".into(), name: "Balanced".into(), active: true }];
        assert!(name_problem("  ", &plans, None).is_some());
        assert!(name_problem("/delete", &plans, None).is_some());
        assert!(name_problem("balanced", &plans, None).is_some());
        assert!(name_problem("balanced", &plans, Some("a")).is_none());
        assert!(name_problem("งานหนัก", &plans, None).is_none());
    }
}
