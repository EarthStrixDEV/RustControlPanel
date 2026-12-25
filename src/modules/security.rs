//! Security and Maintenance — antivirus, firewall, UAC and updates: status and controls.

use eframe::egui::{Color32, Ui};

use crate::modules::Module;
use crate::modules::system::{ps_lit, shorten};
use crate::sys::{self, Hive, Job, Loader};
use crate::ui_kit::*;

const POLICIES: &str = r"SOFTWARE\Microsoft\Windows\CurrentVersion\Policies\System";

/// How worrying a status is; decides the badge colour.
#[derive(Clone, Copy, PartialEq)]
enum Level {
    Good,
    Warn,
    Bad,
    Neutral,
}

fn color(ui: &Ui, level: Level) -> Color32 {
    let p = pal(ui);
    match level {
        Level::Good => p.green,
        Level::Warn => p.orange,
        Level::Bad => p.red,
        Level::Neutral => p.text2,
    }
}

fn status_row(ui: &mut Ui, icon: &str, title: &str, desc: &str, badge_text: &str, level: Level) {
    let c = color(ui, level);
    item_row(ui, icon, title, desc, |ui| badge(ui, badge_text, c));
}

// ------------------------------------------------------------------ data

/// A product registered with Windows Security Center.
struct Product {
    name: String,
    /// 0 = off, 1 = on, 2 = snoozed, 3 = expired.
    state: u32,
    outdated: bool,
}

impl Product {
    /// Parses `productState|displayName`.
    fn parse(text: &str) -> Option<Self> {
        let (state, name) = text.split_once('|')?;
        let bits: u32 = state.trim().parse().ok()?;
        let name = name.trim();
        (!name.is_empty()).then(|| Self {
            name: name.to_string(),
            state: (bits >> 12) & 0xF,
            outdated: (bits >> 4) & 0xF != 0,
        })
    }

    fn is_on(&self) -> bool {
        self.state == 1
    }

    fn status(&self) -> (&'static str, Level) {
        match self.state {
            1 if self.outdated => ("Out of date", Level::Warn),
            1 => ("On", Level::Good),
            2 => ("Snoozed", Level::Warn),
            3 => ("Expired", Level::Bad),
            _ => ("Off", Level::Neutral),
        }
    }
}

struct Defender {
    /// The Defender service answers commands (also true in passive mode).
    service: bool,
    antivirus: bool,
    real_time: bool,
    /// Age of the virus definitions in days, when Windows knows it.
    definitions_age: Option<u32>,
    last_quick: String,
    last_full: String,
}

#[derive(Default)]
struct Protection {
    defender: Option<Defender>,
    /// Antivirus products other than Microsoft Defender.
    others: Vec<Product>,
}

impl Protection {
    fn active_other(&self) -> Option<&Product> {
        self.others.iter().find(|p| p.is_on())
    }
}

fn load_protection() -> Protection {
    let out = sys::ps(
        "$c=[Globalization.CultureInfo]::InvariantCulture;\
         function D($d){if($d){$d.ToString('d MMM yyyy, HH:mm',$c)}};$m=Get-MpComputerStatus;\
         if($m){\"defender=$($m.AMServiceEnabled)|$($m.AntivirusEnabled)|$($m.RealTimeProtectionEnabled)|\
         $($m.AntivirusSignatureAge)|$(D $m.QuickScanEndTime)|$(D $m.FullScanEndTime)\"};\
         Get-CimInstance -Namespace root/SecurityCenter2 AntiVirusProduct|%{\"product=$($_.productState)|$($_.displayName)\"}",
    );
    let mut result = Protection::default();
    for (key, value) in pairs(&out) {
        match key {
            "defender" => {
                let mut parts = value.split('|').map(str::trim);
                let mut flag = || parts.next().is_some_and(|v| v.eq_ignore_ascii_case("true"));
                let (service, antivirus, real_time) = (flag(), flag(), flag());
                result.defender = Some(Defender {
                    service,
                    antivirus,
                    real_time,
                    // 65535 means "never updated / not running".
                    definitions_age: parts.next().and_then(|v| v.parse().ok()).filter(|d| *d < 65535),
                    last_quick: parts.next().unwrap_or_default().to_string(),
                    last_full: parts.next().unwrap_or_default().to_string(),
                });
            }
            "product" => {
                if let Some(p) = Product::parse(value) {
                    let is_defender = p.name.ends_with("Defender") || p.name.ends_with("Defender Antivirus");
                    if !is_defender && !result.others.iter().any(|o| o.name == p.name) {
                        result.others.push(p);
                    }
                }
            }
            _ => {}
        }
    }
    result
}

