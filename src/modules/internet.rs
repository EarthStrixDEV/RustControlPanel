//! Internet Options: proxy, home page, encryption versions, IE-mode history, zone level,
//! hosts file and the classic inetcpl tabs.
//! Per-user settings are plain registry values, written directly and announced to WinINet.

use std::ffi::c_void;
use std::net::Ipv4Addr;
use std::time::{Duration, Instant, SystemTime};

use eframe::egui::Ui;
use winreg::RegKey;
use winreg::enums::{HKEY_CURRENT_USER, KEY_SET_VALUE};

use crate::modules::Module;
use crate::modules::network::field;
use crate::sys::{self, Hive, Job, Loader};
use crate::ui_kit::*;

const INET: &str = r"Software\Microsoft\Windows\CurrentVersion\Internet Settings";
const INET_POLICY: &str = r"Software\Policies\Microsoft\Windows\CurrentVersion\Internet Settings";
const IE_POLICY: &str = r"Software\Policies\Microsoft\Internet Explorer\Control Panel";
const IE_MAIN: &str = r"Software\Microsoft\Internet Explorer\Main";
const INTERNET_ZONE: &str = r"Software\Microsoft\Windows\CurrentVersion\Internet Settings\Zones\3";
const HTTPS_CHOICE: &str = r"Software\Microsoft\Windows\Shell\Associations\UrlAssociations\https\UserChoice";
const HOSTS: &str = r"C:\Windows\System32\drivers\etc\hosts";

/// `ProxyOverride` entry that means "names without a dot".
const LOCAL: &str = "<local>";

/// Re-read this often so changes made in the Windows dialogs show up here.
const REFRESH: Duration = Duration::from_secs(2);

/// Hosts entries listed before "and N more".
const HOSTS_PREVIEW: usize = 12;

struct Protocol {
    bit: u32,
    name: &'static str,
    safe: bool,
}

const PROTOCOLS: [Protocol; 5] = [
    Protocol { bit: 0x2000, name: "TLS 1.3", safe: true },
    Protocol { bit: 0x0800, name: "TLS 1.2", safe: true },
    Protocol { bit: 0x0200, name: "TLS 1.1", safe: false },
    Protocol { bit: 0x0080, name: "TLS 1.0", safe: false },
    Protocol { bit: 0x0020, name: "SSL 3.0", safe: false },
];
/// What Windows uses when `SecureProtocols` has never been set: TLS 1.2 and 1.3.
const DEFAULT_PROTOCOLS: u32 = 0x2800;

/// `ClearMyTracksByProcess` flag, name, description, selected at first.
const HISTORY_KINDS: [(u32, &str, &str, bool); 5] = [
    (8, "Temporary files", "Saved copies of pages, images and media", true),
    (2, "Cookies", "You will be signed out of websites", true),
    (1, "History", "List of visited sites", true),
    (16, "Form data", "Text you typed into forms", false),
    (32, "Passwords", "Saved sign-in passwords", false),
];

// ---------------------------------------------------------------- WinINet

#[link(name = "wininet")]
unsafe extern "system" {
    fn InternetSetOptionW(internet: *mut c_void, option: u32, buffer: *mut c_void, length: u32) -> i32;
}

const INTERNET_OPTION_REFRESH: u32 = 37;
const INTERNET_OPTION_SETTINGS_CHANGED: u32 = 39;

/// Tell running programs to read the internet settings again. It broadcasts to other
/// windows, so keep it off the UI thread.
fn notify_wininet() {
    std::thread::spawn(|| {
        for option in [INTERNET_OPTION_SETTINGS_CHANGED, INTERNET_OPTION_REFRESH] {
            // SAFETY: both options take no handle and no buffer (null, length 0) by documentation.
            unsafe { InternetSetOptionW(std::ptr::null_mut(), option, std::ptr::null_mut(), 0) };
        }
    });
}

// ---------------------------------------------------------------- data

#[derive(Clone, Default, PartialEq)]
struct Settings {
    proxy_on: bool,
    /// `host:port`, or `http=host:port;https=…` when each protocol has its own server.
    proxy_server: String,
    proxy_bypass: String,
    setup_script: String,
    home_page: String,
    browser: String,
    protocols: u32,
    zone_level: Option<u32>,
    /// Locked by Group Policy.
    proxy_locked: bool,
    script_locked: bool,
    home_locked: bool,
    protocols_locked: bool,
}

