//! System — device facts, rename, storage, startup apps, user environment variables
//! and power actions.

use eframe::egui::{self, Align, CornerRadius, Frame, Layout, Margin, Sense, Ui, vec2};
use winreg::RegKey;
use winreg::RegValue;
use winreg::enums::{HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, KEY_READ, KEY_SET_VALUE, REG_BINARY, REG_EXPAND_SZ, REG_SZ};
use winreg::types::ToRegValue;

use crate::modules::Module;
use crate::sys::{self, Hive, Job, Loader};
use crate::ui_kit::*;

const NT: &str = r"SOFTWARE\Microsoft\Windows NT\CurrentVersion";
const BIOS: &str = r"HARDWARE\DESCRIPTION\System\BIOS";
const CPU: &str = r"HARDWARE\DESCRIPTION\System\CentralProcessor\0";
/// The name Windows will use after the next restart.
const NEXT_NAME: &str = r"SYSTEM\CurrentControlSet\Control\ComputerName\ComputerName";
const ENVIRONMENT: &str = "Environment";

// ------------------------------------------------------------------ helpers shared with sibling pages

/// `text` as a complete PowerShell single-quoted literal, quotes included.
/// PowerShell also accepts the typographic quotes ‘ ’ ‚ ‛ as delimiters, so those
/// are doubled too; otherwise a name such as "O’Brien" would end the string early.
pub(super) fn ps_lit(text: &str) -> String {
    let mut out = String::with_capacity(text.len() + 2);
    out.push('\'');
    for c in sys::psq(text).chars() {
        out.push(c);
        if matches!(c, '\u{2018}' | '\u{2019}' | '\u{201A}' | '\u{201B}') {
            out.push(c);
        }
    }
    out.push('\'');
    out
}

/// Keep long text on one line by dropping its middle.
pub(super) fn shorten(text: &str, max: usize) -> String {
    let chars: Vec<char> = text.chars().collect();
    if chars.len() <= max {
        return text.to_string();
    }
    let head = max * 3 / 5;
    let tail = max - head - 1;
    let start: String = chars[..head].iter().collect();
    let end: String = chars[chars.len() - tail..].iter().collect();
    format!("{}…{}", start.trim_end(), end.trim_start())
}

/// Room for a kit text box inside a row. Without it the box takes the full row height.
pub(super) fn field(ui: &mut Ui, width: f32, add: impl FnOnce(&mut Ui)) {
    ui.allocate_ui_with_layout(vec2(width + 16.0, 28.0), Layout::left_to_right(Align::Center), add);
}

/// Why a form cannot be submitted yet; goes to the left of its buttons.
pub(super) fn form_note(ui: &mut Ui, text: Option<&str>) {
    let p = pal(ui);
    ui.label(egui::RichText::new(text.unwrap_or_default()).size(12.0).color(p.text2));
}

pub(super) fn lock_pc() -> Result<String, String> {
    sys::run_result("rundll32.exe", &["user32.dll,LockWorkStation"]).map(|_| "PC locked".into())
}

pub(super) fn sign_out() -> Result<String, String> {
    sys::run_result("shutdown.exe", &["/l"]).map(|_| "Signing out…".into())
}

// ------------------------------------------------------------------ hardware

struct Slow {
    ram: String,
    system_type: String,
    installed: String,
    uptime: String,
    on_domain: bool,
}

fn load_slow() -> Slow {
    let out = sys::ps(
        "$cs=Get-CimInstance Win32_ComputerSystem;$os=Get-CimInstance Win32_OperatingSystem;\
         '{0:N1} GB' -f ($cs.TotalPhysicalMemory/1GB);\
         $os.OSArchitecture;\
         $os.InstallDate.ToString('d MMM yyyy');\
         $u=(Get-Date)-$os.LastBootUpTime;'{0}d {1}h {2}m' -f $u.Days,$u.Hours,$u.Minutes;\
         [bool]$cs.PartOfDomain",
    );
    let mut lines = out.lines().map(|l| l.trim().to_string());
    let mut next = || lines.next().unwrap_or_else(|| "—".into());
    Slow {
        ram: next(),
        system_type: next(),
        installed: next(),
        uptime: next(),
        on_domain: next().eq_ignore_ascii_case("true"),
    }
}

struct Drive {
    letter: String,
    label: String,
    total: u64,
    free: u64,
}