struct Profile {
    name: String,
    on: bool,
    in_use: bool,
    /// Set by Group Policy, so changing it here would have no effect.
    managed: bool,
}

#[derive(Default)]
struct Firewall {
    profiles: Vec<Profile>,
    others: Vec<Product>,
}

fn load_firewall() -> Firewall {
    // ActiveStore is the effective result, including Group Policy overrides.
    let out = sys::ps(
        "$p=Get-NetFirewallProfile -PolicyStore ActiveStore;if(!$p){$p=Get-NetFirewallProfile};\
         $r=@{};Get-NetFirewallProfile -PolicyStore RSOP|%{$r[$_.Name]=[string]$_.Enabled};\
         $p|%{\"profile=$($_.Name)|$($_.Enabled)|$($r[$_.Name] -in 'True','False')\"};\
         Get-NetConnectionProfile|%{\"network=$($_.NetworkCategory)\"};\
         Get-CimInstance -Namespace root/SecurityCenter2 FirewallProduct|%{\"product=$($_.productState)|$($_.displayName)\"}",
    );
    let mut result = Firewall::default();
    for (key, value) in pairs(&out) {
        match key {
            "profile" => {
                let parts: Vec<&str> = value.split('|').collect();
                if let [name, on, managed] = parts[..] {
                    result.profiles.push(Profile {
                        name: name.to_string(),
                        on: on.eq_ignore_ascii_case("true"),
                        in_use: false,
                        managed: managed.eq_ignore_ascii_case("true"),
                    });
                }
            }
            // "DomainAuthenticated", "Private" or "Public"
            "network" => {
                for p in result.profiles.iter_mut().filter(|p| value.starts_with(&p.name)) {
                    p.in_use = true;
                }
            }
            "product" => result.others.extend(Product::parse(value)),
            _ => {}
        }
    }
    result
}

#[derive(Default)]
struct Updates {
    installed: Option<String>,
    installed_days: Option<u32>,
    checked: Option<String>,
    restart_needed: bool,
}

fn load_updates() -> Updates {
    // The Windows Update agent reports UTC; Get-HotFix is the fallback.
    let out = sys::ps(
        "$c=[Globalization.CultureInfo]::InvariantCulture;\
         function L($d){if($d -and $d.Year -gt 2000){[DateTime]::SpecifyKind($d,'Utc').ToLocalTime()}};\
         $r=(New-Object -ComObject Microsoft.Update.AutoUpdate).Results;\
         $i=L $r.LastInstallationSuccessDate;$s=L $r.LastSearchSuccessDate;\
         if(!$i){$i=(Get-HotFix|sort InstalledOn|select -Last 1).InstalledOn};\
         if($i){'installed='+$i.ToString('d MMM yyyy',$c);'days='+[Math]::Max(0,((Get-Date).Date-$i.Date).Days)};\
         if($s){'checked='+$s.ToString('d MMM yyyy, HH:mm',$c)};\
         'restart='+(Test-Path 'HKLM:\\SOFTWARE\\Microsoft\\Windows\\CurrentVersion\\WindowsUpdate\\Auto Update\\RebootRequired')",
    );
    let mut result = Updates::default();
    for (key, value) in pairs(&out) {
        match key {
            "installed" => result.installed = Some(value.to_string()),
            "days" => result.installed_days = value.parse().ok(),
            "checked" => result.checked = Some(value.to_string()),
            "restart" => result.restart_needed = value.eq_ignore_ascii_case("true"),
            _ => {}
        }
    }
    result
}

fn pairs(out: &str) -> impl Iterator<Item = (&str, &str)> {
    out.lines().filter_map(|l| l.trim().split_once('='))
}

struct Hotfix {
    id: String,
    kind: String,
    date: String,
}