fn read() -> Settings {
    let s = |path: &str, name: &str| {
        sys::reg_string(Hive::User, path, name).unwrap_or_default().trim().to_string()
    };
    let locked = |name: &str| {
        [Hive::User, Hive::Machine].into_iter().any(|h| sys::reg_u32(h, IE_POLICY, name).unwrap_or(0) != 0)
    };
    // 0 = the whole PC shares one proxy setting that only administrators can change.
    let machine_wide = sys::reg_u32(Hive::Machine, INET_POLICY, "ProxySettingsPerUser") == Some(0);

    Settings {
        proxy_on: sys::reg_u32(Hive::User, INET, "ProxyEnable").unwrap_or(0) != 0,
        proxy_server: s(INET, "ProxyServer"),
        proxy_bypass: s(INET, "ProxyOverride"),
        setup_script: s(INET, "AutoConfigURL"),
        home_page: s(IE_MAIN, "Start Page"),
        browser: browser_name(&s(HTTPS_CHOICE, "ProgId")),
        protocols: sys::reg_u32(Hive::User, INET, "SecureProtocols").unwrap_or(DEFAULT_PROTOCOLS),
        zone_level: sys::reg_u32(Hive::User, INTERNET_ZONE, "CurrentLevel")
            .or_else(|| sys::reg_u32(Hive::Machine, INTERNET_ZONE, "CurrentLevel")),
        proxy_locked: machine_wide || locked("Proxy"),
        script_locked: machine_wide || locked("AutoConfig"),
        home_locked: locked("HomePage"),
        protocols_locked: [Hive::User, Hive::Machine]
            .into_iter()
            .any(|h| sys::reg_u32(h, INET_POLICY, "SecureProtocols").is_some()),
    }
}

fn browser_name(prog_id: &str) -> String {
    const KNOWN: [(&str, &str); 9] = [
        ("ChromeHTML", "Google Chrome"),
        ("MSEdge", "Microsoft Edge"),
        ("AppXq0fevzme2pys62n3e0fbqa7peapykr8v", "Microsoft Edge (legacy)"),
        ("Firefox", "Mozilla Firefox"),
        ("Brave", "Brave"),
        ("Opera", "Opera"),
        ("Vivaldi", "Vivaldi"),
        ("ChromiumHTM", "Chromium"),
        ("IE.", "Internet Explorer"),
    ];
    if prog_id.is_empty() {
        return "Not set".into();
    }
    if let Some((_, name)) = KNOWN.iter().find(|(prefix, _)| prog_id.starts_with(prefix)) {
        return (*name).into();
    }
    // Other browsers register a display name; "@…" values are unresolved resource strings.
    let key = format!(r"Software\Classes\{prog_id}\Application");
    [Hive::User, Hive::Machine]
        .into_iter()
        .filter_map(|h| sys::reg_string(h, &key, "ApplicationName"))
        .find(|n| !n.is_empty() && !n.starts_with('@'))
        .unwrap_or_else(|| prog_id.to_string())
}

/// `ProxyOverride` without `<local>`, and whether `<local>` was in it.
fn split_bypass(raw: &str) -> (String, bool) {
    let mut local = false;
    let sites: Vec<&str> = raw
        .split([';', ' '])
        .map(str::trim)
        .filter(|s| {
            let is_local = s.eq_ignore_ascii_case(LOCAL);
            local |= is_local;
            !s.is_empty() && !is_local
        })
        .collect();
    (sites.join(";"), local)
}

fn join_bypass(sites: &str, local: bool) -> String {
    match (sites.is_empty(), local) {
        (true, true) => LOCAL.into(),
        (false, true) => format!("{sites};{LOCAL}"),
        _ => sites.into(),
    }
}

/// Values in the edit fields, plus the same values as last read from Windows.
#[derive(Clone, Default, PartialEq)]
struct Draft {
    host: String,
    port: String,
    bypass: String,
    script: String,
    home: String,
}

impl Draft {
    fn of(s: &Settings) -> Self {
        // Separate servers per protocol do not fit in one address field.
        let single = if per_protocol(&s.proxy_server) { "" } else { &s.proxy_server };
        let single = single.strip_prefix("http://").unwrap_or(single).trim_end_matches('/');
        let (host, port) = single.rsplit_once(':').unwrap_or((single, ""));
        Self {
            host: host.to_string(),
            port: port.to_string(),
            bypass: split_bypass(&s.proxy_bypass).0,
            script: s.setup_script.clone(),
            home: s.home_page.clone(),
        }
    }

