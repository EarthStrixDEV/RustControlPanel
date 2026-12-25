//! Programs and Features: uninstall, change or repair programs, remove Store apps,
//! and turn optional Windows features on or off.

use std::collections::{HashMap, HashSet};
use std::path::Path;

use eframe::egui::{self, Align2, Color32, FontId, Sense, Ui, UiBuilder, vec2};
use winreg::RegKey;
use winreg::enums::{HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE};

use crate::modules::Module;
use crate::sys::{self, Hive, Job, Loader};
use crate::ui_kit::*;

const UNINSTALL: &str = r"SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall";
const UNINSTALL_32: &str = r"SOFTWARE\WOW6432Node\Microsoft\Windows\CurrentVersion\Uninstall";

const TAB_LABELS: [&str; 3] = ["Programs", "Microsoft Store apps", "Windows features"];
const TAB_APPS: usize = 1;
const TAB_FEATURES: usize = 2;

const SORT_LABELS: [&str; 4] = ["Name", "Size", "Install date", "Publisher"];
const BY_SIZE: usize = 1;
const BY_DATE: usize = 2;
const BY_PUBLISHER: usize = 3;

const MONTHS: [&str; 12] =
    ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"];

/// Store packages that other things depend on and that are awkward to get back.
const KEEP_APPS: [&str; 6] = [
    "Microsoft.WindowsStore",
    "Microsoft.StorePurchaseApp",
    "Microsoft.DesktopAppInstaller",
    "Microsoft.SecHealthUI",
    "Microsoft.Winget.Source",
    "MicrosoftCorporationII.WinAppRuntime",
];

/// Friendly names come from the Start menu, whose app ids begin with the package family name.
const APPS_SCRIPT: &str = "$ProgressPreference='SilentlyContinue';$t=[string][char]9;$m=@{};\
    Get-StartApps|ForEach-Object{if($_.AppID -match '^(.+?)!'){$k=$matches[1];if(!$m[$k]){$m[$k]=$_.Name}}};\
    Get-AppxPackage|Where-Object{!$_.IsFramework -and !$_.NonRemovable -and $_.SignatureKind -ne 'System'}|\
    ForEach-Object{'app',$m[$_.PackageFamilyName],$_.Name,$_.Version,$_.PackageFullName -join $t}";

/// This class lists the same features as DISM but is readable without administrator rights.
const FEATURES_SCRIPT: &str = "$t=[string][char]9;\
    Get-CimInstance Win32_OptionalFeature|ForEach-Object{'ft',$_.Name,$_.Caption,$_.InstallState -join $t}";

/// Quote text for a PowerShell '…' string. PowerShell also accepts curly quotes as
/// string delimiters, so those have to be doubled too.
fn quoted(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('\'');
    for c in s.chars() {
        if matches!(c, '\'' | '\u{2018}' | '\u{2019}' | '\u{201A}' | '\u{201B}') {
            out.push(c);
        }
        out.push(c);
    }
    out.push('\'');
    out
}

// ---------------------------------------------------------------- data

/// A command registered by an installer, split into program and arguments.
#[derive(Clone)]
struct Launch {
    file: String,
    args: String,
}

struct Program {
    name: String,
    publisher: String,
    version: String,
    size_kb: Option<u32>,
    /// `yyyymmdd`, or 0 when unknown.
    installed: u32,
    /// Installed for everyone, so its installer will ask for an administrator.
    machine: bool,
    location: Option<String>,
    uninstall: Option<Launch>,
    change: Option<Launch>,
    repair: Option<Launch>,
    /// Lower-case name, for sorting.
    sort_name: String,
    /// Lower-case name and publisher, for searching.
    haystack: String,
}

struct StoreApp {
    title: String,
    package: String,
    version: String,
    full_name: String,
    in_start_menu: bool,
    keep: bool,
    haystack: String,
}

struct Feature {
    name: String,
    caption: String,
    /// `None` when Windows reports the state as unknown.
    on: Option<bool>,
    /// The files are not on this PC, so turning it on downloads them.
    needs_download: bool,
    haystack: String,
}

/// Replace `%NAME%` with the environment variable (registry strings may contain them).
fn expand_env(s: &str) -> String {
    let mut out = String::new();
    let mut rest = s;
    while let Some(start) = rest.find('%') {
        let Some(len) = rest[start + 1..].find('%') else { break };
        let name = &rest[start + 1..start + 1 + len];
        match std::env::var(name) {
            Ok(value) if !name.is_empty() => {
                out.push_str(&rest[..start]);
                out.push_str(&value);
                rest = &rest[start + len + 2..];
            }
            _ => {
                out.push_str(&rest[..start + 1]);
                rest = &rest[start + 1..];
            }
        }
    }
    out + rest
}