fn load_drives() -> Vec<Drive> {
    sys::ps(
        "Get-CimInstance Win32_LogicalDisk -Filter 'DriveType=3'|\
         %{($_.DeviceID,$_.Size,$_.FreeSpace,$_.VolumeName) -join \"`t\"}",
    )
    .lines()
    .filter_map(|line| {
        let mut f = line.split('\t').map(str::trim);
        Some(Drive {
            letter: f.next()?.to_string(),
            // Locked or unformatted drives report no size.
            total: f.next()?.parse().ok().filter(|t| *t > 0)?,
            free: f.next()?.parse().ok()?,
            label: f.next().unwrap_or_default().to_string(),
        })
    })
    .collect()
}

fn gigabytes(bytes: u64) -> String {
    let gb = bytes as f64 / 1_073_741_824.0;
    if gb >= 1024.0 {
        format!("{:.1} TB", gb / 1024.0)
    } else if gb >= 100.0 {
        format!("{gb:.0} GB")
    } else {
        format!("{gb:.1} GB")
    }
}

fn drive_row(ui: &mut Ui, d: &Drive) {
    let p = pal(ui);
    let used = (d.total.saturating_sub(d.free)) as f32 / d.total as f32;
    let label = if d.label.is_empty() { "Local disk" } else { &d.label };
    let title = format!("{label} ({})", d.letter);
    let desc = format!(
        "{} used · {} free of {}",
        gigabytes(d.total.saturating_sub(d.free)),
        gigabytes(d.free),
        gigabytes(d.total)
    );
    let color = match used {
        u if u > 0.95 => p.red,
        u if u > 0.85 => p.orange,
        _ => p.accent,
    };
    item_row(ui, icons::HARD_DRIVE, &title, &desc, |ui| {
        ui.add_sized(vec2(38.0, 20.0), egui::Label::new(egui::RichText::new(format!("{}%", (used * 100.0) as u32)).color(p.text2)));
        let (rect, _) = ui.allocate_exact_size(vec2(220.0, 6.0), Sense::hover());
        ui.painter().rect_filled(rect, 3.0, p.control);
        let mut fill = rect;
        fill.set_width((rect.width() * used).max(6.0));
        ui.painter().rect_filled(fill, 3.0, color);
    });
}

// ------------------------------------------------------------------ rename

/// Why `name` cannot be used as a computer name, or `None` when it is fine.
fn name_problem(name: &str) -> Option<&'static str> {
    if name.len() > 15 {
        Some("Use 15 characters or fewer")
    } else if !name.chars().all(|c| c.is_ascii_alphanumeric() || c == '-') {
        Some("Use only letters A–Z, digits and hyphens")
    } else if name.starts_with('-') || name.ends_with('-') {
        Some("The name cannot start or end with a hyphen")
    } else if name.chars().all(|c| c.is_ascii_digit()) {
        Some("The name needs at least one letter")
    } else {
        None
    }
}

// ------------------------------------------------------------------ startup apps

/// Which `Run` key an entry lives in.
#[derive(Clone, Copy, PartialEq)]
enum Place {
    User,
    Machine,
    /// 32-bit apps on 64-bit Windows.
    Machine32,
}

impl Place {
    fn run_key(self) -> &'static str {
        match self {
            Place::User | Place::Machine => r"Software\Microsoft\Windows\CurrentVersion\Run",
            Place::Machine32 => r"Software\WOW6432Node\Microsoft\Windows\CurrentVersion\Run",
        }
    }

    /// Where Task Manager records entries that are switched off.
    fn approved_key(self) -> &'static str {
        match self {
            Place::User | Place::Machine => {
                r"Software\Microsoft\Windows\CurrentVersion\Explorer\StartupApproved\Run"
            }
            Place::Machine32 => r"Software\Microsoft\Windows\CurrentVersion\Explorer\StartupApproved\Run32",
        }
    }

    fn root(self) -> RegKey {
        RegKey::predef(if self == Place::User { HKEY_CURRENT_USER } else { HKEY_LOCAL_MACHINE })
    }
}

#[derive(Clone)]
struct StartupApp {
    name: String,
    command: String,
    enabled: bool,
    place: Place,
}

fn read_startup() -> Vec<StartupApp> {
    let mut list = Vec::new();
    for place in [Place::User, Place::Machine, Place::Machine32] {
        let approved = place.root().open_subkey_with_flags(place.approved_key(), KEY_READ).ok();
        let Ok(run) = place.root().open_subkey_with_flags(place.run_key(), KEY_READ) else { continue };
        for (name, value) in run.enum_values().flatten() {
            // The unnamed default value is not a startup entry.
            if name.is_empty() {
                continue;
            }
            // An odd first byte means "disabled"; a missing record means "enabled".
            let enabled = approved
                .as_ref()
                .and_then(|k| k.get_raw_value(&name).ok())
                .and_then(|v| v.bytes.first().copied())
                .is_none_or(|b| b & 1 == 0);
            list.push(StartupApp { command: value.to_string(), name, enabled, place });
        }
    }
    list.sort_by_key(|a| (!a.enabled, a.name.to_lowercase()));
    list
}

