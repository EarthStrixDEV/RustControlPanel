//! File History: status, back up now and clean-up, plus a simple "Quick backup"
//! that copies personal folders to another drive with robocopy (copy only, never deletes).

use std::io::Read;
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use eframe::egui::Ui;

use crate::modules::Module;
use crate::sys::{self, Hive, Job, Loader};
use crate::ui_kit::*;

const POLICY: &str = r"SOFTWARE\Policies\Microsoft\Windows\FileHistory";
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

const AGE_DAYS: [u32; 7] = [30, 90, 180, 270, 365, 730, 0];
const AGE_LABELS: [&str; 7] =
    ["1 month", "3 months", "6 months", "9 months", "1 year", "2 years", "All but the latest"];

/// One `kind<TAB>field<TAB>…` line per object. A `cfg` line only appears once File History
/// has been set up: Windows then keeps its settings in Config1.xml / Config2.xml.
const SCRIPT: &str = "$t=[string][char]9;\
    'svc',(Get-Service fhsvc).Status -join $t;\
    $dir=Join-Path $env:LOCALAPPDATA 'Microsoft\\Windows\\FileHistory\\Configuration';\
    $f=Get-ChildItem $dir -Filter 'Config*.xml'|Sort-Object LastWriteTime -Descending|Select-Object -First 1;\
    if($f){\
      $x=New-Object Xml.XmlDocument;$x.Load($f.FullName);\
      $v=@('cfg');\
      foreach($n in 'TargetName','TargetUrl','DPFrequency','RetentionPolicyType','MinimumRetentionAge'){\
        $e=$x.GetElementsByTagName($n)|Select-Object -First 1;$v+=[string]$e.InnerText};\
      $last='';\
      $ft=(Get-ItemProperty 'HKCU:\\Software\\Microsoft\\Windows\\CurrentVersion\\FileHistory').ProtectedUpToTime;\
      if($ft -gt 0){$last=[DateTime]::FromFileTime($ft).ToString('d MMM yyyy, HH:mm',[Globalization.CultureInfo]::InvariantCulture)};\
      ($v+$last) -join $t};\
    $down=(Get-ItemProperty 'HKCU:\\Software\\Microsoft\\Windows\\CurrentVersion\\Explorer\\User Shell Folders').'{374DE290-123F-4565-9164-39C4925E467B}';\
    if(!$down){$down=Join-Path $env:USERPROFILE 'Downloads'};\
    'src','Documents',[Environment]::GetFolderPath('MyDocuments') -join $t;\
    'src','Desktop',[Environment]::GetFolderPath('Desktop') -join $t;\
    'src','Pictures',[Environment]::GetFolderPath('MyPictures') -join $t;\
    'src','Downloads',[Environment]::ExpandEnvironmentVariables($down) -join $t;\
    $disk=@{};\
    Get-CimInstance -Namespace root/Microsoft/Windows/Storage MSFT_Partition|ForEach-Object{$disk[[string]$_.DriveLetter+':']=$_.DiskNumber};\
    $sys=$disk[$env:SystemDrive];\
    Get-CimInstance Win32_LogicalDisk|Where-Object{$_.Size -gt 0 -and $_.DeviceID -ne $env:SystemDrive -and $_.DriveType -in 2,3,4}|ForEach-Object{\
      $n=$disk[$_.DeviceID];$same=($null -ne $n) -and ($n -eq $sys);\
      'drv',$_.DeviceID,$_.VolumeName,$_.DriveType,$_.FreeSpace,$_.Size,$same -join $t}";

// ---------------------------------------------------------------- data

struct Config {
    target: String,
    last_backup: String,
    /// How often copies are saved.
    frequency: String,
    /// How long versions are kept.
    retention: String,
}

#[derive(Clone, Copy, PartialEq)]
enum DriveKind {
    SameDisk,
    Removable,
    Internal,
    Network,
}

struct Drive {
    letter: String,
    label: String,
    kind: DriveKind,
    free: u64,
    total: u64,
}