/// Split `"C:\a b\setup.exe" /x`, `C:\a b\setup.exe /x` or `winget uninstall …`.
fn split_command(command: &str) -> Option<Launch> {
    let command = expand_env(command.trim());
    let (file, args) = if let Some(rest) = command.strip_prefix('"') {
        rest.split_once('"')?
    } else {
        // ASCII lower-casing keeps byte offsets valid.
        let lower = command.to_ascii_lowercase();
        let unquoted_exe = lower
            .match_indices(".exe")
            .map(|(i, _)| i + 4)
            .filter(|end| command[*end..].is_empty() || command[*end..].starts_with(' '))
            .find(|end| !command[..*end].contains(' ') || Path::new(&command[..*end]).is_file());
        match unquoted_exe {
            Some(end) => command.split_at(end),
            None => command.split_once(' ').unwrap_or((&command, "")),
        }
    };
    let file = file.trim();
    (!file.is_empty()).then(|| Launch { file: file.to_string(), args: args.trim().to_string() })
}

fn is_guid(s: &str) -> bool {
    s.len() == 38
        && s.starts_with('{')
        && s.ends_with('}')
        && s[1..37].chars().all(|c| c.is_ascii_hexdigit() || c == '-')
}

fn msiexec(switch: &str, product: &str) -> Option<Launch> {
    Some(Launch { file: "msiexec.exe".into(), args: format!("{switch} {product}") })
}

fn valid_date(ymd: u32) -> bool {
    (19800101..=29991231).contains(&ymd)
        && (1..=12).contains(&(ymd / 100 % 100))
        && (1..=31).contains(&(ymd % 100))
}

/// The installer's own date, or (like the classic list) the day the entry was last written.
fn install_date(hive: Hive, path: &str, recorded: &str) -> u32 {
    if let Some(ymd) = recorded.parse().ok().filter(|d| valid_date(*d)) {
        return ymd;
    }
    let root = RegKey::predef(match hive {
        Hive::Machine => HKEY_LOCAL_MACHINE,
        Hive::User => HKEY_CURRENT_USER,
    });
    root.open_subkey(path)
        .and_then(|k| k.query_info())
        .map(|info| {
            let t = info.get_last_write_time_system();
            u32::from(t.wYear) * 10_000 + u32::from(t.wMonth) * 100 + u32::from(t.wDay)
        })
        .ok()
        .filter(|d| valid_date(*d))
        .unwrap_or(0)
}

fn load_programs() -> Vec<Program> {
    let mut found: HashMap<(String, String), Program> = HashMap::new();
    for (hive, root) in [
        (Hive::Machine, UNINSTALL),
        (Hive::Machine, UNINSTALL_32),
        (Hive::User, UNINSTALL),
    ] {
        for key in sys::reg_subkeys(hive, root) {
            let path = format!(r"{root}\{key}");
            let text = |name: &str| {
                sys::reg_string(hive, &path, name).map(|s| s.trim().to_string()).unwrap_or_default()
            };
            let flag = |name: &str| sys::reg_u32(hive, &path, name) == Some(1);
            let name = text("DisplayName");
            // Like the classic list: hide system components and updates that belong to another program.
            if name.is_empty() || flag("SystemComponent") || !text("ParentKeyName").is_empty() {
                continue;
            }
            let msi = flag("WindowsInstaller") && is_guid(&key);
            let allowed = |blocked_by: &str, command: Option<Launch>| {
                command.filter(|_| !flag(blocked_by))
            };
            let uninstall = allowed(
                "NoRemove",
                if msi { msiexec("/x", &key) } else { split_command(&text("UninstallString")) },
            );
            let change = allowed(
                "NoModify",
                if msi { msiexec("/i", &key) } else { split_command(&text("ModifyPath")) },
            );
            let repair = allowed("NoRepair", if msi { msiexec("/f", &key) } else { None });
            let location = Some(expand_env(text("InstallLocation").trim_matches('"')))
                .filter(|l| !l.is_empty() && Path::new(l).is_dir());

            let sort_name = name.to_lowercase();
            let fresh = Program {
                publisher: text("Publisher"),
                version: text("DisplayVersion"),
                size_kb: sys::reg_u32(hive, &path, "EstimatedSize").filter(|kb| *kb > 0),
                installed: install_date(hive, &path, &text("InstallDate")),
                machine: matches!(hive, Hive::Machine),
                location,
                uninstall,
                change,
                repair,
                haystack: String::new(),
                sort_name,
                name,
            };

            // The same program can be registered more than once; keep the fullest details.
            match found.entry((fresh.sort_name.clone(), fresh.version.clone())) {
                std::collections::hash_map::Entry::Vacant(slot) => {
                    slot.insert(fresh);
                }
                std::collections::hash_map::Entry::Occupied(mut slot) => {
                    let old = slot.get_mut();
                    if old.publisher.is_empty() {
                        old.publisher = fresh.publisher;
                    }
                    old.size_kb = old.size_kb.max(fresh.size_kb);
                    old.location = old.location.take().or(fresh.location);
                    // Commands travel together with the hive they came from.
                    if old.uninstall.is_none() && fresh.uninstall.is_some() {
                        old.uninstall = fresh.uninstall;
                        old.change = fresh.change;
                        old.repair = fresh.repair;
                        old.machine = fresh.machine;
                    }
                }
            }
        }
    }
    let mut list: Vec<Program> = found.into_values().collect();
    for p in &mut list {
        p.haystack = format!("{} {}", p.sort_name, p.publisher.to_lowercase());
    }
    list
}