/// Same 12-byte record Task Manager writes.
fn approved_record(on: bool) -> [u8; 12] {
    let mut record = [0; 12];
    record[0] = if on { 2 } else { 3 };
    record
}

fn set_startup_enabled(app: &StartupApp, on: bool) -> Result<String, String> {
    let done = format!("“{}” {}", app.name, if on { "will open when you sign in" } else { "will no longer open when you sign in" });
    let record = approved_record(on);
    if app.place == Place::User {
        let (key, _) = app.place.root().create_subkey(app.place.approved_key()).map_err(|e| e.to_string())?;
        key.set_raw_value(&app.name, &RegValue { bytes: record.to_vec().into(), vtype: REG_BINARY })
            .map_err(|e| e.to_string())?;
    } else {
        let bytes = record.map(|b| b.to_string()).join(",");
        sys::ps_elevated(&format!(
            "$k=[Microsoft.Win32.Registry]::LocalMachine.CreateSubKey({});\
             $k.SetValue({},[byte[]]({bytes}),[Microsoft.Win32.RegistryValueKind]::Binary);$k.Close()",
            ps_lit(app.place.approved_key()),
            ps_lit(&app.name)
        ))?;
    }
    Ok(done)
}

fn remove_startup(app: &StartupApp) -> Result<String, String> {
    if app.place == Place::User {
        app.place
            .root()
            .open_subkey_with_flags(app.place.run_key(), KEY_SET_VALUE)
            .and_then(|k| k.delete_value(&app.name))
            .map_err(|e| e.to_string())?;
        // Leftover on/off record; often absent.
        if let Ok(k) = app.place.root().open_subkey_with_flags(app.place.approved_key(), KEY_SET_VALUE) {
            let _ = k.delete_value(&app.name);
        }
    } else {
        // .NET instead of Remove-ItemProperty: that cmdlet treats [ and * in names as wildcards.
        sys::ps_elevated(&format!(
            "$n={};$h=[Microsoft.Win32.Registry]::LocalMachine;\
             $k=$h.OpenSubKey({},$true);$k.DeleteValue($n,$true);$k.Close();\
             $a=$h.OpenSubKey({},$true);if($a){{$a.DeleteValue($n,$false);$a.Close()}}",
            ps_lit(&app.name),
            ps_lit(app.place.run_key()),
            ps_lit(app.place.approved_key())
        ))?;
    }
    Ok(format!("“{}” removed from startup", app.name))
}

// ------------------------------------------------------------------ environment variables

#[derive(Clone)]
struct EnvVar {
    name: String,
    /// Exactly as stored, with %NAME% references not expanded.
    value: String,
}

fn read_env() -> Vec<EnvVar> {
    let mut list: Vec<EnvVar> = sys::reg_values(Hive::User, ENVIRONMENT)
        .into_iter()
        .filter(|(name, _)| !name.is_empty())
        .map(|(name, value)| EnvVar { name, value })
        .collect();
    list.sort_by_key(|v| v.name.to_lowercase());
    list
}

/// Values that are probably credentials are not shown in the list.
fn looks_secret(name: &str) -> bool {
    let n = name.to_uppercase();
    ["TOKEN", "SECRET", "PASSWORD", "PASSWD", "CREDENTIAL", "APIKEY", "_KEY"].iter().any(|w| n.contains(w))
}

/// Folder lists are easier to edit with one entry per line.
fn is_folder_list(name: &str) -> bool {
    ["PATH", "PATHEXT", "PSMODULEPATH"].iter().any(|n| name.eq_ignore_ascii_case(n))
}

#[link(name = "user32")]
unsafe extern "system" {
    fn SendMessageTimeoutW(
        hwnd: isize,
        msg: u32,
        wparam: usize,
        lparam: isize,
        flags: u32,
        timeout: u32,
        result: *mut usize,
    ) -> isize;
}