    /// `host:port`, or why it is not valid.
    fn server(&self) -> Result<String, &'static str> {
        let host = self.host.trim();
        if host.is_empty() {
            return Err("Enter a server name or IP address");
        }
        let label_ok = |l: &str| {
            !l.is_empty()
                && l.len() <= 63
                && !l.starts_with('-')
                && !l.ends_with('-')
                && l.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
        };
        let numeric = host.chars().all(|c| c.is_ascii_digit() || c == '.');
        if host.len() > 253 || !host.split('.').all(label_ok) || (numeric && host.parse::<Ipv4Addr>().is_err()) {
            return Err("The server should look like proxy.example.com or 10.0.0.5");
        }
        match self.port.trim().parse::<u16>() {
            Ok(port) if port > 0 => Ok(format!("{host}:{port}")),
            _ => Err("The port must be a number from 1 to 65535, often 8080"),
        }
    }

    /// Bypass list in the form Windows stores it.
    fn bypass_list(&self) -> Result<String, &'static str> {
        let sites: Vec<&str> =
            self.bypass.split([';', ',', ' ']).map(str::trim).filter(|s| !s.is_empty()).collect();
        let ok = |s: &&str| {
            s.eq_ignore_ascii_case(LOCAL)
                || s.chars().all(|c| c.is_alphanumeric() || matches!(c, '.' | '-' | '_' | '*' | ':' | '/' | '[' | ']'))
        };
        if sites.iter().all(ok) {
            Ok(split_bypass(&sites.join(";")).0)
        } else {
            Err("Exceptions should look like *.example.com;10.*")
        }
    }
}

fn per_protocol(server: &str) -> bool {
    server.contains(['=', ';'])
}

/// Empty is fine (it clears the setting).
fn url_problem(url: &str, schemes: &[&str]) -> Option<&'static str> {
    let url = url.trim();
    if url.is_empty() {
        return None;
    }
    let lower = url.to_ascii_lowercase();
    let known = schemes.iter().any(|s| lower.strip_prefix(s).is_some_and(|rest| !rest.is_empty()));
    if !known {
        Some("Start with http:// or https://")
    } else if url.chars().any(|c| c.is_whitespace() || c.is_control() || matches!(c, '"' | '<' | '>')) {
        Some("An address cannot contain spaces or quotes")
    } else {
        None
    }
}

fn read_hosts() -> Vec<(String, String)> {
    let bytes = std::fs::read(HOSTS).unwrap_or_default();
    String::from_utf8_lossy(&bytes)
        .trim_start_matches('\u{feff}')
        .lines()
        .filter_map(|l| {
            let line = l.split('#').next().unwrap_or_default().trim();
            let (ip, names) = line.split_once(char::is_whitespace)?;
            Some((names.split_whitespace().collect::<Vec<_>>().join(", "), ip.to_string()))
        })
        .collect()
}

fn hosts_modified() -> Option<SystemTime> {
    std::fs::metadata(HOSTS).and_then(|m| m.modified()).ok()
}

/// Lines describing the system-wide proxy.
fn read_winhttp() -> Vec<String> {
    // First line is the title; the rest is "Direct access…" or "Proxy Server(s) : …" / "Bypass List : …".
    sys::ps("netsh winhttp show proxy").lines().map(str::trim).filter(|l| !l.is_empty()).skip(1).map(String::from).collect()
}

fn write_string(path: &str, name: &str, value: &str) -> bool {
    if !value.is_empty() {
        return sys::reg_set_string(Hive::User, path, name, value);
    }
    // Windows treats a missing value as "not set"; an empty script URL would still count as one.
    let key = RegKey::predef(HKEY_CURRENT_USER).open_subkey_with_flags(path, KEY_SET_VALUE);
    match key.and_then(|k| k.delete_value(name)) {
        Ok(()) => true,
        Err(e) => e.kind() == std::io::ErrorKind::NotFound,
    }
}

fn open_tab(index: usize) {
    let applet = format!("inetcpl.cpl,,{index}");
    sys::spawn("rundll32.exe", &["shell32.dll,Control_RunDLL", &applet]);
}

// ---------------------------------------------------------------- page

enum Action {
    ClearHistory(u32),
    DisableProtocol(usize),
    ImportWinHttp { server: String, bypass: String },
    ResetWinHttp,
}

pub struct Page {
    settings: Settings,
    draft: Draft,
    read_at: Instant,
    history: [bool; HISTORY_KINDS.len()],
    winhttp: Loader<Vec<String>>,
    hosts: Loader<Vec<(String, String)>>,
    hosts_modified: Option<SystemTime>,
    banner: Banner,
    job: Job,
    confirm: Confirm<Action>,
}