fn load_apps() -> Vec<StoreApp> {
    let mut list: Vec<StoreApp> = sys::ps(APPS_SCRIPT)
        .lines()
        .filter_map(|line| {
            let f: Vec<&str> = line.split('\t').map(str::trim).collect();
            let ["app", friendly, package, version, full_name] = f[..] else { return None };
            let title = if friendly.is_empty() { package } else { friendly };
            Some(StoreApp {
                title: title.to_string(),
                package: package.to_string(),
                version: version.to_string(),
                full_name: full_name.to_string(),
                in_start_menu: !friendly.is_empty(),
                keep: KEEP_APPS.iter().any(|k| package.starts_with(k)),
                haystack: format!("{title} {package}").to_lowercase(),
            })
        })
        .collect();
    list.sort_by_key(|a| a.title.to_lowercase());
    list
}

fn load_features() -> Vec<Feature> {
    let mut list: Vec<Feature> = sys::ps(FEATURES_SCRIPT)
        .lines()
        .filter_map(|line| {
            let f: Vec<&str> = line.split('\t').map(str::trim).collect();
            let ["ft", name, caption, state] = f[..] else { return None };
            let caption = if caption.is_empty() { name } else { caption };
            Some(Feature {
                name: name.to_string(),
                caption: caption.to_string(),
                on: match state {
                    "1" => Some(true),
                    "2" | "3" => Some(false),
                    _ => None,
                },
                needs_download: state == "3",
                haystack: format!("{caption} {name}").to_lowercase(),
            })
        })
        .collect();
    list.sort_by_key(|f| f.caption.to_lowercase());
    list
}

fn sort_programs(list: &mut [Program], sort: usize) {
    list.sort_by(|a, b| {
        let by_name = || a.sort_name.cmp(&b.sort_name).then_with(|| a.version.cmp(&b.version));
        match sort {
            BY_SIZE => b.size_kb.cmp(&a.size_kb).then_with(by_name),
            BY_DATE => b.installed.cmp(&a.installed).then_with(by_name),
            // Programs without a publisher go last.
            BY_PUBLISHER => (a.publisher.is_empty(), a.publisher.to_lowercase())
                .cmp(&(b.publisher.is_empty(), b.publisher.to_lowercase()))
                .then_with(by_name),
            _ => by_name(),
        }
    });
}

fn format_size(kb: u64) -> String {
    let mb = kb as f64 / 1024.0;
    if mb >= 1024.0 {
        format!("{:.1} GB", mb / 1024.0)
    } else if mb >= 10.0 {
        format!("{mb:.0} MB")
    } else if mb >= 1.0 {
        format!("{mb:.1} MB")
    } else {
        format!("{kb} KB")
    }
}

fn format_date(ymd: u32) -> String {
    match MONTHS.get((ymd / 100 % 100).wrapping_sub(1) as usize) {
        Some(month) => format!("{} {month} {}", ymd % 100, ymd / 10_000),
        None => "—".to_string(),
    }
}