/// Tell running programs (Explorer in particular) that the environment changed.
fn broadcast_environment() {
    const HWND_BROADCAST: isize = 0xFFFF;
    const WM_SETTINGCHANGE: u32 = 0x001A;
    const SMTO_ABORTIFHUNG: u32 = 0x0002;
    let text: Vec<u16> = "Environment\0".encode_utf16().collect();
    let mut result = 0usize;
    // SAFETY: `text` is NUL-terminated and, like `result`, outlives this synchronous call.
    unsafe {
        SendMessageTimeoutW(HWND_BROADCAST, WM_SETTINGCHANGE, 0, text.as_ptr() as isize, SMTO_ABORTIFHUNG, 1000, &mut result);
    }
}

/// Create (`before` = None) or change a user variable. Written straight to the registry because
/// [Environment]::SetEnvironmentVariable always stores plain text, which would stop
/// %USERPROFILE%-style references in Path, TEMP… from being expanded.
fn write_env(name: &str, value: &str, before: Option<&str>) -> Result<String, String> {
    let key = RegKey::predef(HKEY_CURRENT_USER)
        .open_subkey_with_flags(ENVIRONMENT, KEY_READ | KEY_SET_VALUE)
        .map_err(|e| e.to_string())?;
    let current = key.get_raw_value(name).ok();
    // Never overwrite something another program changed while the editor was open.
    if current.as_ref().map(|v| v.to_string()).as_deref() != before {
        return Err(format!("“{name}” was changed by another program. Open it again to see the new value."));
    }
    let expands = current.is_some_and(|v| v.vtype == REG_EXPAND_SZ) || value.matches('%').count() >= 2;
    let data = RegValue { vtype: if expands { REG_EXPAND_SZ } else { REG_SZ }, ..value.to_reg_value() };
    key.set_raw_value(name, &data).map_err(|e| e.to_string())?;
    broadcast_environment();
    Ok(format!("“{name}” saved. Apps opened from now on will use it."))
}

fn delete_env(name: &str) -> Result<String, String> {
    RegKey::predef(HKEY_CURRENT_USER)
        .open_subkey_with_flags(ENVIRONMENT, KEY_SET_VALUE)
        .and_then(|k| k.delete_value(name))
        .map_err(|e| e.to_string())?;
    broadcast_environment();
    Ok(format!("“{name}” deleted"))
}

struct EnvEdit {
    /// The stored value when editing; `None` when adding.
    before: Option<String>,
    name: String,
    value: String,
}

impl EnvEdit {
    fn open(var: &EnvVar) -> Self {
        let value = if is_folder_list(&var.name) {
            var.value.split(';').filter(|s| !s.trim().is_empty()).collect::<Vec<_>>().join("\n")
        } else {
            var.value.clone()
        };
        Self { before: Some(var.value.clone()), name: var.name.clone(), value }
    }

    fn final_value(&self) -> String {
        if is_folder_list(self.name.trim()) {
            self.value.lines().map(str::trim).filter(|l| !l.is_empty()).collect::<Vec<_>>().join(";")
        } else {
            self.value.trim().to_string()
        }
    }

    fn problem(&self, existing: &[EnvVar]) -> Option<&'static str> {
        let name = self.name.trim();
        if name.is_empty() || self.final_value().is_empty() {
            Some("Enter a name and a value")
        } else if name.contains('=') || name.chars().any(char::is_control) || name.chars().count() > 255 {
            Some("The name cannot contain =")
        } else if self.before.is_none() && existing.iter().any(|v| v.name.eq_ignore_ascii_case(name)) {
            Some("That variable already exists. Edit it in the list instead.")
        } else {
            None
        }
    }
}

enum EnvClick {
    Add,
    Edit(EnvVar),
    Delete(EnvVar),
    Save,
    Cancel,
}

