//! Thin helpers for talking to Windows: hidden processes, PowerShell,
//! the registry, and background loading so the UI thread never blocks.
#![allow(dead_code)]

use std::os::windows::process::CommandExt;
use std::process::{Command, Stdio};
use std::sync::mpsc::{Receiver, channel};

use eframe::egui;
use winreg::RegKey;
use winreg::enums::{HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, KEY_READ, KEY_SET_VALUE};

const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// Run a program without flashing a console window and return its trimmed stdout.
/// Returns an empty string on failure. BLOCKS — call from a `Loader`, never from UI code.
pub fn run(program: &str, args: &[&str]) -> String {
    Command::new(program)
        .args(args)
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .creation_flags(CREATE_NO_WINDOW)
        .output()
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
        .unwrap_or_default()
}

/// Run a PowerShell script (UTF-8 output) and return trimmed stdout.
/// BLOCKS (~0.3–2 s) — call from a `Loader`, never directly from UI code.
pub fn ps(script: &str) -> String {
    let full = format!(
        "$ErrorActionPreference='SilentlyContinue';[Console]::OutputEncoding=[Text.Encoding]::UTF8;{script}"
    );
    run(
        "powershell.exe",
        &["-NoProfile", "-NonInteractive", "-ExecutionPolicy", "Bypass", "-Command", &full],
    )
}

/// Run a PowerShell script in the background, ignoring the result (fire and forget).
pub fn ps_detached(script: &str) {
    let script = script.to_string();
    std::thread::spawn(move || {
        ps(&script);
    });
}

/// Launch a program and do not wait for it (e.g. `spawn("rstrui.exe", &[])`).
pub fn spawn(program: &str, args: &[&str]) {
    let _ = Command::new(program)
        .args(args)
        .creation_flags(CREATE_NO_WINDOW)
        .spawn();
}

/// Open a file, folder, `.cpl`, URL or `ms-settings:` URI with the shell.
pub fn open(target: &str) {
    spawn("cmd.exe", &["/C", "start", "", target]);
}

/// Open a classic Control Panel item by canonical name,
/// e.g. `control("Microsoft.Mouse")`.
pub fn control(canonical_name: &str) {
    spawn("control.exe", &["/name", canonical_name]);
}

// ---------------------------------------------------------------- registry

#[derive(Clone, Copy)]
pub enum Hive {
    User,
    Machine,
}

fn hive(h: Hive) -> RegKey {
    RegKey::predef(match h {
        Hive::User => HKEY_CURRENT_USER,
        Hive::Machine => HKEY_LOCAL_MACHINE,
    })
}

pub fn reg_string(h: Hive, path: &str, name: &str) -> Option<String> {
    hive(h)
        .open_subkey_with_flags(path, KEY_READ)
        .ok()?
        .get_value::<String, _>(name)
        .ok()
}

pub fn reg_u32(h: Hive, path: &str, name: &str) -> Option<u32> {
    hive(h)
        .open_subkey_with_flags(path, KEY_READ)
        .ok()?
        .get_value::<u32, _>(name)
        .ok()
}

/// Write a DWORD. Returns false if access was denied (HKLM needs admin).
pub fn reg_set_u32(h: Hive, path: &str, name: &str, value: u32) -> bool {
    hive(h)
        .open_subkey_with_flags(path, KEY_SET_VALUE)
        .and_then(|k| k.set_value(name, &value))
        .is_ok()
}

pub fn reg_set_string(h: Hive, path: &str, name: &str, value: &str) -> bool {
    hive(h)
        .open_subkey_with_flags(path, KEY_SET_VALUE)
        .and_then(|k| k.set_value(name, &value))
        .is_ok()
}

/// Names of the sub-keys under `path`.
pub fn reg_subkeys(h: Hive, path: &str) -> Vec<String> {
    hive(h)
        .open_subkey_with_flags(path, KEY_READ)
        .map(|k| k.enum_keys().flatten().collect())
        .unwrap_or_default()
}

/// `(name, value-as-string)` for every value under `path`.
pub fn reg_values(h: Hive, path: &str) -> Vec<(String, String)> {
    hive(h)
        .open_subkey_with_flags(path, KEY_READ)
        .map(|k| {
            k.enum_values()
                .flatten()
                .map(|(n, v)| (n, v.to_string()))
                .collect()
        })
        .unwrap_or_default()
}

// ---------------------------------------------------------------- loader