// ---------------------------------------------------------------- actions

/// Start an installer in its own window. Going through the shell lets it ask for elevation itself.
fn start_installer(cmd: &Launch, done: &str) -> Result<String, String> {
    let args = if cmd.args.is_empty() {
        String::new()
    } else {
        format!(" -ArgumentList {}", quoted(&cmd.args))
    };
    sys::ps_result(&format!("Start-Process -FilePath {}{args}", quoted(&cmd.file)))
        .map(|_| done.to_string())
        .map_err(|e| {
            if e.contains("canceled by the user") {
                "Cancelled at the administrator prompt".to_string()
            } else if e.contains("cannot find the file") {
                format!("The installer is missing: {}", cmd.file)
            } else {
                e
            }
        })
}

fn csv_field(s: &str) -> String {
    format!("\"{}\"", s.replace('"', "\"\""))
}

fn to_csv(list: &[Program]) -> String {
    // The BOM makes Excel read non-English names correctly.
    let mut csv = String::from("\u{feff}Name,Version,Publisher,Size (MB),Install date\r\n");
    for p in list {
        let size = p.size_kb.map(|kb| format!("{:.1}", f64::from(kb) / 1024.0)).unwrap_or_default();
        let (y, m, d) = (p.installed / 10_000, p.installed / 100 % 100, p.installed % 100);
        let date = if p.installed > 0 { format!("{y:04}-{m:02}-{d:02}") } else { String::new() };
        let fields = [&p.name, &p.version, &p.publisher, &size, &date].map(|f| csv_field(f));
        csv.push_str(&fields.join(","));
        csv.push_str("\r\n");
    }
    csv
}

fn save_csv(csv: &str) -> Result<String, String> {
    let out = sys::ps_result(
        "[Environment]::GetFolderPath('Desktop');\
         (Get-Date).ToString('yyyy-MM-dd HHmmss',[Globalization.CultureInfo]::InvariantCulture)",
    )?;
    let mut lines = out.lines().map(str::trim);
    let (Some(desktop), Some(stamp)) = (lines.next().filter(|d| !d.is_empty()), lines.next()) else {
        return Err("Windows did not report where your Desktop is".into());
    };
    let name = format!("Installed programs {stamp}.csv");
    std::fs::write(Path::new(desktop).join(&name), csv).map_err(|e| format!("Could not save the list: {e}"))?;
    sys::spawn("explorer.exe", &[desktop]);
    Ok(format!("Saved “{name}” on your Desktop"))
}

fn set_feature(name: &str, caption: &str, on: bool) -> Result<String, String> {
    let command = if on { "Enable-WindowsOptionalFeature -All" } else { "Disable-WindowsOptionalFeature" };
    let out = sys::ps_elevated(&format!(
        "$ProgressPreference='SilentlyContinue';\
         $r={command} -Online -NoRestart -WarningAction SilentlyContinue -FeatureName {};\
         if($r.RestartNeeded){{'restart'}}else{{'done'}}",
        quoted(name)
    ))?;
    let state = if on { "on" } else { "off" };
    Ok(if out.contains("restart") {
        format!("{caption} will be {state} after you restart this PC")
    } else {
        format!("{caption} is now {state}")
    })
}

enum Action {
    Uninstall { name: String, cmd: Launch },
    Installer { name: String, cmd: Launch },
    RemoveApp { title: String, full_name: String },
    SetFeature { name: String, caption: String, on: bool },
}

/// What the user pressed in a program's action strip.
enum Pressed {
    Uninstall,
    Change,
    Repair,
    Open,
    Copy,
}

// ---------------------------------------------------------------- page

pub struct Page {
    tab: usize,
    programs: Loader<Vec<Program>>,
    filter: String,
    sort: usize,
    /// Sort order the loaded list is currently in.
    sorted_by: Option<usize>,
    /// `(sort_name, version)` of the row whose actions are visible.
    expanded: Option<(String, String)>,
    /// An uninstaller was started, so re-read the list whenever the user comes back.
    watch_focus: bool,
    was_focused: bool,

    apps: Option<Loader<Vec<StoreApp>>>,
    app_filter: String,
    show_components: bool,

    features: Option<Loader<Vec<Feature>>>,
    feature_filter: String,
    feature_state: usize,
    /// Feature being changed right now.
    changing: Option<String>,
    needs_restart: HashSet<String>,