fn load_history() -> Vec<Hotfix> {
    sys::ps(
        "$c=[Globalization.CultureInfo]::InvariantCulture;\
         Get-HotFix|sort InstalledOn -Descending|select -First 10|%{$d='';\
         if($_.InstalledOn){$d=$_.InstalledOn.ToString('d MMM yyyy',$c)};($_.HotFixID,$_.Description,$d) -join \"`t\"}",
    )
    .lines()
    .filter_map(|line| {
        let mut f = line.split('\t').map(|v| v.trim().to_string());
        Some(Hotfix {
            id: f.next().filter(|id| !id.is_empty())?,
            kind: f.next().unwrap_or_default(),
            date: f.next().unwrap_or_default(),
        })
    })
    .collect()
}

struct Threat {
    name: String,
    found: String,
    handled: bool,
}

fn load_threats() -> Vec<Threat> {
    sys::ps(
        "$c=[Globalization.CultureInfo]::InvariantCulture;$n=@{};Get-MpThreat|%{$n[[string]$_.ThreatID]=$_.ThreatName};\
         Get-MpThreatDetection|sort InitialDetectionTime -Descending|select -First 10|%{\
         $t=$n[[string]$_.ThreatID];if(!$t){$t=\"Threat $($_.ThreatID)\"};$d='';\
         if($_.InitialDetectionTime){$d=$_.InitialDetectionTime.ToString('d MMM yyyy, HH:mm',$c)};\
         ($t,$d,$_.ActionSuccess) -join \"`t\"}",
    )
    .lines()
    .filter_map(|line| {
        let mut f = line.split('\t').map(str::trim);
        Some(Threat {
            name: f.next().filter(|n| !n.is_empty())?.to_string(),
            found: f.next().unwrap_or_default().to_string(),
            handled: f.next().is_some_and(|v| v.eq_ignore_ascii_case("true")),
        })
    })
    .collect()
}

// ------------------------------------------------------------------ User Account Control

/// The four positions of the Windows slider, strictest first:
/// label, ConsentPromptBehaviorAdmin, PromptOnSecureDesktop.
const UAC_LEVELS: [(&str, u32, u32); 4] = [
    ("Always notify", 2, 1),
    ("Notify for app changes", 5, 1),
    ("Notify without dimming", 5, 0),
    ("Never notify", 0, 0),
];

struct Uac {
    desc: &'static str,
    level: Level,
    /// Index into `UAC_LEVELS`, when it is one of the standard positions.
    choice: Option<usize>,
}

fn read_uac() -> Uac {
    let value = |name| sys::reg_u32(Hive::Machine, POLICIES, name);
    let (enabled, admin) = (value("EnableLUA"), value("ConsentPromptBehaviorAdmin"));
    let secure = value("PromptOnSecureDesktop").unwrap_or(1);
    let choice = UAC_LEVELS.iter().position(|(_, a, s)| admin == Some(*a) && secure == *s);
    let (desc, level) = match (enabled, choice) {
        (Some(0), _) => ("Off: apps can change this PC without asking", Level::Bad),
        (None, _) => ("The current level could not be read", Level::Neutral),
        (_, Some(0)) => ("Asks when apps or you make changes to Windows", Level::Good),
        (_, Some(1)) => ("Asks when apps try to make changes to this PC", Level::Good),
        (_, Some(2)) => ("Asks when apps make changes, without dimming the screen", Level::Warn),
        (_, Some(_)) => ("Administrators are never asked before changes", Level::Warn),
        (_, None) => ("Uses a custom policy", Level::Good),
    };
    Uac { desc, level, choice: choice.filter(|_| enabled != Some(0)) }
}

// ------------------------------------------------------------------ actions (run inside a Job)

/// Defender commands work for standard users on some PCs and not on others, so
/// administrator rights are requested only after Windows says they are needed.
fn defender(script: &str) -> Result<String, String> {
    match sys::ps_result(script) {
        Err(e) if !sys::is_admin() && needs_admin(&e) => sys::ps_elevated(script),
        result => result,
    }
}