/// Runs a closure on a background thread and hands the result to the UI when ready.
///
/// ```ignore
/// let mut info = Loader::new(|| sys::ps("Get-Date"));
/// if let Some(text) = info.get(ui) { ui.label(text); } else { ui_kit::loading(ui, "Loading…"); }
/// ```
pub struct Loader<T: Send + 'static> {
    rx: Option<Receiver<T>>,
    value: Option<T>,
}

impl<T: Send + 'static> Loader<T> {
    pub fn new(f: impl FnOnce() -> T + Send + 'static) -> Self {
        let (tx, rx) = channel();
        std::thread::spawn(move || {
            let _ = tx.send(f());
        });
        Self { rx: Some(rx), value: None }
    }

    /// Start a new background load; the previous value stays visible until it finishes.
    pub fn reload(&mut self, f: impl FnOnce() -> T + Send + 'static) {
        let (tx, rx) = channel();
        std::thread::spawn(move || {
            let _ = tx.send(f());
        });
        self.rx = Some(rx);
    }

    fn poll(&mut self, ctx: &egui::Context) {
        if let Some(rx) = &self.rx {
            match rx.try_recv() {
                Ok(v) => {
                    self.value = Some(v);
                    self.rx = None;
                }
                Err(std::sync::mpsc::TryRecvError::Empty) => {
                    ctx.request_repaint_after(std::time::Duration::from_millis(80));
                }
                Err(_) => self.rx = None,
            }
        }
    }

    /// The loaded value, or `None` while still loading. Keeps the UI repainting while pending.
    pub fn get(&mut self, ui: &egui::Ui) -> Option<&T> {
        self.poll(ui.ctx());
        self.value.as_ref()
    }

    pub fn get_mut(&mut self, ui: &egui::Ui) -> Option<&mut T> {
        self.poll(ui.ctx());
        self.value.as_mut()
    }

    /// True while a background load is running.
    pub fn is_loading(&self) -> bool {
        self.rx.is_some()
    }
}

// ---------------------------------------------------------------- actions

/// Run a program hidden; `Ok(stdout)` on exit code 0, otherwise `Err(stderr or stdout)`. BLOCKS.
pub fn run_result(program: &str, args: &[&str]) -> Result<String, String> {
    let out = Command::new(program)
        .args(args)
        .stdin(Stdio::null())
        .creation_flags(CREATE_NO_WINDOW)
        .output()
        .map_err(|e| e.to_string())?;
    let stdout = String::from_utf8_lossy(&out.stdout).trim().to_string();
    if out.status.success() {
        Ok(stdout)
    } else {
        let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
        Err(if !stderr.is_empty() {
            stderr
        } else if !stdout.is_empty() {
            stdout
        } else {
            format!("{program} failed ({})", out.status)
        })
    }
}

/// Run a PowerShell script that CHANGES something. Errors stop the script and come back
/// as `Err(message)` (first line of the PowerShell error). BLOCKS — use inside a `Job`.
pub fn ps_result(script: &str) -> Result<String, String> {
    let full = format!(
        "$ErrorActionPreference='Stop';[Console]::OutputEncoding=[Text.Encoding]::UTF8;\
         try {{ & {{ {script} }} | Out-String -Width 4096 | Write-Output; exit 0 }} \
         catch {{ [Console]::Error.WriteLine($_.Exception.Message); exit 1 }}"
    );
    run_result(
        "powershell.exe",
        &["-NoProfile", "-NonInteractive", "-ExecutionPolicy", "Bypass", "-Command", &full],
    )
    .map_err(|e| e.lines().next().unwrap_or("Unknown error").to_string())
}

/// True when this process already has administrator rights (cached).
pub fn is_admin() -> bool {
    static ADMIN: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    // `fltmc` only succeeds for elevated processes.
    *ADMIN.get_or_init(|| run_result("fltmc.exe", &[]).is_ok())
}

