//! Recovery: restore points, system protection, repair tools and advanced startup.
//! A restore is never started from here; "Restore…" only opens the Windows wizard.

use std::sync::{Arc, Mutex};

use eframe::egui::Ui;

use crate::modules::Module;
use crate::sys::{self, Hive, Job, Loader};
use crate::ui_kit::*;

const SYSTEM_RESTORE: &str = r"SOFTWARE\Microsoft\Windows NT\CurrentVersion\SystemRestore";
const POLICY: &str = r"SOFTWARE\Policies\Microsoft\Windows NT\SystemRestore";
const UEFI_STATE: &str = r"SYSTEM\CurrentControlSet\Control\SecureBoot\State";

const MAX_DESCRIPTION: usize = 100;
const DISK_PERCENTS: [u32; 9] = [1, 2, 3, 5, 8, 10, 15, 20, 30];
const DISK_LABELS: [&str; 9] = ["1%", "2%", "3%", "5%", "8%", "10%", "15%", "20%", "30%"];

/// Everything only administrators can read, one `kind<TAB>field<TAB>…` line per object.
/// It is appended to every elevated change so one prompt both applies it and refreshes the page.
const DETAILS: &str = "$t=[string][char]9;Add-Type -AssemblyName System.Management;\
    try{Get-ComputerRestorePoint|Sort-Object SequenceNumber -Descending|ForEach-Object{\
      $d=[Management.ManagementDateTimeConverter]::ToDateTime($_.CreationTime);\
      'rp',$d.ToString('d MMM yyyy, HH:mm',[Globalization.CultureInfo]::InvariantCulture),$_.Description,$_.RestorePointType -join $t}}catch{};\
    $k=Get-ItemProperty 'HKLM:\\SOFTWARE\\Microsoft\\Windows NT\\CurrentVersion\\SPP\\Clients' -ErrorAction SilentlyContinue;\
    if($k){'prot',[bool]($k.'{09F7EDC5-294E-4180-AF6A-FB0E6A0E9513}' -match 'C%3A|\\(C:\\)') -join $t};\
    $m=[regex]::Matches((vssadmin.exe list shadowstorage /for=C:|Out-String),':\\s*([^:\\r\\n]+?\\(\\d+%\\))');\
    if($m.Count -ge 3){'use',$m[0].Groups[1].Value,$m[2].Groups[1].Value -join $t}";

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

struct RestorePoint {
    description: String,
    created: String,
    kind: &'static str,
}

#[derive(Default)]
struct Details {
    points: Vec<RestorePoint>,
    protected: Option<bool>,
    /// `(used, maximum)`, e.g. `("4.1 GB (1%)", "30.8 GB (10%)")`.
    usage: Option<(String, String)>,
}

fn parse(out: &str) -> Details {
    let mut details = Details::default();
    for line in out.lines() {
        let f: Vec<&str> = line.split('\t').map(str::trim).collect();
        let at = |i: usize| f.get(i).copied().unwrap_or_default();
        match at(0) {
            "prot" => details.protected = Some(at(1) == "True"),
            "use" => details.usage = Some((at(1).to_string(), at(2).to_string())),
            "rp" => details.points.push(RestorePoint {
                created: at(1).to_string(),
                description: if at(2).is_empty() { "Restore point" } else { at(2) }.to_string(),
                kind: match at(3) {
                    "0" => "App installed",
                    "1" => "App removed",
                    "7" => "Automatic",
                    "10" => "Driver installed",
                    "12" => "Settings changed",
                    "16" => "Created manually",
                    "18" => "Windows update",
                    _ => "System",
                },
            }),
            _ => {}
        }
    }
    details
}

/// What a standard user can read.
struct Basics {
    /// `None` when the registry does not say.
    protection: Option<bool>,
    recovery_env: Option<bool>,
    /// Only loaded up front when the app already runs as administrator.
    details: Option<Details>,
}