fn needs_admin(error: &str) -> bool {
    let e = error.to_lowercase();
    e.contains("0x80070005") || (e.contains("access") && e.contains("denied")) || e.contains("administrator") || e.contains("privilege")
}

fn set_firewall(profile: &str, on: bool) -> Result<String, String> {
    let (name, value) = (ps_lit(profile), if on { "True" } else { "False" });
    sys::ps_elevated(&format!(
        "Set-NetFirewallProfile -Name {name} -Enabled {value};\
         $now=[string](Get-NetFirewallProfile -Name {name} -PolicyStore ActiveStore).Enabled;\
         if($now -ne '{value}'){{throw 'The change was saved, but a policy from your organization overrides it'}}"
    ))
    .map(|_| format!("Firewall turned {} for {} networks", if on { "on" } else { "off" }, profile.to_lowercase()))
}

fn set_real_time(on: bool) -> Result<String, String> {
    let disable = if on { "$false" } else { "$true" };
    // With Tamper Protection on, Windows accepts the command and quietly ignores it.
    sys::ps_elevated(&format!(
        "Set-MpPreference -DisableRealtimeMonitoring {disable};\
         foreach($i in 1..10){{Start-Sleep -Milliseconds 500;\
         $off=-not (Get-MpComputerStatus).RealTimeProtectionEnabled;if($off -eq {disable}){{return}}}};\
         throw 'Windows kept the previous setting. Tamper Protection, your organization or another antivirus is controlling it.'"
    ))
    .map(|_| format!("Real-time protection turned {}", if on { "on" } else { "off" }))
}

fn set_uac(index: usize) -> Result<String, String> {
    let (label, admin, secure) = UAC_LEVELS[index];
    let restart = sys::reg_u32(Hive::Machine, POLICIES, "EnableLUA") == Some(0);
    sys::ps_elevated(&format!(
        "$k={};New-ItemProperty -LiteralPath $k -Name ConsentPromptBehaviorAdmin -PropertyType DWord -Value {admin} -Force;\
         New-ItemProperty -LiteralPath $k -Name PromptOnSecureDesktop -PropertyType DWord -Value {secure} -Force;\
         New-ItemProperty -LiteralPath $k -Name EnableLUA -PropertyType DWord -Value 1 -Force",
        ps_lit(&format!(r"HKLM:\{POLICIES}"))
    ))
    .map(|_| format!("User Account Control set to “{label}”{}", if restart { ". Restart to finish." } else { "" }))
}

fn days_ago(days: u32) -> String {
    match days {
        0 => "Today".into(),
        1 => "Yesterday".into(),
        n => format!("{n} days ago"),
    }
}

// ------------------------------------------------------------------ page

/// Everything that waits for a "yes" in the confirmation dialog.
enum Action {
    FirewallOff(String),
    FullScan,
    RealTimeOff,
    Uac(usize),
}

pub struct Page {
    protection: Loader<Protection>,
    firewall: Loader<Firewall>,
    updates: Loader<Updates>,
    history: Loader<Vec<Hotfix>>,
    threats: Loader<Vec<Threat>>,
    uac: Uac,
    job: Job,
    /// Scans run for minutes or hours, so they do not block the other controls.
    scan: Job,
    banner: Banner,
    confirm: Confirm<Action>,
}

pub fn new() -> Box<dyn Module> {
    Box::new(Page {
        protection: Loader::new(load_protection),
        firewall: Loader::new(load_firewall),
        updates: Loader::new(load_updates),
        history: Loader::new(load_history),
        threats: Loader::new(load_threats),
        uac: read_uac(),
        job: Job::default(),
        scan: Job::default(),
        banner: Banner::default(),
        confirm: Confirm::default(),
    })
}

/// What the user clicked this frame.
enum Click {
    Firewall(String, bool),
    RealTime(bool),
    QuickScan,
    FullScan,
    UpdateDefinitions,
}

impl Page {
    fn refresh(&mut self) {
        self.protection.reload(load_protection);
        self.firewall.reload(load_firewall);
        self.updates.reload(load_updates);
        self.history.reload(load_history);
        self.threats.reload(load_threats);
        self.uac = read_uac();
    }