    confirm: Confirm<Action>,
    banner: Banner,
    job: Job,
}

pub fn new() -> Box<dyn Module> {
    Box::new(Page {
        tab: 0,
        programs: Loader::new(load_programs),
        filter: String::new(),
        sort: 0,
        sorted_by: None,
        expanded: None,
        watch_focus: false,
        was_focused: true,
        apps: None,
        app_filter: String::new(),
        show_components: false,
        features: None,
        feature_filter: String::new(),
        feature_state: 0,
        changing: None,
        needs_restart: HashSet::new(),
        confirm: Confirm::default(),
        banner: Banner::default(),
        job: Job::default(),
    })
}

impl Module for Page {
    fn ui(&mut self, ui: &mut Ui) {
        if let Some(result) = self.banner.track(ui, &mut self.job) {
            self.job_finished(&result);
        }
        if let Some(action) = self.confirm.show(ui) {
            self.run(action);
        }
        let focused = ui.input(|i| i.focused);
        if focused && !self.was_focused && self.watch_focus && !self.programs.is_loading() {
            self.programs.reload(load_programs);
        }
        self.was_focused = focused;

        ui.vertical_centered(|ui| segmented(ui, &mut self.tab, &TAB_LABELS));
        ui.add_space(4.0);
        match self.tab {
            TAB_APPS => self.apps_tab(ui),
            TAB_FEATURES => self.features_tab(ui),
            _ => self.programs_tab(ui),
        }

        section(ui, "Related settings", |ui| {
            if nav_row(ui, icons::PACKAGE, "Classic program list", "Opens Programs and Features in Windows") {
                sys::open("appwiz.cpl");
            }
            if nav_row(ui, icons::SQUARES_FOUR, "Installed apps", "Move or reset apps in Windows Settings") {
                sys::open("ms-settings:appsfeatures");
            }
            if nav_row(ui, icons::STAR, "Default apps", "Choose which apps open your files and links") {
                sys::open("ms-settings:defaultapps");
            }
        });
    }
}

impl Page {
    fn job_finished(&mut self, result: &Result<String, String>) {
        let changed = self.changing.take();
        let Ok(message) = result else { return };
        if let Some(name) = changed {
            if message.contains("restart") {
                self.needs_restart.insert(name);
            }
            if let Some(features) = &mut self.features {
                features.reload(load_features);
            }
        }
        if let Some(apps) = &mut self.apps {
            apps.reload(load_apps);
        }
    }

    fn run(&mut self, action: Action) {
        match action {
            Action::Uninstall { name, cmd } => {
                self.watch_focus |= self.job.start(&format!("Opening the uninstaller for {name}…"), move || {
                    start_installer(&cmd, "Follow the steps in the uninstaller window. This list updates when you come back.")
                });
            }
            Action::Installer { name, cmd } => {
                self.watch_focus |= self.job.start(&format!("Opening setup for {name}…"), move || {
                    start_installer(&cmd, "Follow the steps in the setup window")
                });
            }
            Action::RemoveApp { title, full_name } => {
                self.job.start(&format!("Removing {title}…"), move || {
                    sys::ps_result(&format!(
                        "$ProgressPreference='SilentlyContinue';Remove-AppxPackage -Package {}",
                        quoted(&full_name)
                    ))
                    .map(|_| format!("{title} was removed"))
                });
            }
            Action::SetFeature { name, caption, on } => {
                let verb = if on { "on" } else { "off" };
                let feature = name.clone();
                if self.job.start(
                    &format!("Turning {verb} {caption}… This can take a few minutes."),
                    move || set_feature(&name, &caption, on),
                ) {
                    self.changing = Some(feature);
                }
            }
        }
    }

    // ------------------------------------------------------------ programs