pub fn new() -> Box<dyn Module> {
    let settings = read();
    Box::new(Page {
        draft: Draft::of(&settings),
        settings,
        read_at: Instant::now(),
        history: HISTORY_KINDS.map(|(.., on)| on),
        winhttp: Loader::new(read_winhttp),
        hosts: Loader::new(read_hosts),
        hosts_modified: hosts_modified(),
        banner: Banner::default(),
        job: Job::default(),
        confirm: Confirm::default(),
    })
}

fn enabled_button(ui: &mut Ui, enabled: bool, text: &str) -> bool {
    ui.add_enabled_ui(enabled, |ui| button(ui, text)).inner.clicked()
}

#[derive(PartialEq)]
enum Edit {
    None,
    Apply,
    Revert,
}

/// "Apply / Revert" pair, right-most first (for right-to-left rows).
fn apply_revert(ui: &mut Ui, valid: bool) -> Edit {
    let apply = ui.add_enabled_ui(valid, |ui| primary_button(ui, "Apply")).inner.clicked();
    let revert = button(ui, "Revert").clicked();
    match (apply, revert) {
        (true, _) => Edit::Apply,
        (_, true) => Edit::Revert,
        _ => Edit::None,
    }
}

impl Page {
    /// Pick up the real settings; edit fields the user has not touched follow along.
    fn refresh(&mut self) {
        let new = read();
        let (before, after) = (Draft::of(&self.settings), Draft::of(&new));
        let follow = |field: &mut String, old: &String, new: String| {
            if field == old {
                *field = new;
            }
        };
        follow(&mut self.draft.host, &before.host, after.host);
        follow(&mut self.draft.port, &before.port, after.port);
        follow(&mut self.draft.bypass, &before.bypass, after.bypass);
        follow(&mut self.draft.script, &before.script, after.script);
        follow(&mut self.draft.home, &before.home, after.home);
        self.settings = new;
        self.read_at = Instant::now();

        let modified = hosts_modified();
        if modified != self.hosts_modified {
            self.hosts_modified = modified;
            self.hosts.reload(read_hosts);
        }
    }

    /// Finish a direct registry write: announce it, re-read, report.
    fn written(&mut self, ok: bool, success: &str) {
        if ok {
            notify_wininet();
            self.banner.ok(success);
        } else {
            self.banner.err("Windows did not allow this change. Your organization may manage it.");
        }
        self.refresh();
    }

    fn proxy_section(&mut self, ui: &mut Ui) {
        let s = self.settings.clone();
        let saved = Draft::of(&s);
        let (_, local) = split_bypass(&s.proxy_bypass);
        section(ui, "Proxy", |ui| {
            let desc = match (s.proxy_on, s.proxy_server.is_empty()) {
                (true, false) => format!("On, web traffic goes through {}", s.proxy_server),
                (true, true) => "On, but no server address is set".into(),
                (false, false) => format!("Off, apps connect directly. Saved server: {}", s.proxy_server),
                (false, true) => "Off, apps connect directly".into(),
            };
            let mut on = s.proxy_on;
            let changed = ui
                .add_enabled_ui(!s.proxy_locked, |ui| toggle_row(ui, "Use a proxy server", &desc, &mut on))
                .inner;
            if changed && on && s.proxy_server.is_empty() {
                self.banner.err("Enter a server and port below and press Apply before turning the proxy on.");
            } else if changed {
                let ok = sys::reg_set_u32(Hive::User, INET, "ProxyEnable", on as u32);
                self.written(ok, if on { "Proxy is on" } else { "Proxy is off" });
            }

            if per_protocol(&s.proxy_server) {
                row(ui, "Separate servers", &s.proxy_server.replace(';', "  "));
            }
            ui.add_enabled_ui(!s.proxy_locked, |ui| {
                row_with(ui, "Server and port", "", |ui| {
                    field(ui, &mut self.draft.port, "8080", 48.0);
                    field(ui, &mut self.draft.host, "proxy.example.com", 200.0);
                });
                row_with(ui, "Do not use the proxy for", "Separate with semicolons, * matches anything", |ui| {
                    field(ui, &mut self.draft.bypass, "*.example.com;10.*", 264.0);
                });
            });

            let server_dirty = (&self.draft.host, &self.draft.port) != (&saved.host, &saved.port);
            let bypass_dirty = self.draft.bypass != saved.bypass;
            if server_dirty || bypass_dirty {
                self.apply_proxy_row(ui, &saved, server_dirty, local);
            }

            let mut skip_local = local;
            let desc = "Names without a dot, such as http://intranet";
            let changed = ui
                .add_enabled_ui(!s.proxy_locked, |ui| toggle_row(ui, "Do not use the proxy for local addresses", desc, &mut skip_local))
                .inner;
            if changed {
                let ok = write_string(INET, "ProxyOverride", &join_bypass(&saved.bypass, skip_local));
                self.written(ok, if skip_local { "Local addresses skip the proxy" } else { "Local addresses use the proxy" });
            }
        });

        section(ui, "", |ui| {
            ui.add_enabled_ui(!s.script_locked, |ui| {
                row_with(ui, "Automatic setup script", "Address of a .pac file from your network administrator", |ui| {
                    field(ui, &mut self.draft.script, "http://example.com/proxy.pac", 264.0);
                });
            });
            if self.draft.script != saved.script {
                let script = self.draft.script.trim().to_string();
                let problem = url_problem(&script, &["http://", "https://", "file://"]);
                let note = problem.unwrap_or(if script.is_empty() { "The script will be removed" } else { "Apps download this script to choose a proxy" });
                match row_with(ui, "Change setup script", note, |ui| apply_revert(ui, problem.is_none())) {
                    Edit::Apply => {
                        self.draft.script = script.clone();
                        let ok = write_string(INET, "AutoConfigURL", &script);
                        self.written(ok, if script.is_empty() { "Setup script removed" } else { "Setup script saved" });
                    }
                    Edit::Revert => self.draft.script = saved.script.clone(),
                    Edit::None => {}
                }
            }
        });
        if s.proxy_locked || s.script_locked {
            hint(ui, "Your organization manages these proxy settings.");
        } else {
            hint(ui, "Apps that are already open may need a restart to notice a proxy change.");
        }
    }