    fn start_scan(&mut self, full: bool) {
        let (label, kind, done) = if full {
            ("Full scan running…", "FullScan", "Full scan finished")
        } else {
            ("Quick scan running…", "QuickScan", "Quick scan finished")
        };
        self.scan.start(label, move || defender(&format!("Start-MpScan -ScanType {kind}")).map(|_| done.into()));
    }

    fn handle(&mut self, click: Click) {
        match click {
            Click::Firewall(name, true) => {
                self.job.start("Turning the firewall on…", move || set_firewall(&name, true));
            }
            Click::Firewall(name, false) => {
                let body = format!(
                    "Windows Firewall will stop blocking unwanted connections on {} networks. Other devices there may be able to reach this PC.",
                    name.to_lowercase()
                );
                self.confirm.ask(
                    &format!("Turn off the firewall for {} networks?", name.to_lowercase()),
                    &body,
                    "Turn off",
                    true,
                    Action::FirewallOff(name),
                );
            }
            Click::RealTime(true) => {
                self.job.start("Turning real-time protection on…", || set_real_time(true));
            }
            Click::RealTime(false) => self.confirm.ask(
                "Turn off real-time protection?",
                "Microsoft Defender will stop checking files and apps as you open them, which leaves this PC open to malware. Windows may turn it back on by itself later.",
                "Turn off",
                true,
                Action::RealTimeOff,
            ),
            Click::QuickScan => self.start_scan(false),
            Click::FullScan => self.confirm.ask(
                "Start a full scan?",
                "Microsoft Defender will check every file on this PC. It can take several hours and may slow the PC down. You can keep working.",
                "Start scan",
                false,
                Action::FullScan,
            ),
            Click::UpdateDefinitions => {
                self.job.start("Updating virus definitions…", || {
                    defender("Update-MpSignature").map(|_| "Virus definitions are up to date".into())
                });
            }
        }
    }

    fn run_action(&mut self, action: Action) {
        match action {
            Action::FirewallOff(name) => {
                self.job.start("Turning the firewall off…", move || set_firewall(&name, false));
            }
            Action::FullScan => self.start_scan(true),
            Action::RealTimeOff => {
                self.job.start("Turning real-time protection off…", || set_real_time(false));
            }
            Action::Uac(index) => {
                self.job.start("Changing User Account Control…", move || set_uac(index));
            }
        }
    }

    fn uac_section(&mut self, ui: &mut Ui) {
        let busy = self.job.busy();
        // Out of range shows "—" for a custom policy.
        let mut choice = self.uac.choice.unwrap_or(UAC_LEVELS.len());
        let before = choice;
        let labels = UAC_LEVELS.map(|(label, ..)| label);
        section(ui, "User Account Control", |ui| {
            item_row(ui, icons::LOCK_KEY, "Ask before changes", self.uac.desc, |ui| {
                ui.add_enabled_ui(!busy, |ui| dropdown(ui, "uac_level", &mut choice, &labels));
                admin_badge(ui);
            });
        });
        hint(ui, "This level applies to administrators. Standard users are always asked for an administrator's password.");
        if choice == before {
            return;
        }
        // A custom policy cannot be compared, so anything but the strictest level asks first.
        let lowers = if before < UAC_LEVELS.len() { choice > before } else { choice > 0 };
        if lowers {
            let consequence = match choice {
                1 => "Windows will no longer ask when you change Windows settings yourself, only when apps make changes.",
                2 => "Prompts will appear without dimming the screen, which makes them easier for a malicious app to imitate.",
                _ => "Apps run by administrators will be able to change this PC without anyone being asked.",
            };
            self.confirm.ask(
                &format!("Lower protection to “{}”?", UAC_LEVELS[choice].0),
                consequence,
                "Lower protection",
                true,
                Action::Uac(choice),
            );
        } else {
            self.run_action(Action::Uac(choice));
        }
    }