    fn programs_tab(&mut self, ui: &mut Ui) {
        let was_loading = self.programs.is_loading();
        if let Some(list) = self.programs.get_mut(ui) {
            if self.sorted_by != Some(self.sort) {
                sort_programs(list, self.sort);
                self.sorted_by = Some(self.sort);
            }
        }
        // A list that arrived this frame is unsorted.
        if was_loading
            && !self.programs.is_loading()
            && let Some(list) = self.programs.get_mut(ui)
        {
            sort_programs(list, self.sort);
        }

        let busy = self.job.busy();
        let (mut export, mut refresh) = (false, false);
        section(ui, "", |ui| {
            ui.add_space(7.0);
            search_field(ui, &mut self.filter, "Search by name or publisher");
            ui.add_space(7.0);
            row_with(ui, "Sort by", "", |ui| segmented(ui, &mut self.sort, &SORT_LABELS));
            row_with(ui, "Export list", "Saves every program to a spreadsheet file on your Desktop", |ui| {
                export = ui.add_enabled_ui(!busy, |ui| button(ui, "Export")).inner.clicked();
                refresh = button(ui, "Refresh").clicked();
            });
        });
        if refresh {
            self.programs.reload(load_programs);
        }

        let Some(list) = self.programs.get(ui) else {
            section(ui, "Installed programs", |ui| loading(ui, "Reading installed programs…"));
            return;
        };
        if export {
            let csv = to_csv(list);
            self.job.start("Saving the list…", move || save_csv(&csv));
        }

        let needle = self.filter.trim().to_lowercase();
        let shown: Vec<&Program> = list.iter().filter(|p| p.haystack.contains(&needle)).collect();
        let total: u64 = shown.iter().filter_map(|p| p.size_kb).map(u64::from).sum();
        let count = if needle.is_empty() {
            format!("{} installed programs", list.len())
        } else {
            format!("{} of {} programs", shown.len(), list.len())
        };
        let title = if total > 0 { format!("{count} · {}", format_size(total)) } else { count };

        let mut pressed: Option<(&Program, Pressed)> = None;
        section(ui, &title, |ui| {
            if list.is_empty() {
                empty_state(ui, icons::PACKAGE, "No installed programs found");
            } else if shown.is_empty() {
                empty_state(ui, icons::MAGNIFYING_GLASS, "No programs match your search");
            }
            for p in shown {
                let open = self
                    .expanded
                    .as_ref()
                    .is_some_and(|(name, version)| *name == p.sort_name && *version == p.version);
                if program_row(ui, p, open) {
                    self.expanded = (!open).then(|| (p.sort_name.clone(), p.version.clone()));
                }
                if open && let Some(what) = program_actions(ui, p, busy) {
                    pressed = Some((p, what));
                }
            }
        });
        hint(ui, "Select a program to see what you can do with it. Sizes are estimates reported by each installer.");

        let Some((p, what)) = pressed else { return };
        let title = p.name.as_str();
        match what {
            Pressed::Uninstall => {
                if let Some(cmd) = &p.uninstall {
                    self.confirm.ask(
                        &format!("Uninstall {title}?"),
                        "Its own uninstaller will open. The program and possibly its settings will be removed from this PC.",
                        "Uninstall",
                        true,
                        Action::Uninstall { name: p.name.clone(), cmd: cmd.clone() },
                    );
                }
            }
            Pressed::Change => {
                if let Some(cmd) = &p.change {
                    self.confirm.ask(
                        &format!("Change {title}?"),
                        "Its setup program will open so you can add, remove or repair parts of it.",
                        "Open setup",
                        false,
                        Action::Installer { name: p.name.clone(), cmd: cmd.clone() },
                    );
                }
            }
            Pressed::Repair => {
                if let Some(cmd) = &p.repair {
                    self.confirm.ask(
                        &format!("Repair {title}?"),
                        "Windows will start reinstalling missing or damaged files right away. Close the program first.",
                        "Repair",
                        false,
                        Action::Installer { name: p.name.clone(), cmd: cmd.clone() },
                    );
                }
            }
            Pressed::Open => {
                if let Some(folder) = &p.location {
                    sys::spawn("explorer.exe", &[folder]);
                }
            }
            Pressed::Copy => {
                ui.ctx().copy_text(format!("{} {}", p.name, p.version).trim().to_string());
                self.banner.ok("Name and version copied");
            }
        }
    }

    // ------------------------------------------------------------ Store apps