fn load_basics() -> Basics {
    let windir = std::env::var("WINDIR").unwrap_or_else(|_| r"C:\Windows".into());
    // `reagentc /info` needs elevation; the file behind it does not.
    let agent = std::fs::read_to_string(format!(r"{windir}\System32\Recovery\ReAgent.xml")).unwrap_or_default();
    let recovery_env = agent
        .split_once("<InstallState state=\"")
        .map(|(_, rest)| rest.starts_with('1'));
    Basics {
        // 0 = off for every drive.
        protection: sys::reg_u32(Hive::Machine, SYSTEM_RESTORE, "RPSessionInterval").map(|v| v != 0),
        recovery_env,
        details: sys::is_admin().then(|| sys::ps_result(DETAILS).ok().map(|o| parse(&o))).flatten(),
    }
}

/// Turn PowerShell's wording into something the user can act on.
fn friendly(error: String) -> String {
    if error.contains("1440") || error.contains("already been created") {
        "Windows allows only one restore point every 24 hours, and one already exists. Try again tomorrow.".into()
    } else if error.contains("disabled") && error.contains("service") {
        "System protection is off, so no restore point could be created. Turn it on first.".into()
    } else {
        error
    }
}

enum Action {
    ProtectionOff,
    DiskLimit(u32),
    RecoveryEnvOff,
    AdvancedStartup,
    Firmware,
}

pub struct Page {
    basics: Loader<Basics>,
    details: Option<Details>,
    /// Output of the last elevated job, picked up when it finishes.
    fresh: Arc<Mutex<Option<String>>>,
    description: String,
    disk_choice: usize,
    blocked_by_policy: bool,
    uefi: bool,
    confirm: Confirm<Action>,
    banner: Banner,
    job: Job,
}

pub fn new() -> Box<dyn Module> {
    let percent = sys::reg_u32(Hive::Machine, &format!(r"{SYSTEM_RESTORE}\cfg"), "DiskPercent").unwrap_or(10);
    Box::new(Page {
        basics: Loader::new(load_basics),
        details: None,
        fresh: Arc::default(),
        description: String::new(),
        disk_choice: nearest_percent(percent),
        blocked_by_policy: sys::reg_u32(Hive::Machine, POLICY, "DisableSR") == Some(1),
        uefi: sys::reg_u32(Hive::Machine, UEFI_STATE, "UEFISecureBootEnabled").is_some(),
        confirm: Confirm::default(),
        banner: Banner::default(),
        job: Job::default(),
    })
}

fn nearest_percent(percent: u32) -> usize {
    (0..DISK_PERCENTS.len()).min_by_key(|i| DISK_PERCENTS[*i].abs_diff(percent)).unwrap_or(0)
}

impl Module for Page {
    fn ui(&mut self, ui: &mut Ui) {
        if self.banner.track(ui, &mut self.job).is_some() {
            if let Some(out) = self.fresh.lock().ok().and_then(|mut slot| slot.take()) {
                let details = parse(&out);
                if let Some(percent) = details.usage.as_ref().and_then(|(_, max)| percent_of(max)) {
                    self.disk_choice = nearest_percent(percent);
                }
                self.details = Some(details);
            }
            self.basics.reload(load_basics);
        }
        if let Some(action) = self.confirm.show(ui) {
            self.run(action);
        }
        if let Some(details) = self.basics.get_mut(ui).and_then(|b| b.details.take()) {
            self.details = Some(details);
        }

        let busy = self.job.busy();
        self.protection(ui, busy);
        self.create_point(ui, busy);
        self.restore_points(ui, busy);
        self.repair_tools(ui);
        self.startup(ui, busy);

        // Most of these need elevation, so they must go through the shell (`open`, not `spawn`).
        section(ui, "Windows recovery tools", |ui| {
            if nav_row(ui, icons::USB, "Create a recovery drive", "A USB drive that can repair or reinstall Windows") {
                sys::open("RecoveryDrive.exe");
            }
            if nav_row(ui, icons::SLIDERS_HORIZONTAL, "Configure System Restore", "Protection settings for other drives") {
                sys::open("SystemPropertiesProtection.exe");
            }
            if nav_row(ui, icons::ARROW_COUNTER_CLOCKWISE, "Reset this PC", "Opens Recovery in Windows Settings") {
                sys::open("ms-settings:recovery");
            }
        });
        section(ui, "Related settings", |ui| {
            if nav_row(ui, icons::WRENCH, "Troubleshoot", "Find and fix common problems first") {
                sys::open("ms-settings:troubleshoot");
            }
            if nav_row(ui, icons::CLOCK_CLOCKWISE, "File History", "Get back earlier versions of your own files") {
                sys::control("Microsoft.FileHistory");
            }
        });
    }
}