impl Drive {
    fn title(&self) -> String {
        match (self.label.is_empty(), self.kind) {
            (false, _) => format!("{} ({})", self.label, self.letter),
            (true, DriveKind::Network) => format!("Network drive ({})", self.letter),
            (true, DriveKind::Removable) => format!("Removable drive ({})", self.letter),
            (true, _) => format!("Local disk ({})", self.letter),
        }
    }
}

#[derive(Clone)]
struct Source {
    name: &'static str,
    path: String,
}

/// Summary of the most recent Quick backup, kept between runs of the app.
struct LastRun {
    when: String,
    copied: u64,
    unchanged: u64,
    failed: u64,
    bytes: u64,
    folder: String,
}

#[derive(Default)]
struct Info {
    /// `None` when Windows did not report the service at all.
    service_running: Option<bool>,
    config: Option<Config>,
    sources: Vec<Source>,
    drives: Vec<Drive>,
    last_run: Option<LastRun>,
}

fn load() -> Info {
    let mut info = parse(&sys::ps(SCRIPT));
    info.last_run = load_last_run();
    info
}

fn plural(n: u64, unit: &str) -> String {
    if n == 1 { format!("1 {unit}") } else { format!("{n} {unit}s") }
}

fn frequency_text(seconds: &str) -> String {
    match seconds.parse::<u64>() {
        Ok(s) if s >= 86_400 => format!("Every {}", plural(s / 86_400, "day")),
        Ok(3600) => "Every hour".into(),
        Ok(s) if s >= 3600 => format!("Every {}", plural(s / 3600, "hour")),
        Ok(s) if s >= 60 => format!("Every {}", plural(s / 60, "minute")),
        _ => "—".into(),
    }
}

fn retention_text(kind: &str, days: &str) -> String {
    let kind = kind.to_ascii_uppercase();
    match days.parse::<u64>() {
        Ok(d) if kind.contains("AGE") && d >= 365 => plural(d / 365, "year"),
        Ok(d) if kind.contains("AGE") && d >= 30 => plural(d / 30, "month"),
        Ok(d) if kind.contains("AGE") => plural(d, "day"),
        _ if kind.contains("DISABLED") => "Forever".into(),
        _ if kind.is_empty() => "—".into(),
        _ => "Until space is needed".into(),
    }
}

fn parse(out: &str) -> Info {
    let mut info = Info::default();
    for line in out.lines() {
        let f: Vec<&str> = line.split('\t').map(str::trim).collect();
        let at = |i: usize| f.get(i).copied().unwrap_or_default();
        match at(0) {
            "svc" if !at(1).is_empty() => info.service_running = Some(at(1) == "Running"),
            "cfg" => {
                let target = match (at(1), at(2)) {
                    ("", "") => "—".to_string(),
                    (name, "") => name.to_string(),
                    ("", url) => url.to_string(),
                    (name, url) => format!("{name} ({url})"),
                };
                info.config = Some(Config {
                    target,
                    frequency: frequency_text(at(3)),
                    retention: retention_text(at(4), at(5)),
                    last_backup: if at(6).is_empty() { "—" } else { at(6) }.to_string(),
                });
            }
            "src" => {
                let name = match at(1) {
                    "Documents" => "Documents",
                    "Desktop" => "Desktop",
                    "Pictures" => "Pictures",
                    _ => "Downloads",
                };
                // A trailing backslash would escape the closing quote on robocopy's command line.
                let path = at(2).trim_end_matches('\\').to_string();
                if Path::new(&path).is_dir() {
                    info.sources.push(Source { name, path });
                }
            }
            "drv" => info.drives.push(Drive {
                letter: at(1).to_string(),
                label: at(2).to_string(),
                kind: match (at(6), at(3)) {
                    ("True", _) => DriveKind::SameDisk,
                    (_, "2") => DriveKind::Removable,
                    (_, "4") => DriveKind::Network,
                    _ => DriveKind::Internal,
                },
                free: at(4).parse().unwrap_or(0),
                total: at(5).parse().unwrap_or(0),
            }),
            _ => {}
        }
    }
    // Drives that share a disk with Windows are the weakest choice, so they go last.
    info.drives.sort_by_key(|d| (d.kind == DriveKind::SameDisk, d.letter.clone()));
    info
}