    fn apps_tab(&mut self, ui: &mut Ui) {
        section(ui, "", |ui| {
            ui.add_space(7.0);
            search_field(ui, &mut self.app_filter, "Search Microsoft Store apps");
            ui.add_space(7.0);
            toggle_row(
                ui,
                "Show background components",
                "Codecs, extensions and helpers that have no Start menu entry",
                &mut self.show_components,
            );
        });

        let busy = self.job.busy();
        let loader = self.apps.get_or_insert_with(|| Loader::new(load_apps));
        let Some(list) = loader.get(ui) else {
            section(ui, "Installed for you", |ui| loading(ui, "Reading Microsoft Store apps…"));
            return;
        };
        let needle = self.app_filter.trim().to_lowercase();
        let shown: Vec<&StoreApp> = list
            .iter()
            .filter(|a| (a.in_start_menu || self.show_components) && a.haystack.contains(&needle))
            .collect();
        section(ui, &format!("{} apps installed for you", shown.len()), |ui| {
            if shown.is_empty() {
                empty_state(ui, icons::STOREFRONT, "No apps to show");
            }
            for a in shown {
                let subtitle = if a.title == a.package {
                    format!("Version {}", a.version)
                } else {
                    format!("{} · {}", a.package, a.version)
                };
                let remove = item_row(ui, icons::STOREFRONT, &a.title, &subtitle, |ui| {
                    if a.keep {
                        badge(ui, "Needed by Windows", pal(ui).text2);
                        return false;
                    }
                    ui.add_enabled_ui(!busy, |ui| danger_button(ui, "Remove")).inner.clicked()
                });
                if remove {
                    self.confirm.ask(
                        &format!("Remove {}?", a.title),
                        "The app and the data it stores on this PC will be deleted for your account. You can install most apps again from Microsoft Store.",
                        "Remove",
                        true,
                        Action::RemoveApp { title: a.title.clone(), full_name: a.full_name.clone() },
                    );
                }
            }
        });
        hint(ui, "Only your account is affected. Apps that are built into Windows are not listed.");
    }

    // ------------------------------------------------------------ Windows features

    fn features_tab(&mut self, ui: &mut Ui) {
        section(ui, "", |ui| {
            ui.add_space(7.0);
            search_field(ui, &mut self.feature_filter, "Search Windows features");
            ui.add_space(7.0);
            row_with(ui, "Show", "Turning a feature on or off needs an administrator", |ui| {
                segmented(ui, &mut self.feature_state, &["All", "On", "Off"]);
                admin_badge(ui);
            });
        });

        let busy = self.job.busy();
        let loader = self.features.get_or_insert_with(|| Loader::new(load_features));
        let Some(list) = loader.get(ui) else {
            section(ui, "Windows features", |ui| loading(ui, "Reading Windows features…"));
            return;
        };
        let needle = self.feature_filter.trim().to_lowercase();
        let shown: Vec<&Feature> = list
            .iter()
            .filter(|f| match self.feature_state {
                1 => f.on == Some(true),
                2 => f.on == Some(false),
                _ => true,
            })
            .filter(|f| f.haystack.contains(&needle))
            .collect();
        section(ui, &format!("{} of {} Windows features", shown.len(), list.len()), |ui| {
            if list.is_empty() {
                empty_state(ui, icons::PUZZLE_PIECE, "Windows did not report its features. Use the Windows dialog below.");
            } else if shown.is_empty() {
                empty_state(ui, icons::MAGNIFYING_GLASS, "No features match your search");
            }
            for f in shown {
                let subtitle = if f.needs_download {
                    format!("{} · Downloads from Windows Update", f.name)
                } else {
                    f.name.clone()
                };
                let mut on = f.on.unwrap_or(false);
                let toggled = row_with(ui, &f.caption, &subtitle, |ui| {
                    if f.on.is_none() {
                        badge(ui, "Unknown", pal(ui).text2);
                        return false;
                    }
                    let changed = ui.add_enabled_ui(!busy, |ui| toggle(ui, &mut on)).inner.changed();
                    if self.needs_restart.contains(&f.name) {
                        badge(ui, "Restart to finish", pal(ui).orange);
                    }
                    changed
                });
                if toggled {
                    let (title, body, ok) = if on {
                        (
                            format!("Turn on {}?", f.caption),
                            "Windows will add this feature and anything it depends on. You may need to restart this PC to finish.",
                            "Turn on",
                        )
                    } else {
                        (
                            format!("Turn off {}?", f.caption),
                            "Programs that rely on this feature will stop working. You may need to restart this PC to finish.",
                            "Turn off",
                        )
                    };
                    let action = Action::SetFeature { name: f.name.clone(), caption: f.caption.clone(), on };
                    self.confirm.ask(&title, body, ok, !on, action);
                }
            }
        });
        section(ui, "", |ui| {
            if nav_row(ui, icons::PUZZLE_PIECE, "Turn Windows features on or off", "Opens the Windows dialog") {
                sys::open("OptionalFeatures.exe");
            }
        });
    }
}