    fn apply_proxy_row(&mut self, ui: &mut Ui, saved: &Draft, server_dirty: bool, local: bool) {
        // Clearing both fields removes the server.
        let clearing = self.draft.host.trim().is_empty() && self.draft.port.trim().is_empty();
        let server = if clearing { Ok(String::new()) } else { self.draft.server() };
        let bypass = self.draft.bypass_list();
        let problem = server.as_ref().err().filter(|_| server_dirty).or(bypass.as_ref().err()).copied();
        let note = problem.unwrap_or(match (server_dirty, clearing) {
            (true, true) => "The saved server will be removed and the proxy turned off",
            (true, false) if per_protocol(&self.settings.proxy_server) => "Replaces the separate servers with this one",
            (true, false) if !self.settings.proxy_on => "Saves the server; use the switch above to turn it on",
            _ => "Takes effect immediately",
        });
        match row_with(ui, "Change proxy", note, |ui| apply_revert(ui, problem.is_none())) {
            Edit::Apply => {
                let mut ok = true;
                if server_dirty && let Ok(server) = server {
                    ok &= write_string(INET, "ProxyServer", &server);
                    if clearing {
                        ok &= sys::reg_set_u32(Hive::User, INET, "ProxyEnable", 0);
                    }
                }
                if self.draft.bypass != saved.bypass && let Ok(sites) = bypass {
                    // Typing <local> in the box works like the switch below it.
                    let local = local || split_bypass(&self.draft.bypass).1;
                    ok &= write_string(INET, "ProxyOverride", &join_bypass(&sites, local));
                }
                self.written(ok, "Proxy settings saved");
                if ok {
                    let now = Draft::of(&self.settings);
                    (self.draft.host, self.draft.port, self.draft.bypass) = (now.host, now.port, now.bypass);
                }
            }
            Edit::Revert => {
                self.draft.host = saved.host.clone();
                self.draft.port = saved.port.clone();
                self.draft.bypass = saved.bypass.clone();
            }
            Edit::None => {}
        }
    }