/// The rows that replace a variable while it is being edited.
fn env_editor(ui: &mut Ui, edit: &mut EnvEdit, existing: &[EnvVar], busy: bool) -> Option<EnvClick> {
    let mut click = None;
    let p = pal(ui);
    if edit.before.is_none() {
        row_with(ui, "Name", "", |ui| field(ui, 400.0, |ui| _ = text_field(ui, &mut edit.name, "MY_VARIABLE", 400.0)));
    }
    let folder_list = is_folder_list(edit.name.trim());
    let label = if edit.before.is_some() { edit.name.clone() } else { "Value".to_string() };
    row_with(ui, &label, if folder_list { "One entry per line" } else { "" }, |ui| {
        if folder_list {
            Frame::new().fill(p.control).corner_radius(CornerRadius::same(7)).inner_margin(Margin::symmetric(8, 6)).show(ui, |ui| {
                ui.add(
                    egui::TextEdit::multiline(&mut edit.value)
                        .frame(Frame::NONE)
                        .font(egui::FontId::proportional(13.0))
                        .desired_width(430.0)
                        .desired_rows(5),
                );
            });
        } else {
            field(ui, 400.0, |ui| _ = text_field(ui, &mut edit.value, "Value", 400.0));
        }
    });
    let problem = edit.problem(existing);
    // Compare in the editor's own format, which drops empty entries from folder lists.
    let unchanged = edit.before.as_ref().is_some_and(|value| {
        EnvEdit::open(&EnvVar { name: edit.name.clone(), value: value.clone() }).final_value() == edit.final_value()
    });
    row_with(ui, "", "", |ui| {
        ui.add_enabled_ui(!busy && problem.is_none() && !unchanged, |ui| {
            if primary_button(ui, "Save").clicked() {
                click = Some(EnvClick::Save);
            }
        });
        if button(ui, "Cancel").clicked() {
            click = Some(EnvClick::Cancel);
        }
        form_note(ui, problem);
    });
    click
}

// ------------------------------------------------------------------ page

/// Everything that waits for a "yes" in the confirmation dialog.
enum Action {
    Rename(String),
    RemoveStartup(StartupApp),
    DeleteEnv(String),
    SignOut,
    Sleep,
    Restart,
    ShutDown,
}

pub struct Page {
    device_name: String,
    /// Set when a rename is waiting for a restart.
    next_name: Option<String>,
    model: String,
    cpu: String,
    edition: String,
    version: String,
    build: String,
    slow: Loader<Slow>,
    drives: Loader<Vec<Drive>>,
    new_name: String,
    startup: Vec<StartupApp>,
    env: Vec<EnvVar>,
    env_edit: Option<EnvEdit>,
    job: Job,
    banner: Banner,
    confirm: Confirm<Action>,
}

fn read_next_name(current: &str) -> Option<String> {
    sys::reg_string(Hive::Machine, NEXT_NAME, "ComputerName").filter(|n| !n.eq_ignore_ascii_case(current))
}

pub fn new() -> Box<dyn Module> {
    let s = |path: &str, name: &str| sys::reg_string(Hive::Machine, path, name).unwrap_or_default();

    let build = s(NT, "CurrentBuild");
    let mut edition = s(NT, "ProductName");
    // The registry still says "Windows 10" on Windows 11.
    if build.parse::<u32>().unwrap_or(0) >= 22000 {
        edition = edition.replace("Windows 10", "Windows 11");
    }
    let ubr = sys::reg_u32(Hive::Machine, NT, "UBR").map(|u| format!(".{u}")).unwrap_or_default();
    let device_name = std::env::var("COMPUTERNAME").unwrap_or_default();

    Box::new(Page {
        next_name: read_next_name(&device_name),
        device_name,
        model: format!("{} {}", s(BIOS, "SystemManufacturer"), s(BIOS, "SystemProductName"))
            .trim()
            .to_string(),
        cpu: s(CPU, "ProcessorNameString").trim().to_string(),
        edition,
        version: s(NT, "DisplayVersion"),
        build: format!("{build}{ubr}"),
        slow: Loader::new(load_slow),
        drives: Loader::new(load_drives),
        new_name: String::new(),
        startup: read_startup(),
        env: read_env(),
        env_edit: None,
        job: Job::default(),
        banner: Banner::default(),
        confirm: Confirm::default(),
    })
}

impl Page {
    fn reload(&mut self) {
        self.next_name = read_next_name(&self.device_name);
        self.startup = read_startup();
        self.env = read_env();
        self.drives.reload(load_drives);
    }

    fn device_rows(&mut self, ui: &Ui) -> Vec<(&'static str, String)> {
        let mut rows = vec![("Device name", self.device_name.clone())];
        if !self.model.is_empty() {
            rows.push(("Model", self.model.clone()));
        }
        rows.push(("Processor", self.cpu.clone()));
        if let Some(s) = self.slow.get(ui) {
            rows.push(("Installed RAM", s.ram.clone()));
            rows.push(("System type", s.system_type.clone()));
            rows.push(("Uptime", s.uptime.clone()));
        }
        rows
    }

    fn windows_rows(&mut self, ui: &Ui) -> Vec<(&'static str, String)> {
        let mut rows = vec![
            ("Edition", self.edition.clone()),
            ("Version", self.version.clone()),
            ("OS build", self.build.clone()),
        ];
        if let Some(s) = self.slow.get(ui) {
            rows.push(("Installed on", s.installed.clone()));
        }
        rows
    }