fn format_size(bytes: u64) -> String {
    let gb = bytes as f64 / (1u64 << 30) as f64;
    if gb >= 1024.0 {
        format!("{:.1} TB", gb / 1024.0)
    } else if gb >= 10.0 {
        format!("{gb:.0} GB")
    } else if gb >= 1.0 {
        format!("{gb:.1} GB")
    } else {
        format!("{:.0} MB", (gb * 1024.0).ceil())
    }
}

fn group_digits(n: u64) -> String {
    let digits = n.to_string();
    let mut out = String::new();
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(c);
    }
    out
}

fn last_run_file() -> Option<PathBuf> {
    Some(PathBuf::from(std::env::var_os("APPDATA")?).join("RustControlPanel").join("quick_backup.txt"))
}

fn load_last_run() -> Option<LastRun> {
    let text = std::fs::read_to_string(last_run_file()?).ok()?;
    let f: Vec<&str> = text.trim().split('\t').collect();
    let [when, copied, unchanged, failed, bytes, folder] = f[..] else { return None };
    Some(LastRun {
        when: when.to_string(),
        copied: copied.parse().ok()?,
        unchanged: unchanged.parse().ok()?,
        failed: failed.parse().ok()?,
        bytes: bytes.parse().ok()?,
        folder: folder.to_string(),
    })
}

fn save_last_run(run: &LastRun) {
    let Some(file) = last_run_file() else { return };
    if let Some(dir) = file.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    let LastRun { when, copied, unchanged, failed, bytes, folder } = run;
    let _ = std::fs::write(file, format!("{when}\t{copied}\t{unchanged}\t{failed}\t{bytes}\t{folder}"));
}

// ---------------------------------------------------------------- quick backup

#[derive(Default)]
struct Copied {
    files: u64,
    unchanged: u64,
    failed: u64,
    bytes: u64,
}

/// robocopy's summary table, whose rows are `Dirs`, `Files`, `Bytes` in that order with the
/// columns total, copied, skipped, mismatch, failed, extras. Labels are translated; order is not.
fn parse_summary(out: &str) -> Option<Copied> {
    let rows: Vec<Vec<u64>> = out
        .lines()
        .filter_map(|line| {
            let cells = line.rsplit_once(" :")?.1.split_whitespace();
            cells.map(|c| c.parse().ok()).collect::<Option<Vec<u64>>>().filter(|r| r.len() == 6)
        })
        .collect();
    let [.., _dirs, files, bytes] = &rows[..] else { return None };
    Some(Copied { files: files[1], unchanged: files[2], failed: files[4], bytes: bytes[1] })
}

/// Copy one folder. `dry_run` only counts what would be copied. Existing copies are updated and
/// nothing is ever deleted (no /MIR, no /PURGE).
fn robocopy(from: &str, to: &str, dry_run: bool, cancel: &AtomicBool) -> Result<Copied, String> {
    let mut cmd = Command::new("robocopy.exe");
    cmd.arg(from)
        .arg(to)
        .args(["/E", "/R:1", "/W:1", "/XJ", "/NP", "/NFL", "/NDL", "/NJH", "/BYTES"])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .creation_flags(CREATE_NO_WINDOW);
    if dry_run {
        cmd.arg("/L");
    }
    let mut child = cmd.spawn().map_err(|e| format!("Could not start the copy: {e}"))?;
    let stdout = child.stdout.take();
    let reader = std::thread::spawn(move || {
        let mut bytes = Vec::new();
        if let Some(mut stdout) = stdout {
            let _ = stdout.read_to_end(&mut bytes);
        }
        String::from_utf8_lossy(&bytes).into_owned()
    });
    let status = loop {
        if cancel.load(Ordering::Relaxed) {
            let _ = child.kill();
            let _ = child.wait();
            return Err("Backup stopped. Files copied so far are kept.".into());
        }
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) => std::thread::sleep(Duration::from_millis(150)),
            Err(e) => return Err(e.to_string()),
        }
    };
    let out = reader.join().unwrap_or_default();
    // 0-7 = fine, 8 = some files failed (counted in the table), 16 = nothing could be copied.
    if status.code().is_none_or(|code| code >= 16) {
        return Err(format!("Could not copy {from}. Check that the backup drive is connected and not full."));
    }
    parse_summary(&out).ok_or_else(|| format!("The copy of {from} did not finish properly"))
}