/// Right-aligned text in a fixed-width column.
fn cell(ui: &mut Ui, text: &str, width: f32, color: Color32) {
    let (rect, _) = ui.allocate_exact_size(vec2(width, 20.0), Sense::hover());
    ui.painter().text(rect.right_center(), Align2::RIGHT_CENTER, text, FontId::proportional(13.0), color);
}

/// Returns true when the row was clicked.
fn program_row(ui: &mut Ui, p: &Program, open: bool) -> bool {
    let subtitle = match (p.publisher.is_empty(), p.version.is_empty()) {
        (false, false) => format!("{} · {}", p.publisher, p.version),
        (false, true) => p.publisher.clone(),
        (true, false) => format!("Version {}", p.version),
        (true, true) => "Unknown publisher".to_string(),
    };
    let size = p.size_kb.map_or_else(|| "—".to_string(), |kb| format_size(kb.into()));
    let color = pal(ui).text2;
    let row = ui.scope_builder(UiBuilder::new().sense(Sense::click()), |ui| {
        // Selectable text would swallow clicks meant for the row.
        ui.style_mut().interaction.selectable_labels = false;
        item_row(ui, icons::APP_WINDOW, &p.name, &subtitle, |ui| {
            let glyph = if open { icons::CARET_UP } else { icons::DOTS_THREE };
            let more = button(ui, glyph).on_hover_text("Uninstall, change and more").clicked();
            cell(ui, &size, 64.0, color);
            cell(ui, &format_date(p.installed), 88.0, color);
            more
        })
    });
    row.inner || row.response.on_hover_cursor(egui::CursorIcon::PointingHand).clicked()
}

fn program_actions(ui: &mut Ui, p: &Program, busy: bool) -> Option<Pressed> {
    let mut pressed = None;
    ui.horizontal_wrapped(|ui| {
        ui.spacing_mut().item_spacing = vec2(8.0, 6.0);
        ui.add_space(24.0);
        ui.add_enabled_ui(!busy, |ui| {
            if p.uninstall.is_some() && danger_button(ui, "Uninstall").clicked() {
                pressed = Some(Pressed::Uninstall);
            }
            if p.change.is_some() && button(ui, "Change").clicked() {
                pressed = Some(Pressed::Change);
            }
            if p.repair.is_some() && button(ui, "Repair").clicked() {
                pressed = Some(Pressed::Repair);
            }
        });
        if p.location.is_some() && button(ui, "Open folder").clicked() {
            pressed = Some(Pressed::Open);
        }
        if button(ui, "Copy name").clicked() {
            pressed = Some(Pressed::Copy);
        }
        if p.machine && (p.uninstall.is_some() || p.change.is_some()) {
            admin_badge(ui);
        }
        if p.uninstall.is_none() {
            let color = pal(ui).text2;
            ui.colored_label(color, "Its installer does not allow removal here");
        }
    });
    ui.add_space(12.0);
    pressed
}

#[cfg(test)]
mod tests {
    use super::*;

    fn split(command: &str) -> (String, String) {
        let l = split_command(command).unwrap();
        (l.file, l.args)
    }

    #[test]
    fn splits_uninstall_commands() {
        let pair = |a: &str, b: &str| (a.to_string(), b.to_string());
        assert_eq!(split(r#""C:\A b\setup.exe"  /uninstall "x y""#), pair(r"C:\A b\setup.exe", r#"/uninstall "x y""#));
        assert_eq!(split("MsiExec.exe /X{1}"), pair("MsiExec.exe", "/X{1}"));
        assert_eq!(split(r"C:\LINE\LineUnInst.exe"), pair(r"C:\LINE\LineUnInst.exe", ""));
        assert_eq!(split("winget uninstall --id a.b"), pair("winget", "uninstall --id a.b"));
        assert!(split_command("").is_none());
        assert_eq!(expand_env("100% %NOPE_X% a"), "100% %NOPE_X% a");
    }

    #[test]
    fn quotes_curly_apostrophes() {
        assert_eq!(quoted("O'Neil’s"), "'O''Neil’’s'");
    }

    #[test]
    fn checks_dates_and_guids() {
        assert!(!valid_date(20262927));
        assert_eq!(format_date(20251216), "16 Dec 2025");
        assert_eq!(format_date(0), "—");
        assert!(is_guid("{01A75E1E-7567-11F0-B81F-54BF64A63C26}"));
        assert!(!is_guid("{01A75E1E-7567-11F0-B81F-54BF64A63C26} & calc"));
    }
}