    fn browsing_section(&mut self, ui: &mut Ui) {
        let saved = self.settings.home_page.clone();
        section(ui, "Browsing", |ui| {
            row_with(ui, "Default browser", "Opens web links from other apps", |ui| {
                if button(ui, "Change").clicked() {
                    sys::open("ms-settings:defaultapps");
                }
                let p = pal(ui);
                ui.colored_label(p.text2, &self.settings.browser);
            });
            let desc = if self.settings.home_locked { "Managed by your organization" } else { "Used by Internet Explorer mode and older apps" };
            ui.add_enabled_ui(!self.settings.home_locked, |ui| {
                row_with(ui, "Home page", desc, |ui| {
                    field(ui, &mut self.draft.home, "https://example.com", 264.0);
                });
            });
            if self.draft.home != saved {
                let home = self.draft.home.trim().to_string();
                let problem = if home.is_empty() {
                    Some("Enter an address, or about:blank for an empty page")
                } else {
                    url_problem(&home, &["http://", "https://", "file://", "about:"])
                };
                let edit = row_with(ui, "Change home page", problem.unwrap_or("Opens the next time the browser starts"), |ui| {
                    apply_revert(ui, problem.is_none())
                });
                match edit {
                    Edit::Apply => {
                        self.draft.home = home.clone();
                        let ok = write_string(IE_MAIN, "Start Page", &home);
                        self.written(ok, "Home page saved");
                    }
                    Edit::Revert => self.draft.home = saved.clone(),
                    Edit::None => {}
                }
            }
        });
    }

    fn set_protocol(&mut self, index: usize, on: bool) {
        // Start from what is stored right now, not from what was on screen.
        let mask = read().protocols;
        let protocol = &PROTOCOLS[index];
        let mask = if on { mask | protocol.bit } else { mask & !protocol.bit };
        if PROTOCOLS.iter().all(|p| mask & p.bit == 0) {
            self.banner.err("Keep at least one version on, or secure websites cannot open.");
            return;
        }
        let ok = sys::reg_set_u32(Hive::User, INET, "SecureProtocols", mask);
        self.written(ok, &format!("{} is {}", protocol.name, if on { "on" } else { "off" }));
    }

    fn protocols_section(&mut self, ui: &mut Ui) {
        let mask = self.settings.protocols;
        let locked = self.settings.protocols_locked;
        section(ui, "Encryption versions", |ui| {
            for (i, protocol) in PROTOCOLS.iter().enumerate() {
                let state = mask & protocol.bit != 0;
                let desc = if protocol.safe { "Recommended" } else { "Outdated and unsafe, only for very old servers" };
                let mut on = state;
                let changed = row_with(ui, protocol.name, desc, |ui| {
                    let changed = ui.add_enabled_ui(!locked, |ui| toggle(ui, &mut on).changed()).inner;
                    if state && !protocol.safe {
                        badge(ui, "Not safe", pal(ui).orange);
                    }
                    changed
                });
                if !changed {
                    continue;
                }
                if protocol.safe && !on {
                    self.confirm.ask(
                        &format!("Turn off {}?", protocol.name),
                        "Most websites and many Windows apps need it for secure connections. Without it they may fail to open or sign in.",
                        "Turn off",
                        true,
                        Action::DisableProtocol(i),
                    );
                } else {
                    self.set_protocol(i, on);
                }
            }
        });
        if locked {
            hint(ui, "Your organization manages these versions.");
        } else {
            hint(ui, "Used by Windows and apps built on it. Chrome and Firefox choose their own.");
        }
    }

    fn history_section(&mut self, ui: &mut Ui) {
        section(ui, "Delete browsing history", |ui| {
            for ((_, name, desc, _), on) in HISTORY_KINDS.iter().zip(&mut self.history) {
                toggle_row(ui, name, desc, on);
            }
            let chosen = || HISTORY_KINDS.iter().zip(self.history).filter(|(_, on)| *on).map(|(k, _)| k);
            let flags: u32 = chosen().map(|k| k.0).sum();
            let names = chosen().map(|k| k.1.to_lowercase()).collect::<Vec<_>>().join(", ");
            let note = if flags == 0 { "Turn on what you want to delete" } else { "Cannot be undone" };
            row_with(ui, "Delete selected items", note, |ui| {
                let enabled = flags != 0 && !self.job.busy();
                if ui.add_enabled_ui(enabled, |ui| danger_button(ui, "Delete")).inner.clicked() {
                    self.confirm.ask(
                        "Delete browsing history?",
                        &format!("This removes {names} saved by Internet Explorer mode and Windows apps for your account. It cannot be undone."),
                        "Delete",
                        true,
                        Action::ClearHistory(flags),
                    );
                }
            });
        });
        hint(ui, "Covers Internet Explorer mode and older apps. Clear Chrome, Edge or Firefox in their own settings.");
    }