fn quick_backup(sources: &[Source], folder: &str, free: u64, cancel: &AtomicBool) -> Result<String, String> {
    let mut needed = 0;
    for s in sources {
        needed += robocopy(&s.path, &format!(r"{folder}\{}", s.name), true, cancel)?.bytes;
    }
    if needed > free {
        return Err(format!(
            "Not enough space: {} to copy, but only {} free. Choose fewer folders or another drive.",
            format_size(needed),
            format_size(free)
        ));
    }
    let mut total = Copied::default();
    for s in sources {
        let c = robocopy(&s.path, &format!(r"{folder}\{}", s.name), false, cancel)?;
        total.files += c.files;
        total.unchanged += c.unchanged;
        total.failed += c.failed;
        total.bytes += c.bytes;
    }
    save_last_run(&LastRun {
        when: sys::ps("(Get-Date).ToString('d MMM yyyy, HH:mm',[Globalization.CultureInfo]::InvariantCulture)"),
        copied: total.files,
        unchanged: total.unchanged,
        failed: total.failed,
        bytes: total.bytes,
        folder: folder.to_string(),
    });
    let copied = format!("{} files copied ({})", group_digits(total.files), format_size(total.bytes));
    if total.failed > 0 {
        Err(format!(
            "{copied}, but {} could not be copied. They may be open in another program.",
            group_digits(total.failed)
        ))
    } else if total.files == 0 {
        Ok("Everything was already backed up".into())
    } else {
        Ok(format!("Backup finished: {copied}"))
    }
}

// ---------------------------------------------------------------- page

enum Action {
    QuickBackup { sources: Vec<Source>, folder: String, free: u64 },
    CleanUp(u32),
    StopService,
}

pub struct Page {
    blocked_by_policy: bool,
    info: Loader<Info>,
    /// Which of Documents, Desktop, Pictures, Downloads to back up.
    include: [bool; 4],
    /// Drive letter chosen for Quick backup; empty = pick a sensible default.
    target: String,
    age: usize,
    cancel: Arc<AtomicBool>,
    backing_up: bool,
    confirm: Confirm<Action>,
    banner: Banner,
    job: Job,
}

pub fn new() -> Box<dyn Module> {
    Box::new(Page {
        blocked_by_policy: sys::reg_u32(Hive::Machine, POLICY, "Disabled") == Some(1),
        info: Loader::new(load),
        include: [true, true, true, false],
        target: String::new(),
        age: 4,
        cancel: Arc::default(),
        backing_up: false,
        confirm: Confirm::default(),
        banner: Banner::default(),
        job: Job::default(),
    })
}

impl Module for Page {
    fn ui(&mut self, ui: &mut Ui) {
        if self.banner.track(ui, &mut self.job).is_some() {
            self.backing_up = false;
            self.info.reload(load);
        }
        if let Some(action) = self.confirm.show(ui) {
            self.run(action);
        }
        self.status(ui);
        self.quick_backup(ui);
        self.file_history(ui);
        self.drives(ui);
        section(ui, "Related settings", |ui| {
            if nav_row(ui, icons::CLOUD_ARROW_UP, "Backup settings", "Windows Backup and folder syncing") {
                sys::open("ms-settings:backup");
            }
            if nav_row(ui, icons::ARCHIVE, "Backup and Restore (Windows 7)", "Older backups and system images") {
                sys::open("sdclt.exe"); // needs elevation, so it must go through the shell
            }
        });
    }
}