    fn about(&mut self, ui: &mut Ui) {
        let device = self.device_rows(ui);
        let windows = self.windows_rows(ui);
        let ready = self.slow.get(ui).is_some();

        section(ui, "Device", |ui| {
            for (label, value) in &device {
                row(ui, label, value);
            }
            if !ready {
                loading(ui, "Reading hardware information…");
            }
            self.rename_row(ui);
        });

        let mut copy = false;
        section(ui, "Windows", |ui| {
            for (label, value) in &windows {
                row(ui, label, value);
            }
            copy = row_with(ui, "Specifications", "Device and Windows details as text", |ui| {
                ui.add_enabled_ui(ready, |ui| button(ui, &format!("{}  Copy specs", icons::COPY)).clicked()).inner
            });
        });
        if copy {
            let text: Vec<String> = device.iter().chain(&windows).map(|(l, v)| format!("{l}: {v}")).collect();
            ui.ctx().copy_text(text.join("\r\n"));
            self.banner.ok("Specifications copied to the clipboard");
        }
    }

    fn rename_row(&mut self, ui: &mut Ui) {
        let name = self.new_name.trim().to_string();
        let problem = if name.is_empty() { None } else { name_problem(&name) };
        let desc = match (&self.next_name, problem) {
            (_, Some(problem)) => problem.to_string(),
            (Some(next), None) => format!("Will become {next} after a restart"),
            (None, None) => "Takes effect after a restart".to_string(),
        };
        let current = self.next_name.as_deref().unwrap_or(&self.device_name);
        let can_apply = !name.is_empty() && problem.is_none() && !name.eq_ignore_ascii_case(current) && !self.job.busy();
        let apply = row_with(ui, "Rename this PC", &desc, |ui| {
            let clicked = ui.add_enabled_ui(can_apply, |ui| primary_button(ui, "Apply").clicked()).inner;
            field(ui, 160.0, |ui| _ = text_field(ui, &mut self.new_name, "New name", 160.0));
            admin_badge(ui);
            clicked
        });
        if apply {
            let on_domain = self.slow.get(ui).is_some_and(|s| s.on_domain);
            let mut body = format!(
                "“{}” will become “{name}” the next time this PC restarts. Shared folders and printers that use the old name will need updating.",
                self.device_name
            );
            if on_domain {
                body.push_str(" This PC belongs to a work domain, so the administrator you approve with must be allowed to rename it there.");
            }
            self.confirm.ask("Rename this PC?", &body, "Rename", false, Action::Rename(name));
        }
    }

    fn storage(&mut self, ui: &mut Ui) {
        section(ui, "Storage", |ui| {
            match self.drives.get(ui) {
                None => loading(ui, "Measuring drives…"),
                Some(list) if list.is_empty() => empty_state(ui, icons::HARD_DRIVE, "No fixed drives found"),
                Some(list) => list.iter().for_each(|d| drive_row(ui, d)),
            }
            if nav_row(ui, icons::TRASH, "Free up space", "See what is using storage and clean up temporary files") {
                sys::open("ms-settings:storagesense");
            }
        });
    }

    fn startup_apps(&mut self, ui: &mut Ui) {
        let busy = self.job.busy();
        let mut switch: Option<(StartupApp, bool)> = None;
        let mut remove: Option<StartupApp> = None;
        section(ui, "Startup apps", |ui| {
            if self.startup.is_empty() {
                empty_state(ui, icons::ROCKET_LAUNCH, "No apps open when you sign in");
            }
            for app in &self.startup {
                let title = shorten(&app.name, 38);
                let desc = shorten(&app.command, 56);
                item_row(ui, icons::ROCKET_LAUNCH, &title, &desc, |ui| {
                    ui.add_enabled_ui(!busy, |ui| {
                        if danger_button(ui, "Remove").clicked() {
                            remove = Some(app.clone());
                        }
                    });
                    ui.add_enabled_ui(!busy, |ui| {
                        let mut on = app.enabled;
                        if toggle(ui, &mut on).changed() {
                            switch = Some((app.clone(), on));
                        }
                    });
                    if app.place != Place::User {
                        admin_badge(ui);
                    }
                });
            }
        });
        hint(ui, "Switch an app off to stop it opening when you sign in. Remove deletes the entry; the app itself stays installed.");

        if let Some((app, on)) = switch {
            if app.place == Place::User {
                match set_startup_enabled(&app, on) {
                    Ok(m) => self.banner.ok(m),
                    Err(e) => self.banner.err(e),
                }
                self.startup = read_startup();
            } else {
                let label = format!("Updating “{}”…", app.name);
                self.job.start(&label, move || set_startup_enabled(&app, on));
            }
        }
        if let Some(app) = remove {
            let who = if app.place == Place::User { "you sign in" } else { "anyone signs in to this PC" };
            let body = format!(
                "“{}” will no longer open when {who}. The app stays installed. Command being removed: {}",
                app.name,
                shorten(&app.command, 160)
            );
            self.confirm.ask("Remove from startup?", &body, "Remove", true, Action::RemoveStartup(app));
        }
    }