    /// Short sentences for everything that needs attention, most serious first.
    fn issues(&mut self, ui: &Ui) -> Vec<String> {
        let mut issues = Vec::new();
        if let Some(p) = self.protection.get(ui) {
            if p.active_other().is_none() {
                match &p.defender {
                    Some(d) if !d.antivirus => issues.push("Virus protection is off".to_string()),
                    Some(d) if !d.real_time => issues.push("Real-time protection is off".to_string()),
                    Some(d) if d.definitions_age.is_some_and(|a| a > 7) => {
                        issues.push("Virus definitions are out of date".to_string());
                    }
                    Some(_) => {}
                    None => issues.push("Virus protection could not be checked".to_string()),
                }
            } else if p.active_other().is_some_and(|o| o.outdated) {
                issues.push("Antivirus is out of date".to_string());
            }
        }
        if let Some(f) = self.firewall.get(ui) {
            if f.profiles.is_empty() {
                issues.push("Firewall could not be checked".to_string());
            } else if !f.others.iter().any(Product::is_on) {
                let off: Vec<&str> = f.profiles.iter().filter(|p| !p.on).map(|p| p.name.as_str()).collect();
                if !off.is_empty() {
                    issues.push(format!("Firewall is off ({})", off.join(", ")));
                }
            }
        }
        match self.uac.level {
            Level::Bad => issues.push("User Account Control is off".to_string()),
            Level::Warn => issues.push("User Account Control is lowered".to_string()),
            _ => {}
        }
        if let Some(u) = self.updates.get(ui) {
            if u.restart_needed {
                issues.push("Restart to finish updating".to_string());
            } else if u.installed_days.is_some_and(|d| d > 35) {
                issues.push("No recent Windows updates".to_string());
            }
        }
        issues
    }

    fn summary(&mut self, ui: &mut Ui) {
        let checking =
            self.protection.is_loading() || self.firewall.is_loading() || self.updates.is_loading();
        let issues = self.issues(ui);
        let mut refresh = false;
        section(ui, "", |ui| {
            if checking {
                loading(ui, "Checking your PC…");
                return;
            }
            let (icon, title, desc) = match issues.len() {
                0 => (icons::SHIELD_CHECK, "No problems found".to_string(), "Your PC's main protections are on".to_string()),
                1 => (icons::SHIELD_WARNING, "1 thing needs attention".to_string(), issues[0].clone()),
                n => (icons::SHIELD_WARNING, format!("{n} things need attention"), issues.join("  ·  ")),
            };
            refresh = item_row(ui, icon, &title, &desc, |ui| button(ui, "Check again").clicked());
        });
        if refresh {
            self.refresh();
        }
    }
}

fn protection_rows(ui: &mut Ui, p: &Protection, scan: &Job, busy: bool) -> Option<Click> {
    let mut click = None;
    for product in &p.others {
        let (text, level) = product.status();
        let desc = match product.state {
            1 if product.outdated => "Protecting this PC, but needs an update",
            1 => "Protecting this PC",
            _ => "Installed antivirus app",
        };
        status_row(ui, icons::BUG, &product.name, desc, text, level);
    }
    let covered = p.active_other();
    let Some(d) = &p.defender else {
        if p.others.is_empty() {
            empty_state(ui, icons::SHIELD_WARNING, "Antivirus status is not available on this PC");
        }
        return None;
    };
    // Defender steps aside when another antivirus is active, so "off" is then expected.
    let (text, level) = match (d.antivirus, covered.is_some()) {
        (true, _) => ("On", Level::Good),
        (false, true) => ("Not in use", Level::Neutral),
        (false, false) => ("Off", Level::Bad),
    };
    let desc = if covered.is_some() && !d.antivirus {
        "Off because another antivirus is active"
    } else {
        "Built-in protection from viruses and malware"
    };
    status_row(ui, icons::SHIELD_CHECK, "Microsoft Defender Antivirus", desc, text, level);

    if !d.service {
        // Defender ignores commands in this state; offer the app that is in charge instead.
        let desc = match covered {
            Some(o) => format!("Defender's scans are not available while {} is active", o.name),
            None => "Defender is not running. Open Windows Security to turn it on.".to_string(),
        };
        item_row(ui, icons::SCAN, "Scan this PC", &desc, |ui| {
            if button(ui, "Open Windows Security").clicked() {
                sys::open("windowsdefender:");
            }
        });
        return None;
    }

    if d.antivirus && covered.is_none() {
        item_row(ui, icons::EYE, "Real-time protection", "Checks files and apps as you open them", |ui| {
            ui.add_enabled_ui(!busy, |ui| {
                let mut on = d.real_time;
                if toggle(ui, &mut on).changed() {
                    click = Some(Click::RealTime(on));
                }
            });
            admin_badge(ui);
        });
    }
    let last = match (d.last_quick.as_str(), d.last_full.as_str()) {
        ("", "") => "No scans yet".to_string(),
        (quick, "") => format!("Last quick scan {quick}"),
        ("", full) => format!("Last full scan {full}"),
        (quick, full) => format!("Last quick scan {quick} · full {full}"),
    };
    if scan.busy() {
        item_row(ui, icons::SCAN, scan.label(), "You can keep using this PC", |ui| ui.spinner());
    } else {
        item_row(ui, icons::SCAN, "Scan this PC", &last, |ui| {
            if button(ui, "Full scan").clicked() {
                click = Some(Click::FullScan);
            }
            if primary_button(ui, "Quick scan").clicked() {
                click = Some(Click::QuickScan);
            }
        });
    }
    let age = d.definitions_age.map_or("Update date unknown".to_string(), |a| format!("Updated: {}", days_ago(a)));
    item_row(ui, icons::DOWNLOAD_SIMPLE, "Virus definitions", &age, |ui| {
        ui.add_enabled_ui(!busy, |ui| {
            if button(ui, "Update now").clicked() {
                click = Some(Click::UpdateDefinitions);
            }
        });
        if d.definitions_age.is_some_and(|a| a > 7) {
            badge(ui, "Out of date", pal(ui).orange);
        }
    });
    click
}