impl Page {
    fn run(&mut self, action: Action) {
        match action {
            Action::QuickBackup { sources, folder, free } => {
                self.cancel = Arc::default();
                let cancel = self.cancel.clone();
                self.backing_up = self.job.start(
                    &format!("Backing up to {folder}… You can keep working."),
                    move || quick_backup(&sources, &folder, free, &cancel),
                );
            }
            Action::CleanUp(days) => {
                self.job.start("Cleaning up old versions…", move || {
                    sys::run_result("FhManagew.exe", &["-cleanup", &days.to_string(), "-quiet"])
                        .map(|_| "Old versions were cleaned up".into())
                        .map_err(|_| "Nothing was cleaned up. The backup drive may be disconnected, or no versions are that old.".into())
                });
            }
            Action::StopService => {
                self.job.start("Stopping the File History service…", || {
                    sys::ps_elevated("Stop-Service -Name fhsvc").map(|_| "File History service stopped".into())
                });
            }
        }
    }

    fn status(&mut self, ui: &mut Ui) {
        let blocked = self.blocked_by_policy;
        section(ui, "Status", |ui| {
            let Some(info) = self.info.get(ui) else {
                loading(ui, "Checking File History…");
                return;
            };
            let p = pal(ui);
            let (icon, text, desc, color) = if blocked {
                (icons::PROHIBIT, "Off", "Turned off by your organization", p.text2)
            } else {
                match (&info.config, info.service_running) {
                    (Some(_), Some(true)) => (icons::CHECK_CIRCLE, "On", "Copies of your files are saved automatically", p.green),
                    (Some(_), _) => (icons::WARNING_CIRCLE, "Not running", "Set up, but not backing up right now", p.orange),
                    (None, None) => (icons::QUESTION, "Unknown", "Windows did not report a status", p.text2),
                    (None, _) => (icons::CLOCK_CLOCKWISE, "Off", "Not set up yet. You can use Quick backup below without it", p.text2),
                }
            };
            item_row(ui, icon, "File History", desc, |ui| badge(ui, text, color));
            if let Some(c) = &info.config {
                row(ui, "Backup drive", &c.target);
                row(ui, "Last backup", &c.last_backup);
                row(ui, "Save copies", &c.frequency);
                row(ui, "Keep versions", &c.retention);
            }
        });
    }