/// Run a PowerShell script WITH administrator rights. If the app is not elevated,
/// Windows shows the UAC prompt first; declining it returns `Err("Cancelled…")`.
/// Output/errors are passed back through temp files. BLOCKS — use inside a `Job`.
pub fn ps_elevated(script: &str) -> Result<String, String> {
    if is_admin() {
        return ps_result(script);
    }
    static SEQ: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
    let n = SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let dir = std::env::temp_dir().join("RustControlPanel");
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let base = dir.join(format!("job-{}-{n}", std::process::id()));
    let (ps1, out, err) = (
        base.with_extension("ps1"),
        base.with_extension("out"),
        base.with_extension("err"),
    );
    let q = |p: &std::path::Path| p.display().to_string().replace('\'', "''");
    let body = format!(
        "$ErrorActionPreference='Stop'\r\ntry {{\r\n$r = & {{\r\n{script}\r\n}} | Out-String -Width 4096\r\n\
         [IO.File]::WriteAllText('{}', $r)\r\nexit 0\r\n}} catch {{\r\n\
         [IO.File]::WriteAllText('{}', $_.Exception.Message)\r\nexit 1\r\n}}\r\n",
        q(&out),
        q(&err)
    );
    // UTF-8 BOM so Windows PowerShell reads non-ASCII text correctly.
    let mut bytes = vec![0xEF, 0xBB, 0xBF];
    bytes.extend_from_slice(body.as_bytes());
    std::fs::write(&ps1, bytes).map_err(|e| e.to_string())?;

    let launcher = format!(
        "try {{ $p = Start-Process powershell.exe -Verb RunAs -WindowStyle Hidden -Wait -PassThru \
         -ArgumentList '-NoProfile','-ExecutionPolicy','Bypass','-File','\"{}\"'; exit $p.ExitCode }} \
         catch {{ exit 1223 }}",
        q(&ps1)
    );
    let status = Command::new("powershell.exe")
        .args(["-NoProfile", "-NonInteractive", "-Command", &launcher])
        .stdin(Stdio::null())
        .creation_flags(CREATE_NO_WINDOW)
        .status()
        .map_err(|e| e.to_string());
    let read = |p: &std::path::Path| std::fs::read_to_string(p).unwrap_or_default().trim().to_string();
    let (stdout, stderr) = (read(&out), read(&err));
    for f in [&ps1, &out, &err] {
        let _ = std::fs::remove_file(f);
    }
    match status?.code() {
        Some(0) => Ok(stdout),
        Some(1223) => Err("Cancelled at the administrator prompt".into()),
        _ if !stderr.is_empty() => Err(stderr.lines().next().unwrap_or_default().to_string()),
        _ => Err("The action failed".into()),
    }
}

/// Launch a program elevated (UAC prompt), without waiting. For tools that insist on admin.
pub fn spawn_elevated(program: &str, args: &str) {
    let args = if args.is_empty() {
        String::new()
    } else {
        format!(" -ArgumentList '{}'", args.replace('\'', "''"))
    };
    ps_detached(&format!(
        "Start-Process '{}' -Verb RunAs{args}",
        program.replace('\'', "''")
    ));
}

/// Quote a value for use inside a PowerShell single-quoted string: `format!("'{}'", sys::psq(name))`.
/// ALWAYS use this for user-typed text or names read from the system.
pub fn psq(s: &str) -> String {
    // PowerShell also treats the typographic quotes U+2018/2019/201A/201B as string delimiters.
    let mut out = String::with_capacity(s.len() + 4);
    for c in s.chars() {
        out.push(c);
        if matches!(c, '\'' | '\u{2018}' | '\u{2019}' | '\u{201A}' | '\u{201B}') {
            out.push(c);
        }
    }
    out
}

/// One background action at a time, with a label for the progress banner.
///
/// ```ignore
/// self.job.start("Creating restore point…", || sys::ps_elevated("Checkpoint-Computer -Description 'Manual'").map(|_| "Restore point created".into()));
/// // every frame, at the top of ui():
/// if let Some(result) = self.banner.track(ui, &mut self.job) { if result.is_ok() { self.reload(); } }
/// ```
#[derive(Default)]
pub struct Job {
    rx: Option<Receiver<Result<String, String>>>,
    label: String,
}

impl Job {
    /// Start `f` in the background. Ignored (returns false) if a job is already running.
    /// `f` returns `Ok(success message)` or `Err(error message)`.
    pub fn start(
        &mut self,
        label: &str,
        f: impl FnOnce() -> Result<String, String> + Send + 'static,
    ) -> bool {
        if self.rx.is_some() {
            return false;
        }
        let (tx, rx) = channel();
        std::thread::spawn(move || {
            let _ = tx.send(f());
        });
        self.rx = Some(rx);
        self.label = label.to_string();
        true
    }

    pub fn busy(&self) -> bool {
        self.rx.is_some()
    }

    pub fn label(&self) -> &str {
        &self.label
    }

    /// Returns the result exactly once, on the frame the job finishes.
    pub fn poll(&mut self, ctx: &egui::Context) -> Option<Result<String, String>> {
        let rx = self.rx.as_ref()?;
        match rx.try_recv() {
            Ok(r) => {
                self.rx = None;
                Some(r)
            }
            Err(std::sync::mpsc::TryRecvError::Empty) => {
                ctx.request_repaint_after(std::time::Duration::from_millis(80));
                None
            }
            Err(_) => {
                self.rx = None;
                Some(Err("The action stopped unexpectedly".into()))
            }
        }
    }
}