/// The `10` in `30.8 GB (10%)`.
fn percent_of(usage: &str) -> Option<u32> {
    usage.rsplit_once('(')?.1.trim_end_matches(['%', ')']).parse().ok()
}

impl Page {
    /// Run `script` elevated and collect fresh details with the same prompt.
    fn elevated(&mut self, label: &str, script: &str, done: &'static str) {
        let script = format!("& {{ {script} }} | Out-Null;{DETAILS}");
        let slot = self.fresh.clone();
        self.job.start(label, move || {
            let out = sys::ps_elevated(&script).map_err(friendly)?;
            if let Ok(mut slot) = slot.lock() {
                *slot = Some(out);
            }
            Ok(done.to_string())
        });
    }

    fn run(&mut self, action: Action) {
        match action {
            Action::ProtectionOff => self.elevated(
                "Turning off system protection…",
                "Disable-ComputerRestore -Drive 'C:\\'",
                "System protection is off",
            ),
            Action::DiskLimit(percent) => self.elevated(
                "Changing the disk space limit…",
                &format!(
                    "$o=vssadmin.exe resize shadowstorage /for=C: /on=C: /maxsize={percent}%;\
                     if($LASTEXITCODE -ne 0){{throw \"$($o|Where-Object{{$_}}|Select-Object -Skip 2)\"}}"
                ),
                "Disk space limit changed",
            ),
            Action::RecoveryEnvOff => self.recovery_env(false),
            Action::AdvancedStartup => {
                self.job.start("Restarting…", || {
                    sys::run_result("shutdown.exe", &["/r", "/o", "/t", "0"]).map(|_| "Restarting now".into())
                });
            }
            Action::Firmware => {
                self.job.start("Restarting…", || {
                    // The first call can fail while Windows creates the firmware variable.
                    sys::ps_elevated(
                        "$o=shutdown.exe /r /fw /t 0;\
                         if($LASTEXITCODE -ne 0){Start-Sleep 1;$o=shutdown.exe /r /fw /t 0};\
                         if($LASTEXITCODE -ne 0){throw 'This PC does not support restarting into its firmware settings'}",
                    )
                    .map(|_| "Restarting now".into())
                });
            }
        }
    }

    fn recovery_env(&mut self, on: bool) {
        let (label, switch, done) = if on {
            ("Turning on the recovery environment…", "/enable", "Windows Recovery Environment is on")
        } else {
            ("Turning off the recovery environment…", "/disable", "Windows Recovery Environment is off")
        };
        self.elevated(
            label,
            &format!(
                "$o=reagentc.exe {switch};\
                 if($LASTEXITCODE -ne 0){{throw \"$($o|Where-Object{{\"$_\".Trim()}}|Select-Object -First 1)\"}}"
            ),
            done,
        );
    }

    fn protection_state(&mut self, ui: &Ui) -> Option<bool> {
        let global = self.basics.get(ui).and_then(|b| b.protection);
        self.details.as_ref().and_then(|d| d.protected).or(global)
    }