    fn environment(&mut self, ui: &mut Ui) {
        let busy = self.job.busy();
        let mut click = None;
        section(ui, "Your environment variables", |ui| {
            let adding = self.env_edit.as_ref().is_some_and(|e| e.before.is_none());
            if let Some(edit) = self.env_edit.as_mut().filter(|_| adding) {
                click = env_editor(ui, edit, &self.env, busy);
            } else if row_with(ui, "New variable", "Used by developer tools and scripts in your account", |ui| {
                button(ui, &format!("{}  Add", icons::PLUS)).clicked()
            }) {
                click = Some(EnvClick::Add);
            }
            for var in &self.env {
                if let Some(edit) = self.env_edit.as_mut().filter(|e| e.before.is_some() && e.name == var.name) {
                    click = env_editor(ui, edit, &self.env, busy).or(click.take());
                    continue;
                }
                let value = if looks_secret(&var.name) { "Hidden · open Edit to see it".into() } else { shorten(&var.value, 62) };
                item_row(ui, icons::BRACKETS_CURLY, &shorten(&var.name, 40), &value, |ui| {
                    ui.add_enabled_ui(!busy, |ui| {
                        if danger_button(ui, "Delete").clicked() {
                            click = Some(EnvClick::Delete(var.clone()));
                        }
                    });
                    ui.add_enabled_ui(!busy, |ui| {
                        if button(ui, "Edit").clicked() {
                            click = Some(EnvClick::Edit(var.clone()));
                        }
                    });
                });
            }
        });

        match click {
            Some(EnvClick::Add) => {
                self.env_edit = Some(EnvEdit { before: None, name: String::new(), value: String::new() });
            }
            Some(EnvClick::Edit(var)) => self.env_edit = Some(EnvEdit::open(&var)),
            Some(EnvClick::Cancel) => self.env_edit = None,
            Some(EnvClick::Save) => {
                if let Some(edit) = &self.env_edit {
                    let (name, value, before) = (edit.name.trim().to_string(), edit.final_value(), edit.before.clone());
                    self.job.start(&format!("Saving “{name}”…"), move || write_env(&name, &value, before.as_deref()));
                }
            }
            Some(EnvClick::Delete(var)) => {
                let essential = ["PATH", "TEMP", "TMP"].iter().any(|n| var.name.eq_ignore_ascii_case(n));
                let extra = if essential {
                    " Many apps rely on this one and may stop working."
                } else {
                    " Apps that use it may behave differently."
                };
                let shown = if looks_secret(&var.name) { "its value".into() } else { format!("“{}”", shorten(&var.value, 140)) };
                self.confirm.ask(
                    "Delete variable?",
                    &format!("“{}” and {shown} will be deleted from your account.{extra}", var.name),
                    "Delete",
                    true,
                    Action::DeleteEnv(var.name),
                );
            }
            None => {}
        }
    }

    fn power(&mut self, ui: &mut Ui) {
        let busy = self.job.busy();
        section(ui, "Power", |ui| {
            row_with(ui, "Your session", "Lock keeps your apps running", |ui| {
                ui.add_enabled_ui(!busy, |ui| {
                    if button(ui, &format!("{}  Sign out", icons::SIGN_OUT)).clicked() {
                        self.confirm.ask(
                            "Sign out?",
                            "All your apps will close. Save your work first; anything unsaved may be lost.",
                            "Sign out",
                            false,
                            Action::SignOut,
                        );
                    }
                });
                ui.add_enabled_ui(!busy, |ui| {
                    if button(ui, &format!("{}  Lock", icons::LOCK)).clicked() {
                        self.job.start("Locking…", lock_pc);
                    }
                });
            });
            row_with(ui, "This PC", "", |ui| {
                ui.add_enabled_ui(!busy, |ui| {
                    if danger_button(ui, &format!("{}  Shut down", icons::POWER)).clicked() {
                        self.confirm.ask(
                            "Shut down this PC?",
                            "All apps will close and the PC will turn off. Save your work first; anything unsaved may be lost.",
                            "Shut down",
                            true,
                            Action::ShutDown,
                        );
                    }
                });
                ui.add_enabled_ui(!busy, |ui| {
                    if button(ui, &format!("{}  Restart", icons::ARROW_CLOCKWISE)).clicked() {
                        self.confirm.ask(
                            "Restart this PC?",
                            "All apps will close and the PC will restart now. Save your work first; anything unsaved may be lost.",
                            "Restart",
                            true,
                            Action::Restart,
                        );
                    }
                });
                ui.add_enabled_ui(!busy, |ui| {
                    if button(ui, &format!("{}  Sleep", icons::MOON)).clicked() {
                        self.confirm.ask(
                            "Put this PC to sleep?",
                            "Your apps stay open, but downloads and network connections will pause. Some PCs hibernate instead.",
                            "Sleep",
                            false,
                            Action::Sleep,
                        );
                    }
                });
            });
        });
    }