fn firewall_rows(ui: &mut Ui, f: &Firewall, busy: bool) -> Option<Click> {
    let mut click = None;
    if f.profiles.is_empty() {
        empty_state(ui, icons::WALL, "Firewall status is not available");
    }
    for p in &f.profiles {
        let (icon, title, desc) = match p.name.as_str() {
            "Domain" => (icons::BUILDINGS, "Domain networks", "Workplace networks"),
            "Private" => (icons::HOUSE, "Private networks", "Home and other trusted networks"),
            "Public" => (icons::COFFEE, "Public networks", "Cafés, airports and other shared Wi-Fi"),
            other => (icons::WALL, other, ""),
        };
        let mut desc = if p.in_use { format!("{desc} · connected now") } else { desc.to_string() };
        if p.managed {
            desc.push_str(" · set by your organization");
            let (text, level) = if p.on { ("On", Level::Good) } else { ("Off", Level::Bad) };
            status_row(ui, icon, title, &desc, text, level);
            continue;
        }
        item_row(ui, icon, title, &desc, |ui| {
            ui.add_enabled_ui(!busy, |ui| {
                let mut on = p.on;
                if toggle(ui, &mut on).changed() {
                    click = Some(Click::Firewall(p.name.clone(), on));
                }
            });
            admin_badge(ui);
        });
    }
    for product in &f.others {
        let (text, level) = product.status();
        status_row(ui, icons::WALL, &product.name, "Installed firewall app", text, level);
    }
    click
}

fn threat_rows(ui: &mut Ui, list: &[Threat]) {
    if list.is_empty() {
        empty_state(ui, icons::SHIELD_CHECK, "Microsoft Defender has not found any threats recently");
    }
    let p = pal(ui);
    for t in list {
        item_row(ui, icons::VIRUS, &shorten(&t.name, 52), &t.found, |ui| {
            if t.handled {
                badge(ui, "Handled", p.green);
            } else {
                badge(ui, "Needs attention", p.red);
            }
        });
    }
}

fn history_rows(ui: &mut Ui, list: &[Hotfix]) {
    if list.is_empty() {
        empty_state(ui, icons::ARROWS_CLOCKWISE, "No installed updates were reported");
    }
    let p = pal(ui);
    for h in list {
        let date = if h.date.is_empty() { "Date unknown" } else { &h.date };
        item_row(ui, icons::CHECK_CIRCLE, &h.id, &h.kind, |ui| {
            // Support articles are numbered like the update itself.
            if let Some(number) = h.id.strip_prefix("KB").filter(|n| n.chars().all(|c| c.is_ascii_digit()))
                && button(ui, "Details").clicked()
            {
                sys::open(&format!("https://support.microsoft.com/help/{number}"));
            }
            ui.label(eframe::egui::RichText::new(date).color(p.text2));
        });
    }
}