    fn zone_section(&mut self, ui: &mut Ui) {
        section(ui, "Internet zone security", |ui| {
            let p = pal(ui);
            let (level, desc, color) = match self.settings.zone_level {
                Some(0x10000) => ("Low", "Almost no protection from unsafe content", p.red),
                Some(0x10500) => ("Medium-low", "Few warnings, not meant for the internet", p.orange),
                Some(0x11000) => ("Medium", "Asks before running unsafe content", p.green),
                Some(0x11500) => ("Medium-high", "The recommended level for most websites", p.green),
                Some(0x12000) => ("High", "Strictest, some websites may not work", p.green),
                Some(_) => ("Custom", "Individual options were changed by hand", p.text2),
                None => ("Unknown", "Windows did not report a level", p.text2),
            };
            item_row(ui, icons::SHIELD_CHECK, "Security level", desc, |ui| {
                if button(ui, "Change").clicked() {
                    open_tab(1);
                }
                badge(ui, level, color);
            });
        });
    }

    fn winhttp_section(&mut self, ui: &mut Ui) {
        let busy = self.job.busy();
        section(ui, "System proxy for services", |ui| {
            let Some(lines) = self.winhttp.get(ui) else {
                loading(ui, "Reading the system proxy…");
                return;
            };
            if lines.is_empty() {
                row(ui, "Current setting", "Unavailable");
            }
            for line in lines {
                match line.split_once(" : ") {
                    Some((label, value)) => row(ui, label.trim(), value.trim()),
                    None => row(ui, "Current setting", line.trim_end_matches('.')),
                }
            }
            let s = &self.settings;
            let ready = s.proxy_on && !s.proxy_server.is_empty();
            let note = if ready { "Windows Update and services will use your proxy" } else { "Turn on your own proxy first" };
            row_with(ui, "Copy from my settings", note, |ui| {
                if enabled_button(ui, ready && !busy, "Import from user settings") {
                    self.confirm.ask(
                        "Use your proxy for the whole PC?",
                        &format!("Windows Update and background services for every user will connect through {}. If it is wrong they lose internet access.", s.proxy_server),
                        "Import",
                        false,
                        Action::ImportWinHttp { server: s.proxy_server.clone(), bypass: s.proxy_bypass.clone() },
                    );
                }
                admin_badge(ui);
            });
            row_with(ui, "Connect directly", "Removes the system proxy", |ui| {
                if ui.add_enabled_ui(!busy, |ui| danger_button(ui, "Reset")).inner.clicked() {
                    self.confirm.ask(
                        "Reset the system proxy?",
                        "Windows Update and background services will connect directly. On a network that requires a proxy they lose internet access. Your own proxy settings stay the same.",
                        "Reset",
                        true,
                        Action::ResetWinHttp,
                    );
                }
                admin_badge(ui);
            });
        });
    }

    fn hosts_section(&mut self, ui: &mut Ui) {
        section(ui, "Names and addresses", |ui| {
            row_with(ui, "Clear DNS cache", "Fixes sites that recently moved to a new address", |ui| {
                if enabled_button(ui, !self.job.busy(), "Clear") {
                    self.job.start("Clearing the DNS cache…", super::network::flush_dns);
                }
            });
            let count = self.hosts.get(ui).map(Vec::len);
            let desc = match count {
                None => "Reading…".into(),
                Some(0) => "No custom entries".into(),
                Some(1) => "1 custom entry, used before DNS".into(),
                Some(n) => format!("{n} custom entries, used before DNS"),
            };
            row_with(ui, "Hosts file", &desc, |ui| {
                if button(ui, "Edit hosts file").clicked() {
                    sys::spawn_elevated("notepad.exe", HOSTS);
                }
                admin_badge(ui);
            });
            if let Some(hosts) = self.hosts.get(ui) {
                for (names, ip) in hosts.iter().take(HOSTS_PREVIEW) {
                    row(ui, names, ip);
                }
                if hosts.len() > HOSTS_PREVIEW {
                    row(ui, &format!("And {} more", hosts.len() - HOSTS_PREVIEW), "Open the file to see all");
                }
            }
        });
    }