    fn quick_backup(&mut self, ui: &mut Ui) {
        let busy = self.job.busy();
        let mut start = None;
        section(ui, "Quick backup", |ui| {
            let Some(info) = self.info.get(ui) else {
                loading(ui, "Looking for folders and drives…");
                return;
            };
            for s in &info.sources {
                let slot = match s.name {
                    "Documents" => 0,
                    "Desktop" => 1,
                    "Pictures" => 2,
                    _ => 3,
                };
                toggle_row(ui, s.name, &s.path, &mut self.include[slot]);
            }
            if info.drives.is_empty() {
                empty_state(ui, icons::USB, "Connect a USB or external drive to back up to");
                return;
            }
            // Never preselect a network drive: other people may be able to read the copies.
            let mut pick = info
                .drives
                .iter()
                .position(|d| d.letter == self.target)
                .or_else(|| info.drives.iter().position(|d| d.kind != DriveKind::Network))
                .unwrap_or(0);
            let labels: Vec<String> = info
                .drives
                .iter()
                .map(|d| format!("{} · {} free", d.title(), format_size(d.free)))
                .collect();
            let labels: Vec<&str> = labels.iter().map(String::as_str).collect();
            let desc = match info.drives.get(pick).map(|d| d.kind) {
                Some(DriveKind::SameDisk) => "Same physical disk as Windows, so it won't help if that disk fails",
                Some(DriveKind::Network) => "A network drive. Other people may be able to see the copies",
                _ => "",
            };
            if dropdown_row(ui, "Back up to", desc, &mut pick, &labels) {
                self.target = info.drives[pick].letter.clone();
            }

            let chosen: Vec<Source> = info
                .sources
                .iter()
                .filter(|s| match s.name {
                    "Documents" => self.include[0],
                    "Desktop" => self.include[1],
                    "Pictures" => self.include[2],
                    _ => self.include[3],
                })
                .cloned()
                .collect();
            let status = match &info.last_run {
                Some(r) => {
                    let mut text = format!(
                        "Last run {}: {} copied ({}), {} already up to date",
                        r.when,
                        group_digits(r.copied),
                        format_size(r.bytes),
                        group_digits(r.unchanged)
                    );
                    if r.failed > 0 {
                        text += &format!(", {} failed", group_digits(r.failed));
                    }
                    text
                }
                None => "Copies new and changed files. Nothing is ever deleted".to_string(),
            };
            let folder = info.last_run.as_ref().map(|r| r.folder.clone());
            let clicked = row_with(ui, "Back up selected folders", &status, |ui| {
                if self.backing_up {
                    if danger_button(ui, "Stop").clicked() {
                        self.cancel.store(true, Ordering::Relaxed);
                    }
                    return false;
                }
                let clicked = ui
                    .add_enabled_ui(!busy && !chosen.is_empty(), |ui| primary_button(ui, "Start backup"))
                    .inner
                    .clicked();
                if let Some(folder) = folder
                    && button(ui, "Open backup folder").clicked()
                {
                    if Path::new(&folder).is_dir() {
                        sys::spawn("explorer.exe", &[&folder]);
                    } else {
                        self.banner.err(format!("{folder} is not available. Connect the backup drive and try again."));
                    }
                }
                clicked
            });
            if clicked && let Some(drive) = info.drives.get(pick) {
                start = Some((chosen, drive.letter.clone(), drive.free, drive.kind));
            }
        });
        let Some((sources, letter, free, kind)) = start else { return };
        let computer = std::env::var("COMPUTERNAME").unwrap_or_else(|_| "PC".into());
        let folder = format!(r"{letter}\RustControlPanel Backup\{computer}");
        let names: Vec<&str> = sources.iter().map(|s| s.name).collect();
        let mut body = format!(
            "{} will be copied to {folder}. Older copies there are updated; nothing is deleted.",
            names.join(", ")
        );
        if kind == DriveKind::Network {
            body += " Other people who can open this network drive may be able to see your files.";
        }
        self.confirm.ask(
            "Start backup?",
            &body,
            "Start backup",
            false,
            Action::QuickBackup { sources, folder, free },
        );
    }

    fn file_history(&mut self, ui: &mut Ui) {
        let busy = self.job.busy();
        let info = self.info.get(ui);
        let configured = info.is_some_and(|i| i.config.is_some());
        let running = info.and_then(|i| i.service_running);
        let ready = configured && !busy && !self.blocked_by_policy;
        let need_setup = "Available once File History is set up";

        section(ui, "File History", |ui| {
            if nav_row(ui, icons::GEAR, "Set up File History", "Opens Windows, where you turn it on or off and choose a drive") {
                sys::control("Microsoft.FileHistory");
            }
            let desc = if configured { "Save copies of changed files right away" } else { need_setup };
            let backup = row_with(ui, "Back up now", desc, |ui| {
                ui.add_enabled_ui(ready, |ui| button(ui, "Back up now")).inner.clicked()
            });
            if backup {
                self.job.start("Starting a File History backup…", || {
                    sys::run_result("FhManagew.exe", &["-backupnow"])
                        .map(|_| "Backup started. It continues in the background".into())
                });
            }

            let desc = if configured { "Free up space on the backup drive" } else { need_setup };
            let clean = row_with(ui, "Delete versions older than", desc, |ui| {
                ui.add_enabled_ui(ready, |ui| {
                    let clicked = danger_button(ui, "Clean up").clicked();
                    dropdown(ui, "fh_cleanup_age", &mut self.age, &AGE_LABELS);
                    clicked
                })
                .inner
            });
            if clean && let (Some(days), Some(label)) = (AGE_DAYS.get(self.age), AGE_LABELS.get(self.age)) {
                let what = if *days == 0 {
                    "Every saved version except the latest one of each file".to_string()
                } else {
                    format!("Saved versions older than {label}, except the latest one of each file,")
                };
                self.confirm.ask(
                    "Clean up old versions?",
                    &format!("{what} will be deleted from the File History drive. This can't be undone."),
                    "Clean up",
                    true,
                    Action::CleanUp(*days),
                );
            }

            if let Some(running) = running {
                let desc = "Does the backing up. Windows starts it when File History is on";
                let clicked = row_with(ui, "File History service", desc, |ui| {
                    let clicked = ui
                        .add_enabled_ui(!busy && !self.blocked_by_policy, |ui| {
                            button(ui, if running { "Stop" } else { "Start" })
                        })
                        .inner
                        .clicked();
                    if running {
                        admin_badge(ui);
                    }
                    let p = pal(ui);
                    badge(ui, if running { "Running" } else { "Stopped" }, if running { p.green } else { p.text2 });
                    clicked
                });
                if clicked && running {
                    self.confirm.ask(
                        "Stop the File History service?",
                        "Your files will not be backed up automatically until the service starts again.",
                        "Stop",
                        true,
                        Action::StopService,
                    );
                } else if clicked {
                    // Any signed-in user may start this service; only stopping it needs an administrator.
                    self.job.start("Starting the File History service…", || {
                        sys::ps_result("Start-Service -Name fhsvc").map(|_| "File History service started".into())
                    });
                }
            }
            if nav_row(ui, icons::CLOCK_COUNTER_CLOCKWISE, "Restore personal files", "Browse earlier versions of your files") {
                sys::open("FileHistory.exe");
            }
        });
    }