    fn protection(&mut self, ui: &mut Ui, busy: bool) {
        let state = self.protection_state(ui);
        let recovery_env = self.basics.get(ui).and_then(|b| b.recovery_env);
        let usage = self.details.as_ref().and_then(|d| d.usage.clone());
        let blocked = self.blocked_by_policy;

        section(ui, "System protection", |ui| {
            let mut on = state.unwrap_or(false);
            let desc = if blocked {
                "Turned off by your organization"
            } else {
                "Saves restore points so you can undo system changes"
            };
            let changed = item_row(ui, icons::SHIELD_CHECK, "Protect Windows drive (C:)", desc, |ui| {
                let changed = ui.add_enabled_ui(!busy && !blocked, |ui| toggle(ui, &mut on)).inner.changed();
                admin_badge(ui);
                changed
            });
            if changed && on {
                self.elevated(
                    "Turning on system protection…",
                    "Enable-ComputerRestore -Drive 'C:\\'",
                    "System protection is on",
                );
            } else if changed {
                self.confirm.ask(
                    "Turn off system protection?",
                    "All existing restore points on drive C: will be deleted, and you will not be able to undo system changes.",
                    "Turn off",
                    true,
                    Action::ProtectionOff,
                );
            }

            let desc = match &usage {
                Some((used, max)) => format!("Using {used} of {max}"),
                None => "The oldest restore points are deleted when the limit is reached".to_string(),
            };
            let apply = item_row(ui, icons::HARD_DRIVES, "Maximum disk space", &desc, |ui| {
                ui.add_enabled_ui(!busy && !blocked && state == Some(true), |ui| {
                    let apply = button(ui, "Apply").clicked();
                    dropdown(ui, "restore_disk_limit", &mut self.disk_choice, &DISK_LABELS);
                    admin_badge(ui);
                    apply
                })
                .inner
            });
            if apply && let Some(percent) = DISK_PERCENTS.get(self.disk_choice).copied() {
                self.confirm.ask(
                    &format!("Limit restore points to {percent}% of drive C:?"),
                    "If restore points already use more than this, Windows deletes the oldest ones to fit.",
                    "Change limit",
                    true,
                    Action::DiskLimit(percent),
                );
            }

            let mut on = recovery_env.unwrap_or(false);
            let changed = item_row(
                ui,
                icons::LIFEBUOY,
                "Windows Recovery Environment",
                "Repair tools that work even when Windows won't start",
                |ui| {
                    if recovery_env.is_none() {
                        badge(ui, "Unknown", pal(ui).text2);
                        return false;
                    }
                    let changed = ui.add_enabled_ui(!busy, |ui| toggle(ui, &mut on)).inner.changed();
                    admin_badge(ui);
                    changed
                },
            );
            if changed && on {
                self.recovery_env(true);
            } else if changed {
                self.confirm.ask(
                    "Turn off the recovery environment?",
                    "Startup Repair, Reset this PC and other tools will not be available if Windows fails to start.",
                    "Turn off",
                    true,
                    Action::RecoveryEnvOff,
                );
            }
        });
    }

    fn create_point(&mut self, ui: &mut Ui, busy: bool) {
        let ready = !busy && !self.blocked_by_policy && self.protection_state(ui) != Some(false);
        let mut create = false;
        section(ui, "Create a restore point", |ui| {
            row_with(ui, "Description", "", |ui| {
                let text = self.description.trim();
                let valid = !text.is_empty() && text.chars().count() <= MAX_DESCRIPTION;
                create = ui
                    .add_enabled_ui(ready && valid, |ui| primary_button(ui, "Create"))
                    .inner
                    .clicked();
                text_field(ui, &mut self.description, "For example: Before installing drivers", 260.0);
                admin_badge(ui);
            });
        });
        hint(ui, "Windows allows one restore point every 24 hours. Your own files are not included.");
        if create {
            let script = format!(
                "$ProgressPreference='SilentlyContinue';\
                 Checkpoint-Computer -Description {} -RestorePointType MODIFY_SETTINGS -WarningVariable w -WarningAction SilentlyContinue;\
                 if($w){{throw \"$($w[0])\"}}",
                quoted(self.description.trim())
            );
            self.elevated("Creating a restore point… This can take a minute.", &script, "Restore point created");
        }
    }