    fn start(&mut self, action: Action) {
        match action {
            Action::DisableProtocol(i) => self.set_protocol(i, false),
            Action::ClearHistory(flags) => {
                self.job.start("Deleting browsing history…", move || {
                    let entry = "InetCpl.cpl,ClearMyTracksByProcess";
                    sys::run_result("rundll32.exe", &[entry, &flags.to_string()])
                        .map(|_| "Windows finished clearing the selected history".into())
                });
            }
            Action::ImportWinHttp { server, bypass } => {
                self.job.start("Changing the system proxy…", move || {
                    // Same result as "import proxy source=ie", but that command would read the
                    // administrator's settings when the prompt is answered with another account.
                    let mut command = format!("netsh winhttp set proxy 'proxy-server={}'", sys::psq(&server));
                    if !bypass.is_empty() {
                        command.push_str(&format!(" 'bypass-list={}'", sys::psq(&bypass)));
                    }
                    winhttp(&command).map(|_| "The system proxy now matches yours".into())
                });
            }
            Action::ResetWinHttp => {
                self.job.start("Resetting the system proxy…", || {
                    winhttp("netsh winhttp reset proxy").map(|_| "The system proxy was removed".into())
                });
            }
        }
    }
}

/// Elevated netsh call; a failing exit code becomes an error message.
fn winhttp(command: &str) -> Result<String, String> {
    sys::ps_elevated(&format!("$o = {command} | Out-String; if ($LASTEXITCODE -ne 0) {{ throw $o.Trim() }}"))
}

fn related_section(ui: &mut Ui) {
    section(ui, "Related settings", |ui| {
        if nav_row(ui, icons::GLOBE, "Proxy settings", "Automatic detection and other proxy options") {
            sys::open("ms-settings:network-proxy");
        }
        // In the order of the tabs in the classic Internet Properties dialog.
        let tabs = [
            (icons::HOUSE, "General", "Home page, history and appearance"),
            (icons::SHIELD_CHECK, "Security", "Security level for each zone"),
            (icons::EYE_SLASH, "Privacy", "Cookies, location and pop-up blocker"),
            (icons::CERTIFICATE, "Content", "Certificates, AutoComplete and feeds"),
            (icons::PLUGS_CONNECTED, "Connections", "Dial-up, VPN and LAN settings"),
            (icons::SQUARES_FOUR, "Programs", "Default apps for web links and add-ons"),
            (icons::SLIDERS_HORIZONTAL, "Advanced", "Detailed browsing and security options"),
        ];
        for (index, (icon, title, desc)) in tabs.into_iter().enumerate() {
            if nav_row(ui, icon, title, desc) {
                open_tab(index);
            }
        }
        if nav_row(ui, icons::ARROW_COUNTER_CLOCKWISE, "Reset Internet settings", "Opens the Advanced tab, where you can review and press Reset") {
            open_tab(6);
        }
    });
}

impl Module for Page {
    fn ui(&mut self, ui: &mut Ui) {
        if self.banner.track(ui, &mut self.job).is_some() {
            self.refresh();
            self.winhttp.reload(read_winhttp);
        }
        if let Some(action) = self.confirm.show(ui) {
            self.start(action);
        }
        if self.read_at.elapsed() >= REFRESH {
            self.refresh();
        }

        self.proxy_section(ui);
        self.browsing_section(ui);
        self.zone_section(ui);
        self.protocols_section(ui);
        self.hosts_section(ui);
        self.history_section(ui);
        self.winhttp_section(ui);
        related_section(ui);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn server(host: &str, port: &str) -> Result<String, &'static str> {
        Draft { host: host.into(), port: port.into(), ..Default::default() }.server()
    }

    #[test]
    fn proxy_server_is_validated() {
        assert_eq!(server("proxy.example.com", "8080").as_deref(), Ok("proxy.example.com:8080"));
        assert_eq!(server(" 10.0.0.5 ", "3128").as_deref(), Ok("10.0.0.5:3128"));
        for (h, p) in [("", "80"), ("a b", "80"), ("10.0.0", "80"), ("x;y", "80"), ("http://x", "80"), ("x", "0"), ("x", "70000")] {
            assert!(server(h, p).is_err(), "{h}:{p}");
        }
    }

    #[test]
    fn bypass_list_round_trips() {
        assert_eq!(split_bypass("*.a.com;<local>;10.*"), ("*.a.com;10.*".into(), true));
        assert_eq!(join_bypass("*.a.com", true), "*.a.com;<local>");
        assert_eq!(join_bypass("", true), "<local>");
        assert_eq!(join_bypass("", false), "");
        assert!(Draft { bypass: "a\"b".into(), ..Default::default() }.bypass_list().is_err());
    }

    #[test]
    fn urls_are_checked() {
        assert_eq!(url_problem("", &["http://"]), None);
        assert_eq!(url_problem("http://x/p.pac", &["http://"]), None);
        assert!(url_problem("ftp://x", &["http://"]).is_some());
        assert!(url_problem("http://", &["http://"]).is_some());
        assert!(url_problem("http://a b", &["http://"]).is_some());
    }
}