    fn drives(&mut self, ui: &mut Ui) {
        let refreshing = self.info.is_loading();
        let mut refresh = false;
        section(ui, "Drives you can back up to", |ui| {
            let Some(info) = self.info.get(ui) else {
                loading(ui, "Looking for drives…");
                return;
            };
            if info.drives.is_empty() {
                empty_state(ui, icons::USB, "No other drives found");
            }
            for d in &info.drives {
                drive_row(ui, d);
            }
            row_with(ui, "Connected a new drive?", "", |ui| {
                if refreshing {
                    ui.spinner();
                } else {
                    refresh = button(ui, "Refresh").clicked();
                }
            });
        });
        hint(ui, "Choose a drive on a different disk from Windows, so one failed disk can't take your backup with it.");
        if refresh {
            self.info.reload(load);
        }
    }
}

fn drive_row(ui: &mut Ui, d: &Drive) {
    let space = format!("{} free of {}", format_size(d.free), format_size(d.total));
    let icon = match d.kind {
        DriveKind::Network => icons::NETWORK,
        DriveKind::Removable => icons::USB,
        _ => icons::HARD_DRIVE,
    };
    item_row(ui, icon, &d.title(), &space, |ui| {
        let p = pal(ui);
        match d.kind {
            DriveKind::SameDisk => badge(ui, "Same disk as Windows", p.orange),
            DriveKind::Removable => badge(ui, "Removable", p.text2),
            DriveKind::Internal => badge(ui, "Internal", p.text2),
            DriveKind::Network => badge(ui, "Network", p.text2),
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_robocopy_summary() {
        let out = "               Total    Copied   Skipped  Mismatch    FAILED    Extras\r\n\
            \x20   Dirs :         2         2         0         0         0         0\r\n\
            \x20  Files :      1439      1400        38         0         1         0\r\n\
            \x20  Bytes : 134924630 134924000         0         0         0         0\r\n\
            \x20  Times :   0:00:00   0:00:00                       0:00:00   0:00:00\r\n\
            \x20  Ended : Friday, December 25, 2026 3:54:41 PM\r\n";
        let c = parse_summary(out).unwrap();
        assert_eq!((c.files, c.unchanged, c.failed, c.bytes), (1400, 38, 1, 134_924_000));
        assert!(parse_summary("ERROR 5").is_none());
    }

    #[test]
    fn describes_settings() {
        assert_eq!(frequency_text("3600"), "Every hour");
        assert_eq!(frequency_text("600"), "Every 10 minutes");
        assert_eq!(retention_text("AGE LIMIT", "365"), "1 year");
        assert_eq!(retention_text("DISABLED", "0"), "Forever");
        assert_eq!(group_digits(1234567), "1,234,567");
    }
}