    fn restore_points(&mut self, ui: &mut Ui, busy: bool) {
        let mut load = false;
        let title = match &self.details {
            Some(d) if !d.points.is_empty() => format!("Restore points ({})", d.points.len()),
            _ => "Restore points".to_string(),
        };
        section(ui, &title, |ui| {
            let Some(details) = &self.details else {
                load = item_row(
                    ui,
                    icons::CLOCK_COUNTER_CLOCKWISE,
                    "Saved restore points",
                    "Windows shows this list to administrators only",
                    |ui| {
                        let clicked = ui.add_enabled_ui(!busy, |ui| button(ui, "Show restore points")).inner.clicked();
                        admin_badge(ui);
                        clicked
                    },
                );
                return;
            };
            if details.points.is_empty() {
                empty_state(ui, icons::CLOCK_COUNTER_CLOCKWISE, "No restore points yet");
            }
            for r in &details.points {
                let subtitle = format!("{} · {}", r.created, r.kind);
                let restore = item_row(ui, icons::CLOCK_COUNTER_CLOCKWISE, &r.description, &subtitle, |ui| {
                    button(ui, "Restore…").on_hover_text("Opens System Restore, where you choose and confirm").clicked()
                });
                if restore {
                    sys::open("rstrui.exe");
                }
            }
        });
        if load {
            self.elevated("Reading restore points…", "", "Restore points loaded");
        }
        section(ui, "", |ui| {
            if nav_row(ui, icons::ARROW_COUNTER_CLOCKWISE, "Open System Restore", "Undo system changes without affecting your files") {
                sys::open("rstrui.exe");
            }
        });
    }

    fn repair_tools(&mut self, ui: &mut Ui) {
        const TOOLS: [(&str, &str, &str, &str); 3] = [
            (
                icons::FIRST_AID_KIT,
                "System File Checker",
                "Finds and replaces damaged Windows files (about 10 minutes)",
                "/k sfc /scannow",
            ),
            (
                icons::PACKAGE,
                "Repair the Windows image",
                "Use this if System File Checker can't fix everything. Needs internet",
                "/k DISM /Online /Cleanup-Image /RestoreHealth",
            ),
            (
                icons::HARD_DRIVE,
                "Check drive C: for errors",
                "Scans the disk while you keep working",
                "/k chkdsk C: /scan",
            ),
        ];
        section(ui, "Repair Windows", |ui| {
            for (icon, title, desc, command) in TOOLS {
                let clicked = item_row(ui, icon, title, desc, |ui| {
                    let clicked = button(ui, "Run").clicked();
                    admin_badge(ui);
                    clicked
                });
                if clicked {
                    sys::spawn_elevated("cmd.exe", command);
                    self.banner.ok(format!("{title} opens in its own window. Leave that window open until it finishes."));
                }
            }
        });
    }

    fn startup(&mut self, ui: &mut Ui, busy: bool) {
        section(ui, "Advanced startup", |ui| {
            let clicked = item_row(
                ui,
                icons::POWER,
                "Restart to repair options",
                "Safe Mode, Startup Repair, or start from a USB drive",
                |ui| ui.add_enabled_ui(!busy, |ui| danger_button(ui, "Restart now")).inner.clicked(),
            );
            if clicked {
                self.confirm.ask(
                    "Restart to repair options?",
                    "This PC will restart immediately and any unsaved work will be lost. If the drive is encrypted, have your BitLocker recovery key ready.",
                    "Restart now",
                    true,
                    Action::AdvancedStartup,
                );
            }
            if self.uefi {
                let clicked = item_row(
                    ui,
                    icons::CPU,
                    "Restart to UEFI firmware settings",
                    "Change hardware settings such as boot order",
                    |ui| {
                        let clicked = ui.add_enabled_ui(!busy, |ui| danger_button(ui, "Restart now")).inner.clicked();
                        admin_badge(ui);
                        clicked
                    },
                );
                if clicked {
                    self.confirm.ask(
                        "Restart to firmware settings?",
                        "This PC will restart immediately and any unsaved work will be lost. Changing firmware settings can stop Windows from starting.",
                        "Restart now",
                        true,
                        Action::Firmware,
                    );
                }
            }
        });
    }
}