fn update_rows(ui: &mut Ui, u: &Updates) {
    let installed = u.installed.as_deref().unwrap_or("—");
    match u.installed_days {
        Some(days) => {
            let level = match days {
                0..=35 => Level::Good,
                36..=90 => Level::Warn,
                _ => Level::Bad,
            };
            status_row(ui, icons::ARROWS_CLOCKWISE, "Last update installed", installed, &days_ago(days), level);
        }
        None => status_row(ui, icons::ARROWS_CLOCKWISE, "Last update installed", installed, "Unknown", Level::Neutral),
    }
    if u.restart_needed {
        status_row(ui, icons::POWER, "Restart needed", "Restart to finish installing updates", "Pending", Level::Warn);
    }
    row(ui, "Last checked for updates", u.checked.as_deref().unwrap_or("—"));
}

impl Module for Page {
    fn ui(&mut self, ui: &mut Ui) {
        if let Some(result) = self.banner.track(ui, &mut self.job)
            && result.is_ok()
        {
            self.refresh();
        }
        if let Some(result) = self.scan.poll(ui.ctx()) {
            match result {
                Ok(m) => self.banner.ok(m),
                Err(e) => self.banner.err(format!("The scan did not finish: {e}")),
            }
            self.protection.reload(load_protection);
            self.threats.reload(load_threats);
        }
        if let Some(action) = self.confirm.show(ui) {
            self.run_action(action);
        }

        self.summary(ui);

        let busy = self.job.busy();
        let mut click = None;
        section(ui, "Virus protection", |ui| match self.protection.get(ui) {
            Some(p) => click = protection_rows(ui, p, &self.scan, busy),
            None => loading(ui, "Checking antivirus…"),
        });

        section(ui, "Firewall", |ui| match self.firewall.get(ui) {
            Some(f) => click = firewall_rows(ui, f, busy).or(click.take()),
            None => loading(ui, "Checking firewall…"),
        });
        if let Some(click) = click {
            self.handle(click);
        }

        section(ui, "Windows Update", |ui| {
            match self.updates.get(ui) {
                Some(u) => update_rows(ui, u),
                None => loading(ui, "Checking updates…"),
            }
            row_with(ui, "Check for updates", "Opens Windows Update and starts looking", |ui| {
                if primary_button(ui, "Check now").clicked() {
                    sys::open("ms-settings:windowsupdate-action");
                }
            });
        });

        self.uac_section(ui);

        // Without Defender running there is nothing to report, and saying "none found" would mislead.
        let defender_on = self.protection.get(ui).is_some_and(|p| p.defender.as_ref().is_some_and(|d| d.service));
        if let Some(list) = self.threats.get(ui).filter(|l| defender_on || !l.is_empty()) {
            section(ui, "Recent threats", |ui| threat_rows(ui, list));
        }

        section(ui, "Installed updates", |ui| match self.history.get(ui) {
            Some(list) => history_rows(ui, list),
            None => loading(ui, "Reading update history…"),
        });

        section(ui, "Related settings", |ui| {
            if nav_row(ui, icons::SHIELD_CHECK, "Windows Security", "Virus scans, account and device protection") {
                sys::open("windowsdefender:");
            }
            if nav_row(ui, icons::WALL, "Windows Defender Firewall", "Allow apps or change firewall settings") {
                sys::open("firewall.cpl");
            }
            if nav_row(ui, icons::ARROWS_CLOCKWISE, "Windows Update", "Install, pause or schedule updates") {
                sys::open("ms-settings:windowsupdate");
            }
            if nav_row(ui, icons::CHART_LINE, "Reliability Monitor", "History of crashes and problems") {
                // Through `start` so Windows can show its permission prompt if needed.
                sys::spawn("cmd.exe", &["/C", "start", "", "perfmon.exe", "/rel"]);
            }
            if nav_row(ui, icons::WRENCH, "Troubleshoot", "Find and fix common problems") {
                sys::open("ms-settings:troubleshoot");
            }
        });
    }
}