    fn run_action(&mut self, action: Action) {
        match action {
            Action::Rename(name) => {
                self.job.start("Renaming this PC…", move || {
                    sys::ps_elevated(&format!("Rename-Computer -NewName {} -Force", ps_lit(&name)))
                        .map(|_| format!("This PC will be called {name} after you restart it"))
                });
            }
            Action::RemoveStartup(app) => {
                self.job.start(&format!("Removing “{}”…", app.name), move || remove_startup(&app));
            }
            Action::DeleteEnv(name) => {
                self.job.start(&format!("Deleting “{name}”…"), move || delete_env(&name));
            }
            Action::SignOut => {
                self.job.start("Signing out…", sign_out);
            }
            Action::Sleep => {
                // Not `rundll32 powrprof.dll,SetSuspendState`: rundll32 cannot pass its
                // arguments, so that call hibernates whenever hibernation is available.
                self.job.start("Going to sleep…", || {
                    sys::ps_result(
                        "Add-Type -AssemblyName System.Windows.Forms;\
                         if(-not [System.Windows.Forms.Application]::SetSuspendState('Suspend',$false,$false)){\
                         throw 'Windows did not allow this PC to sleep'}",
                    )
                    .map(|_| "Welcome back".into())
                });
            }
            Action::Restart => {
                self.job.start("Restarting…", || {
                    sys::run_result("shutdown.exe", &["/r", "/t", "0"]).map(|_| "Restarting…".into())
                });
            }
            Action::ShutDown => {
                self.job.start("Shutting down…", || {
                    sys::run_result("shutdown.exe", &["/s", "/t", "0"]).map(|_| "Shutting down…".into())
                });
            }
        }
    }
}

impl Module for Page {
    fn ui(&mut self, ui: &mut Ui) {
        if let Some(result) = self.banner.track(ui, &mut self.job)
            && result.is_ok()
        {
            self.reload();
            // Close the editor and name box only when what they asked for is now stored.
            if self.env_edit.as_ref().is_some_and(|e| {
                self.env.iter().any(|v| v.name.eq_ignore_ascii_case(e.name.trim()) && v.value == e.final_value())
            }) {
                self.env_edit = None;
            }
            if self.next_name.as_deref().is_some_and(|n| n.eq_ignore_ascii_case(self.new_name.trim())) {
                self.new_name.clear();
            }
        }
        if let Some(action) = self.confirm.show(ui) {
            self.run_action(action);
        }

        self.about(ui);
        self.storage(ui);
        self.startup_apps(ui);
        self.environment(ui);
        self.power(ui);

        section(ui, "Related settings", |ui| {
            if nav_row(ui, icons::ROCKET_LAUNCH, "All startup apps", "Includes Store apps and the Startup folder") {
                sys::open("ms-settings:startupapps");
            }
            if nav_row(ui, icons::SLIDERS_HORIZONTAL, "Advanced system settings", "Performance, user profiles, system-wide variables") {
                sys::open("SystemPropertiesAdvanced.exe");
            }
            if nav_row(ui, icons::SHIELD, "System protection", "Restore points for your drives") {
                sys::open("SystemPropertiesProtection.exe");
            }
            if nav_row(ui, icons::MONITOR, "Remote Desktop", "Connect to this PC from another device") {
                sys::open("ms-settings:remotedesktop");
            }
            if nav_row(ui, icons::CPU, "Device Manager", "View and update hardware drivers") {
                sys::open("devmgmt.msc");
            }
        });
    }
}
