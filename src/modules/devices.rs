//! Devices and Printers: manage printers, the print queue service and connected hardware.

use std::collections::HashMap;

use eframe::egui::{self, Color32, RichText, Ui};

use crate::modules::Module;
use crate::sys::{self, Hive, Job, Loader};
use crate::ui_kit::*;

const PRINTERS: &str = "$t=[string][char]9;'spl'+$t+(Get-Service Spooler).Status;\
    $j=@{};Get-CimInstance Win32_PrintJob|ForEach-Object{$n=$_.Name -replace ', \\d+$','';$j[$n]=1+$j[$n]};\
    Get-CimInstance Win32_Printer|ForEach-Object{\
    $paused=(($_.PrinterState -band 1) -ne 0) -or ($_.ExtendedPrinterStatus -eq 8);\
    'prn',$_.Name,$_.DriverName,$_.PortName,$_.Default,$_.WorkOffline,$paused,[int]$j[$_.Name],\
    [int]$_.DetectedErrorState -join $t}";

/// Everything the page lists, plus any present device that Windows reports a problem for.
const DEVICES: &str = "$t=[string][char]9;\
    $c='Keyboard','Mouse','Monitor','AudioEndpoint','Bluetooth','Camera','Image','DiskDrive','Biometric';\
    Get-CimInstance Win32_PnPEntity|Where-Object{$_.Present -and ($_.ConfigManagerErrorCode -ne 0 -or $c -contains $_.PNPClass)}|\
    ForEach-Object{'dev',$_.PNPClass,$_.Name,([int]$_.ConfigManagerErrorCode),$_.PNPDeviceID -join $t}";

/// DEVPKEY_Bluetooth_IsConnected for each paired device.
const BLUETOOTH: &str = "$t=[string][char]9;\
    Get-PnpDevice -PresentOnly -Class Bluetooth|Where-Object InstanceId -like 'BTHENUM\\DEV_*'|\
    Get-PnpDeviceProperty -KeyName '{83DA6326-97A6-4088-9453-A1923F573B29} 15'|\
    ForEach-Object{'bt',$_.InstanceId,$_.Data -join $t}";

const DRIVERS: &str = "Get-PrinterDriver|ForEach-Object{$_.Name}|Sort-Object -Unique";

const DEFAULT_PRINTER_KEY: &str = r"Software\Microsoft\Windows NT\CurrentVersion\Windows";
const AUTO_DRIVER: &str = "Automatic";

// ---------------------------------------------------------------- shared helpers

/// "…" button that opens a small menu. The closure returns the picked action, if any.
pub(super) fn more_menu<R>(
    ui: &mut Ui,
    enabled: bool,
    items: impl FnOnce(&mut Ui) -> Option<R>,
) -> Option<R> {
    let dots = egui::Button::new(RichText::new(icons::DOTS_THREE).size(16.0)).corner_radius(7);
    if !enabled {
        ui.add_enabled(false, dots);
        return None;
    }
    let (_, inner) = egui::containers::menu::MenuButton::from_button(dots).ui(ui, |ui| {
        ui.set_min_width(200.0);
        ui.spacing_mut().button_padding = egui::vec2(8.0, 5.0);
        items(ui)
    });
    inner.and_then(|i| i.inner)
}

/// One entry of a `more_menu`. Returns true when clicked (the menu closes by itself).
pub(super) fn menu_item(ui: &mut Ui, icon: &str, text: &str, danger: bool) -> bool {
    let p = pal(ui);
    let color: Color32 = if danger { p.red } else { p.text };
    ui.add(egui::Button::new(RichText::new(format!("{icon}  {text}")).size(13.0).color(color)))
        .clicked()
}

/// Adds the shield Windows users know from "this will ask for an administrator".
pub(super) fn with_shield(text: &str) -> String {
    if sys::is_admin() { text.to_string() } else { format!("{text}  {}", icons::SHIELD_CHECK) }
}

fn action_button(ui: &mut Ui, enabled: bool, text: &str) -> bool {
    ui.add_enabled(enabled, egui::Button::new(RichText::new(text).size(13.0)).corner_radius(7)).clicked()
}

/// Text box of normal height: inside a row the kit's field would stretch to the row's height.
fn field(ui: &mut Ui, text: &mut String, hint: &str) {
    ui.allocate_ui_with_layout(egui::vec2(256.0, 28.0), egui::Layout::top_down(egui::Align::Min), |ui| {
        text_field(ui, text, hint, 240.0);
    });
}

fn field_row(ui: &mut Ui, label: &str, desc: &str, text: &mut String, hint: &str) {
    row_with(ui, label, desc, |ui| field(ui, text, hint));
}

const DENIED: &str = "RCP_ACCESS_DENIED";

/// `script`, but failing with `DENIED` when the reason is missing rights.
fn mark_denied(script: &str) -> String {
    format!(
        "try {{ {script}\n }} catch {{ $e=$_; \
         if ($e.Exception.HResult -eq -2147024891 -or $e.FullyQualifiedErrorId -match '0x80070005' \
         -or \"$($e.CategoryInfo.Category)\" -eq 'PermissionDenied' \
         -or \"$($e.Exception.NativeErrorCode)\" -eq 'AccessDenied' \
         -or $e.Exception.Message -match 'denied') {{ throw '{DENIED}' }}; throw }}"
    )
}

/// Try as the signed-in user first; ask for an administrator only if Windows says "access denied".
fn user_then_admin(script: &str) -> Result<String, String> {
    match sys::ps_result(&mark_denied(script)) {
        Err(e) if e.contains(DENIED) => sys::ps_elevated(script),
        other => other,
    }
}

// ---------------------------------------------------------------- model

struct Printer {
    name: String,
    detail: String,
    default: bool,
    offline: bool,
    paused: bool,
    jobs: u32,
    /// Something the printer itself complains about, e.g. "Out of paper".
    trouble: Option<&'static str>,
}

struct Printing {
    /// `None` when Windows did not tell us.
    spooler: Option<String>,
    printers: Vec<Printer>,
}

/// Declared in the order the list shows them.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Kind {
    Monitor,
    Keyboard,
    Mouse,
    AudioOutput,
    AudioInput,
    Camera,
    Scanner,
    BluetoothDevice,
    BluetoothAdapter,
    Disk,
    Biometric,
    Network,
    Other,
}

impl Kind {
    fn new(class: &str, id: &str) -> Option<Self> {
        Some(match class {
            "Monitor" => Kind::Monitor,
            "Keyboard" => Kind::Keyboard,
            "Mouse" => Kind::Mouse,
            // Recording endpoints have ids starting with {0.0.1.
            "AudioEndpoint" if id.contains("{0.0.1.") => Kind::AudioInput,
            "AudioEndpoint" => Kind::AudioOutput,
            "Camera" => Kind::Camera,
            "Image" => Kind::Scanner,
            "Bluetooth" if id.contains(r"\DEV_") => Kind::BluetoothDevice,
            // Every other BTH* entry is an internal service or protocol, not a device.
            "Bluetooth" if id.starts_with("BTH") => return None,
            "Bluetooth" => Kind::BluetoothAdapter,
            "DiskDrive" => Kind::Disk,
            "Biometric" => Kind::Biometric,
            "Net" => Kind::Network,
            _ => return None,
        })
    }

    fn label(self) -> &'static str {
        match self {
            Kind::Monitor => "Monitor",
            Kind::Keyboard => "Keyboard",
            Kind::Mouse => "Mouse or touchpad",
            Kind::AudioOutput => "Audio output",
            Kind::AudioInput => "Microphone",
            Kind::Camera => "Camera",
            Kind::Scanner => "Scanner or camera",
            // Windows lists paired devices even while they are out of range.
            Kind::BluetoothDevice => "Paired Bluetooth device",
            Kind::BluetoothAdapter => "Bluetooth adapter",
            Kind::Disk => "Disk drive",
            Kind::Biometric => "Sign-in sensor",
            Kind::Network => "Network adapter",
            Kind::Other => "Other hardware",
        }
    }

    fn icon(self) -> &'static str {
        match self {
            Kind::Monitor => icons::MONITOR,
            Kind::Keyboard => icons::KEYBOARD,
            Kind::Mouse => icons::MOUSE,
            Kind::AudioOutput => icons::SPEAKER_HIGH,
            Kind::AudioInput => icons::MICROPHONE,
            Kind::Camera => icons::CAMERA,
            Kind::Scanner => icons::SCAN,
            Kind::BluetoothDevice | Kind::BluetoothAdapter => icons::BLUETOOTH,
            Kind::Disk => icons::HARD_DRIVE,
            Kind::Biometric => icons::FINGERPRINT,
            Kind::Network => icons::NETWORK,
            Kind::Other => icons::CPU,
        }
    }

    /// Input devices, disks and screens can never be disabled here: the user could
    /// lock themselves out of the PC. Unlisted hardware is left to Device Manager.
    fn can_disable(self) -> bool {
        !matches!(
            self,
            Kind::Keyboard | Kind::Mouse | Kind::Disk | Kind::Monitor | Kind::Network | Kind::Other
        )
    }
}

struct Device {
    kind: Kind,
    name: String,
    /// Windows device instance ids; more than one only for merged keyboards, mice and disks.
    ids: Vec<String>,
    /// Device Manager problem code; 0 means it works.
    code: u32,
}

const DISABLED: u32 = 22;

fn problem_text(code: u32) -> String {
    match code {
        1 | 18 | 19 | 28 | 31 | 32 | 37 | 39 | 40 | 41 | 48 | 52 => format!("Driver problem (code {code})"),
        10 => "The device can't start (code 10)".into(),
        12 => "Not enough free resources (code 12)".into(),
        14 | 54 => format!("Restart the PC to finish setup (code {code})"),
        DISABLED => "Disabled".into(),
        24 | 45 => format!("Not connected properly (code {code})"),
        29 => "Turned off in the PC's firmware (code 29)".into(),
        43 => "Stopped after reporting a problem (code 43)".into(),
        _ => format!("Not working (code {code})"),
    }
}

// ---------------------------------------------------------------- loading

fn load_printing() -> Printing {
    parse_printing(&sys::ps(PRINTERS))
}

fn load_devices() -> Vec<Device> {
    parse_devices(&sys::ps(DEVICES))
}

/// Instance id (upper case) → connected right now?
fn load_bluetooth() -> HashMap<String, bool> {
    sys::ps(BLUETOOTH)
        .lines()
        .filter_map(|line| {
            let f: Vec<&str> = line.split('\t').map(str::trim).collect();
            match f[..] {
                ["bt", id, "True"] => Some((id.to_uppercase(), true)),
                ["bt", id, "False"] => Some((id.to_uppercase(), false)),
                _ => None,
            }
        })
        .collect()
}

/// Real printer drivers already on this PC (virtual and class drivers left out).
fn load_drivers() -> Vec<String> {
    let mut list = vec![AUTO_DRIVER.to_string()];
    list.extend(
        sys::ps(DRIVERS)
            .lines()
            .map(str::trim)
            .filter(|d| !d.is_empty() && !d.starts_with("Microsoft ") && !d.starts_with("Send to "))
            .filter(|d| !d.starts_with("Universal Print"))
            .map(str::to_string),
    );
    list
}

fn parse_printing(out: &str) -> Printing {
    let mut spooler = None;
    let mut list = Vec::new();
    for line in out.lines() {
        let f: Vec<&str> = line.split('\t').map(str::trim).collect();
        let at = |i: usize| f.get(i).copied().unwrap_or_default();
        if at(0) == "spl" && !at(1).is_empty() {
            spooler = Some(at(1).to_string());
        }
        if at(0) != "prn" || at(1).is_empty() {
            continue;
        }
        let place = match at(3) {
            "" => String::new(),
            port if ["portprompt:", "nul:"].contains(&port.to_lowercase().as_str()) => "Virtual printer".into(),
            port => format!("Port {port}"),
        };
        // The driver usually repeats the printer's name; only show it when it adds something.
        let driver = if at(2).eq_ignore_ascii_case(at(1)) { "" } else { at(2) };
        let parts: Vec<&str> = [driver, &place].into_iter().filter(|s| !s.is_empty()).collect();
        list.push(Printer {
            name: at(1).to_string(),
            detail: parts.join(" · "),
            default: at(4) == "True",
            offline: at(5) == "True",
            paused: at(6) == "True",
            jobs: at(7).parse().unwrap_or(0),
            trouble: match at(8) {
                "4" => Some("Out of paper"),
                "6" => Some("Out of toner"),
                "7" => Some("Door open"),
                "8" => Some("Paper jam"),
                "10" => Some("Output full"),
                _ => None,
            },
        });
    }
    list.sort_by_key(|p| (!p.default, p.name.to_lowercase()));
    Printing { spooler, printers: list }
}

fn parse_devices(out: &str) -> Vec<Device> {
    let mut list: Vec<Device> = Vec::new();
    for line in out.lines() {
        let f: Vec<&str> = line.split('\t').map(str::trim).collect();
        let at = |i: usize| f.get(i).copied().unwrap_or_default();
        if at(0) != "dev" || at(4).is_empty() {
            continue;
        }
        let code: u32 = at(3).parse().unwrap_or(0);
        let kind = match Kind::new(at(1), at(4)) {
            Some(k) => k,
            // Hardware outside the everyday classes is only interesting when it has a problem.
            None if code != 0 => Kind::Other,
            None => continue,
        };
        let name = if at(2).is_empty() { "Unnamed device" } else { at(2) };
        // One keyboard, mouse or disk often registers several identical entries; show it once.
        let twin = list.iter_mut().find(|d| {
            matches!(kind, Kind::Keyboard | Kind::Mouse | Kind::Disk)
                && d.kind == kind
                && d.name == name
                && d.code == code
        });
        if let Some(d) = twin {
            d.ids.push(at(4).to_string());
        } else {
            list.push(Device { kind, name: name.to_string(), ids: vec![at(4).to_string()], code });
        }
    }
    list.sort_by_key(|d| (d.kind, d.name.to_lowercase()));
    list
}

/// Case-insensitive match; `needle` must already be lower case.
fn matches(needle: &str, fields: [&str; 2]) -> bool {
    fields.iter().any(|f| f.to_lowercase().contains(needle))
}

// ---------------------------------------------------------------- validation

/// Printer names may not contain these characters.
fn printer_name_ok(name: &str) -> bool {
    let name = name.trim();
    !name.is_empty()
        && name.chars().count() <= 200
        && !name.chars().any(|c| c.is_control() || ['\\', ',', '!', '"'].contains(&c))
}

fn host_ok(host: &str) -> bool {
    !host.is_empty()
        && host.len() <= 253
        && host.chars().all(|c| c.is_ascii_alphanumeric() || c == '.' || c == '-')
        && !host.starts_with(['.', '-'])
        && !host.ends_with(['.', '-'])
}

/// `\\server\printer`
fn share_ok(path: &str) -> bool {
    let Some((server, share)) = path.strip_prefix(r"\\").and_then(|r| r.split_once('\\')) else {
        return false;
    };
    host_ok(server) && printer_name_ok(share)
}

// ---------------------------------------------------------------- actions

/// Everything the user can ask for; carried through the confirm dialog where needed.
enum Act {
    SetDefault(String),
    TestPage(String),
    Pause(String),
    Resume(String),
    Queue(String),
    Preferences(String),
    Properties(String),
    BeginRename(String),
    Rename { from: String, to: String },
    AskCancelJobs(String),
    CancelJobs(String),
    AskRemove(String),
    Remove(String),
    AddByIp { host: String, name: String, driver: String },
    AddShared(String),
    AskRestartSpooler,
    RestartSpooler,
    StartSpooler,
    Scan,
    DeviceProperties(String),
    AskDisable { kind: Kind, name: String, id: String },
    Disable { name: String, id: String },
    Enable { name: String, id: String },
}

/// Which list to read again once the running job ends.
#[derive(Clone, Copy, PartialEq)]
enum Affects {
    Printers,
    Devices,
}

/// Run one Win32_Printer method on the printer called `name`.
fn printer_method(name: &str, method: &str) -> String {
    format!(
        "$p = Get-CimInstance Win32_Printer | Where-Object {{ $_.Name -eq '{}' }} | Select-Object -First 1; \
         if (-not $p) {{ throw 'That printer is no longer installed' }}; \
         $r = ($p | Invoke-CimMethod -MethodName {method}).ReturnValue; \
         if ($r -eq 5) {{ throw 'Access is denied' }}; \
         if ($r -ne 0) {{ throw \"Windows reported error $r\" }}",
        sys::psq(name)
    )
}

fn printui(verb: &str, name: &str) {
    sys::spawn("rundll32.exe", &["printui.dll,PrintUIEntry", verb, "/n", name]);
}

fn add_by_ip_script(host: &str, name: &str, driver: &str) -> String {
    let (h, n) = (sys::psq(host), sys::psq(name));
    let check = format!(
        "if (Get-Printer -Name '{n}' -ErrorAction SilentlyContinue) {{ throw 'A printer with that name already exists' }}\n"
    );
    if driver == AUTO_DRIVER {
        // Printers that speak IPP need no vendor driver.
        format!(
            "{check}try {{ Add-Printer -Name '{n}' -IppURL 'ipp://{h}/ipp/print' }} \
             catch {{ Add-Printer -Name '{n}' -IppURL 'http://{h}:631/ipp/print' }}"
        )
    } else {
        format!(
            "{check}$made = $false\n\
             if (-not (Get-PrinterPort -Name '{h}' -ErrorAction SilentlyContinue)) {{ \
             Add-PrinterPort -Name '{h}' -PrinterHostAddress '{h}'; $made = $true }}\n\
             try {{ Add-Printer -Name '{n}' -PortName '{h}' -DriverName '{d}' }} \
             catch {{ $why = $_; if ($made) {{ Remove-PrinterPort -Name '{h}' -ErrorAction SilentlyContinue }}; throw $why }}",
            d = sys::psq(driver)
        )
    }
}

/// The class check repeats the rule in `Kind::can_disable` right before the change is made.
fn disable_script(id: &str) -> String {
    let id = sys::psq(id);
    format!(
        "$d = Get-PnpDevice -InstanceId '{id}'\n\
         if ('Keyboard','Mouse','DiskDrive','Monitor' -contains $d.Class) {{ throw 'This device can not be disabled here' }}\n\
         Disable-PnpDevice -InstanceId '{id}' -Confirm:$false"
    )
}

// ---------------------------------------------------------------- page

#[derive(Default)]
struct AddForm {
    open: bool,
    /// 0 = IP address, 1 = shared printer.
    mode: usize,
    host: String,
    name: String,
    share: String,
    driver: usize,
}

pub struct Page {
    printing: Loader<Printing>,
    devices: Loader<Vec<Device>>,
    bluetooth: Loader<HashMap<String, bool>>,
    /// Loaded the first time the "add" form is opened.
    drivers: Option<Loader<Vec<String>>>,
    filter: String,
    form: AddForm,
    /// (current name, text being typed)
    rename: Option<(String, String)>,
    auto_default: bool,
    job: Job,
    affects: Affects,
    banner: Banner,
    confirm: Confirm<Act>,
}

pub fn new() -> Box<dyn Module> {
    Box::new(Page {
        printing: Loader::new(load_printing),
        devices: Loader::new(load_devices),
        bluetooth: Loader::new(load_bluetooth),
        drivers: None,
        filter: String::new(),
        form: AddForm::default(),
        rename: None,
        auto_default: auto_default(),
        job: Job::default(),
        affects: Affects::Printers,
        banner: Banner::default(),
        confirm: Confirm::default(),
    })
}

/// "Let Windows manage my default printer" (on unless the value is 1).
fn auto_default() -> bool {
    sys::reg_u32(Hive::User, DEFAULT_PRINTER_KEY, "LegacyDefaultPrinterMode") != Some(1)
}

fn printer_row(ui: &mut Ui, printer: &Printer, idle: bool) -> Option<Act> {
    let mut act = None;
    let detail = match printer.jobs {
        0 => printer.detail.clone(),
        1 => format!("{} · 1 document waiting", printer.detail),
        n => format!("{} · {n} documents waiting", printer.detail),
    };
    item_row(ui, icons::PRINTER, &printer.name, &detail, |ui| {
        let p = pal(ui);
        let name = || printer.name.clone();
        let picked = more_menu(ui, idle, |ui| {
            let mut act = None;
            if !printer.default && menu_item(ui, icons::CHECK_CIRCLE, "Set as default", false) {
                act = Some(Act::SetDefault(name()));
            }
            if menu_item(ui, icons::FILE_TEXT, "Print test page", false) {
                act = Some(Act::TestPage(name()));
            }
            if printer.paused {
                if menu_item(ui, icons::PLAY, "Resume printing", false) {
                    act = Some(Act::Resume(name()));
                }
            } else if menu_item(ui, icons::PAUSE, "Pause printing", false) {
                act = Some(Act::Pause(name()));
            }
            ui.separator();
            if menu_item(ui, icons::SLIDERS_HORIZONTAL, "Printing preferences", false) {
                act = Some(Act::Preferences(name()));
            }
            if menu_item(ui, icons::GEAR, "Printer properties", false) {
                act = Some(Act::Properties(name()));
            }
            if menu_item(ui, icons::PENCIL_SIMPLE, "Rename…", false) {
                act = Some(Act::BeginRename(name()));
            }
            ui.separator();
            if printer.jobs > 0 && menu_item(ui, icons::X, "Clear queue…", true) {
                act = Some(Act::AskCancelJobs(name()));
            }
            if menu_item(ui, icons::TRASH, "Remove printer…", true) {
                act = Some(Act::AskRemove(name()));
            }
            act
        });
        if picked.is_some() {
            act = picked;
        }
        if button(ui, "Open queue").clicked() {
            act = Some(Act::Queue(name()));
        }
        if printer.default {
            badge(ui, "Default", p.accent);
        }
        if printer.paused {
            badge(ui, "Paused", p.orange);
        }
        if printer.offline {
            badge(ui, "Offline", p.orange);
        }
        if let Some(t) = printer.trouble {
            badge(ui, t, p.red);
        }
    });
    act
}

/// Row under a printer while it is being renamed.
fn rename_row(ui: &mut Ui, rename: &mut Option<(String, String)>, idle: bool) -> Option<Act> {
    let (from, text) = rename.as_mut()?;
    let ok = printer_name_ok(text) && text.trim() != from;
    let desc = if text.trim().is_empty() || printer_name_ok(text) { "" } else { "Can't contain \\ , ! or quotes" };
    let (mut save, mut cancel) = (false, false);
    row_with(ui, "New name", desc, |ui| {
        cancel = button(ui, "Cancel").clicked();
        save = action_button(ui, ok && idle, "Rename");
        field(ui, text, "Printer name");
    });
    let act = save.then(|| Act::Rename { from: from.clone(), to: text.trim().to_string() });
    if save || cancel {
        *rename = None;
    }
    act
}

fn printer_section(
    ui: &mut Ui,
    printing: Option<&Printing>,
    needle: &str,
    rename: &mut Option<(String, String)>,
    idle: bool,
) -> Option<Act> {
    let mut act = None;
    section(ui, "Printers", |ui| {
        let Some(state) = printing else {
            loading(ui, "Looking for printers…");
            return;
        };
        let list = &state.printers;
        let shown: Vec<&Printer> = list.iter().filter(|p| matches(needle, [&p.name, &p.detail])).collect();
        if list.is_empty() {
            let stopped = state.spooler.as_deref().is_some_and(|s| s != "Running");
            empty_state(
                ui,
                icons::PRINTER,
                if stopped { "The print service is stopped, so printers can't be listed" } else { "No printers installed" },
            );
        } else if shown.is_empty() {
            empty_state(ui, icons::MAGNIFYING_GLASS, "No printers match your search");
        }
        for printer in shown {
            ui.push_id(&printer.name, |ui| {
                if let Some(a) = printer_row(ui, printer, idle) {
                    act = Some(a);
                }
                if rename.as_ref().is_some_and(|(n, _)| *n == printer.name)
                    && let Some(a) = rename_row(ui, rename, idle)
                {
                    act = Some(a);
                }
            });
        }
    });
    act
}

fn device_row(ui: &mut Ui, d: &Device, bluetooth: Option<&HashMap<String, bool>>, idle: bool) -> Option<Act> {
    let mut act = None;
    let id = d.ids.first().cloned().unwrap_or_default();
    let connected = (d.kind == Kind::BluetoothDevice)
        .then(|| bluetooth.and_then(|b| b.get(&id.to_uppercase()).copied()))
        .flatten();
    let mut detail = d.kind.label().to_string();
    if d.ids.len() > 1 {
        detail += &format!(" · {} entries", d.ids.len());
    }
    if d.code != 0 {
        detail += &format!(" · {}", problem_text(d.code));
    } else if connected == Some(false) {
        detail += " · not connected";
    }
    item_row(ui, d.kind.icon(), &d.name, &detail, |ui| {
        let p = pal(ui);
        let picked = more_menu(ui, idle, |ui| {
            let mut act = None;
            if menu_item(ui, icons::GEAR, "Properties", false) {
                act = Some(Act::DeviceProperties(id.clone()));
            }
            if d.code != DISABLED && d.kind.can_disable() {
                ui.separator();
                if menu_item(ui, icons::POWER, &with_shield("Disable…"), true) {
                    act = Some(Act::AskDisable { kind: d.kind, name: d.name.clone(), id: id.clone() });
                }
            }
            act
        });
        if picked.is_some() {
            act = picked;
        }
        if d.code == DISABLED {
            if action_button(ui, idle, "Enable") {
                act = Some(Act::Enable { name: d.name.clone(), id: id.clone() });
            }
            admin_badge(ui);
        } else if d.code != 0 {
            badge(ui, "Needs attention", p.red);
        }
        if connected == Some(true) {
            badge(ui, "Connected", p.green);
        }
    });
    act
}

fn device_sections(
    ui: &mut Ui,
    devices: Option<&Vec<Device>>,
    bluetooth: Option<&HashMap<String, bool>>,
    needle: &str,
    idle: bool,
) -> Option<Act> {
    let mut act = None;
    let shown: Vec<&Device> =
        devices.into_iter().flatten().filter(|d| matches(needle, [&d.name, d.kind.label()])).collect();
    let (bad, good): (Vec<&Device>, Vec<&Device>) = shown.into_iter().partition(|d| d.code != 0);
    let rows = |ui: &mut Ui, list: &[&Device], act: &mut Option<Act>| {
        for d in list {
            ui.push_id(d.ids.first(), |ui| {
                if let Some(a) = device_row(ui, d, bluetooth, idle) {
                    *act = Some(a);
                }
            });
        }
    };

    if !bad.is_empty() {
        section(ui, "Devices that need attention", |ui| rows(ui, &bad, &mut act));
    }
    section(ui, "Devices", |ui| {
        let Some(list) = devices else {
            loading(ui, "Looking for connected devices…");
            return;
        };
        if list.is_empty() {
            empty_state(ui, icons::DEVICES, "No devices found");
        } else if good.is_empty() {
            empty_state(ui, icons::MAGNIFYING_GLASS, "No devices match your search");
        }
        rows(ui, &good, &mut act);
    });
    act
}

impl Page {
    fn start(&mut self, affects: Affects, label: &str, f: impl FnOnce() -> Result<String, String> + Send + 'static) {
        if self.job.start(label, f) {
            self.affects = affects;
        }
    }

    fn reload_devices(&mut self) {
        self.devices.reload(load_devices);
        self.bluetooth.reload(load_bluetooth);
    }

    fn perform(&mut self, act: Act) {
        use Affects::{Devices, Printers};
        match act {
            // Windows' own windows
            Act::Queue(n) => printui("/o", &n),
            Act::Preferences(n) => printui("/e", &n),
            Act::Properties(n) => printui("/p", &n),
            Act::DeviceProperties(id) => {
                sys::spawn("rundll32.exe", &["devmgr.dll,DeviceProperties_RunDLL", "/DeviceID", &id]);
            }

            // Questions first
            Act::BeginRename(n) => self.rename = Some((n.clone(), n)),
            Act::AskRemove(n) => self.confirm.ask(
                "Remove this printer?",
                &format!("“{n}” will be removed from this PC. To print to it again you have to add it again."),
                "Remove",
                true,
                Act::Remove(n),
            ),
            Act::AskCancelJobs(n) => self.confirm.ask(
                "Clear the print queue?",
                &format!("Every document waiting for “{n}” will be deleted without being printed."),
                "Clear queue",
                true,
                Act::CancelJobs(n),
            ),
            Act::AskRestartSpooler => self.confirm.ask(
                "Restart the print service?",
                "Printing on this PC stops for a few seconds. A document that is printing right now may have to be printed again.",
                "Restart",
                false,
                Act::RestartSpooler,
            ),
            Act::AskDisable { kind, name, id } => {
                if !kind.can_disable() {
                    self.banner.err("This device can't be disabled here");
                    return;
                }
                let extra = match kind {
                    Kind::BluetoothAdapter => " All Bluetooth devices disconnect, including a Bluetooth mouse or keyboard.",
                    Kind::BluetoothDevice => " If it is your mouse or keyboard, you won't be able to use it.",
                    _ => " Apps won't be able to use it.",
                };
                self.confirm.ask(
                    "Disable this device?",
                    &format!("“{name}” will stop working.{extra} It stays off until you enable it here again."),
                    "Disable",
                    true,
                    Act::Disable { name, id },
                );
            }

            // Changes
            Act::SetDefault(n) => {
                // Choosing a default yourself only sticks when Windows stops picking one.
                let script = format!(
                    "{}; Set-ItemProperty -Path 'HKCU:\\{DEFAULT_PRINTER_KEY}' -Name LegacyDefaultPrinterMode -Value 1 -Type DWord",
                    printer_method(&n, "SetDefaultPrinter")
                );
                self.start(Printers, "Changing the default printer…", move || {
                    sys::ps_result(&script).map(|_| format!("“{n}” is now your default printer"))
                });
            }
            Act::TestPage(n) => self.start(Printers, "Sending a test page…", move || {
                user_then_admin(&printer_method(&n, "PrintTestPage")).map(|_| format!("Test page sent to “{n}”"))
            }),
            Act::Pause(n) => self.start(Printers, "Pausing the printer…", move || {
                user_then_admin(&printer_method(&n, "Pause")).map(|_| format!("“{n}” is paused"))
            }),
            Act::Resume(n) => self.start(Printers, "Resuming the printer…", move || {
                user_then_admin(&printer_method(&n, "Resume")).map(|_| format!("“{n}” is printing again"))
            }),
            Act::CancelJobs(n) => self.start(Printers, "Clearing the queue…", move || {
                user_then_admin(&printer_method(&n, "CancelAllJobs")).map(|_| "The queue was cleared".into())
            }),
            Act::Rename { from, to } => self.start(Printers, "Renaming the printer…", move || {
                user_then_admin(&format!(
                    "Rename-Printer -Name '{}' -NewName '{}'",
                    sys::psq(&from),
                    sys::psq(&to)
                ))
                .map(|_| format!("The printer is now called “{to}”"))
            }),
            Act::Remove(n) => self.start(Printers, "Removing the printer…", move || {
                user_then_admin(&format!("Remove-Printer -Name '{}'", sys::psq(&n)))
                    .map(|_| format!("“{n}” was removed"))
            }),
            Act::AddByIp { host, name, driver } => self.start(Printers, "Adding the printer…", move || {
                sys::ps_elevated(&add_by_ip_script(&host, &name, &driver)).map(|_| format!("“{name}” was added"))
            }),
            // Shared printers belong to the signed-in user, so an administrator can't add them for you.
            Act::AddShared(path) => self.start(Printers, "Connecting to the printer…", move || {
                sys::ps_result(&format!("Add-Printer -ConnectionName '{}'", sys::psq(&path)))
                    .map(|_| format!("“{path}” was added"))
            }),
            Act::RestartSpooler => self.start(Printers, "Restarting the print service…", || {
                sys::ps_elevated("Restart-Service -Name Spooler -Force").map(|_| "The print service was restarted".into())
            }),
            Act::StartSpooler => self.start(Printers, "Starting the print service…", || {
                sys::ps_elevated("Start-Service -Name Spooler").map(|_| "The print service is running".into())
            }),
            Act::Scan => self.start(Devices, "Looking for new hardware…", || {
                sys::ps_elevated("$o = pnputil.exe /scan-devices; if ($LASTEXITCODE -ne 0) { throw ($o -join ' ') }")
                    .map(|_| "Finished looking for new hardware".into())
            }),
            Act::Disable { name, id } => self.start(Devices, "Disabling the device…", move || {
                sys::ps_elevated(&disable_script(&id)).map(|_| format!("“{name}” is disabled"))
            }),
            Act::Enable { name, id } => self.start(Devices, "Enabling the device…", move || {
                sys::ps_elevated(&format!("Enable-PnpDevice -InstanceId '{}' -Confirm:$false", sys::psq(&id)))
                    .map(|_| format!("“{name}” is enabled"))
            }),
        }
    }

    fn top_card(&mut self, ui: &mut Ui, idle: bool) -> Option<Act> {
        let mut act = None;
        let refreshing = self.printing.is_loading() || self.devices.is_loading();
        let mut refresh = false;
        section(ui, "", |ui| {
            ui.add_space(7.0);
            search_field(ui, &mut self.filter, "Search printers and devices");
            ui.add_space(7.0);
            row_with(ui, "Plugged something in?", "", |ui| {
                if refreshing {
                    let color = pal(ui).text2;
                    ui.colored_label(color, "Checking…");
                    ui.spinner();
                } else {
                    refresh = button(ui, "Refresh").clicked();
                }
                if action_button(ui, idle, "Scan for hardware changes") {
                    act = Some(Act::Scan);
                }
                admin_badge(ui);
            });
        });
        if refresh {
            self.printing.reload(load_printing);
            self.reload_devices();
        }
        act
    }

    fn printing_options(&mut self, ui: &mut Ui, idle: bool) -> Option<Act> {
        let mut act = None;
        let spooler = self.printing.get(ui).and_then(|s| s.spooler.clone());
        section(ui, "Printing", |ui| {
            if toggle_row(
                ui,
                "Let Windows manage my default printer",
                "The default becomes the printer you used last at your current location",
                &mut self.auto_default,
            ) {
                let mode = u32::from(!self.auto_default);
                if !sys::reg_set_u32(Hive::User, DEFAULT_PRINTER_KEY, "LegacyDefaultPrinterMode", mode) {
                    self.banner.err("Windows didn't accept that change");
                }
                self.auto_default = auto_default();
            }
            row_with(ui, "Print service", "Restart it when documents get stuck in the queue", |ui| {
                let p = pal(ui);
                match spooler.as_deref() {
                    None => badge(ui, "Checking…", p.text2),
                    Some("Running") => {
                        if action_button(ui, idle, "Restart") {
                            act = Some(Act::AskRestartSpooler);
                        }
                        admin_badge(ui);
                        badge(ui, "Running", p.green);
                    }
                    Some(_) => {
                        if action_button(ui, idle, "Start") {
                            act = Some(Act::StartSpooler);
                        }
                        admin_badge(ui);
                        badge(ui, "Stopped", p.red);
                    }
                }
            });
        });
        act
    }

    fn add_printer(&mut self, ui: &mut Ui, idle: bool) -> Option<Act> {
        let mut act = None;
        let form = &mut self.form;
        let drivers = &mut self.drivers;
        section(ui, "Add a printer", |ui| {
            if nav_row(ui, icons::PLUS, "Add a printer with Windows", "Finds printers on the network and by cable") {
                sys::spawn("rundll32.exe", &["printui.dll,PrintUIEntry", "/il"]);
            }
            let mut toggled = false;
            row_with(ui, "Add by address", "When you know the printer's IP address or network path", |ui| {
                toggled = button(ui, if form.open { "Close" } else { "Enter address…" }).clicked();
            });
            if toggled {
                form.open = !form.open;
            }
            if !form.open {
                return;
            }
            row_with(ui, "Type", "", |ui| {
                segmented(ui, &mut form.mode, &["IP address", "Shared printer"]);
            });
            if form.mode == 1 {
                field_row(ui, "Network path", r"For example \\server\printer", &mut form.share, r"\\server\printer");
                let path = form.share.trim().to_string();
                row_with(ui, "", "", |ui| {
                    if action_button(ui, idle && share_ok(&path), "Add printer") {
                        act = Some(Act::AddShared(path));
                    }
                });
                return;
            }
            field_row(ui, "IP address or host name", "", &mut form.host, "10.0.0.20");
            field_row(ui, "Printer name", "The name you'll see when printing", &mut form.name, "Office printer");
            let drivers = drivers.get_or_insert_with(|| Loader::new(load_drivers));
            let Some(names) = drivers.get(ui) else {
                loading(ui, "Reading installed printer drivers…");
                return;
            };
            let options: Vec<&str> = names.iter().map(String::as_str).collect();
            dropdown_row(
                ui,
                "Driver",
                "Automatic suits most modern network printers",
                &mut form.driver,
                &options,
            );
            let (host, name) = (form.host.trim().to_string(), form.name.trim().to_string());
            let driver = names.get(form.driver).cloned().unwrap_or_else(|| AUTO_DRIVER.into());
            let problem = if !host.is_empty() && !host_ok(&host) {
                "That address doesn't look right"
            } else if !name.is_empty() && !printer_name_ok(&name) {
                "The name can't contain \\ , ! or quotes"
            } else {
                ""
            };
            row_with(ui, problem, "", |ui| {
                if action_button(ui, idle && host_ok(&host) && printer_name_ok(&name), "Add printer") {
                    act = Some(Act::AddByIp { host, name, driver });
                }
                admin_badge(ui);
            });
        });
        act
    }
}

impl Module for Page {
    fn ui(&mut self, ui: &mut Ui) {
        if self.banner.track(ui, &mut self.job).is_some() {
            // Read again even after an error: part of the change may have gone through.
            match self.affects {
                Affects::Printers => {
                    self.printing.reload(load_printing);
                    self.auto_default = auto_default();
                }
                Affects::Devices => self.reload_devices(),
            }
        }
        let idle = !self.job.busy();
        let mut act = self.confirm.show(ui);

        act = self.top_card(ui, idle).or(act);
        let needle = self.filter.trim().to_lowercase();
        act = printer_section(ui, self.printing.get(ui), &needle, &mut self.rename, idle).or(act);
        if needle.is_empty() {
            act = self.printing_options(ui, idle).or(act);
            act = self.add_printer(ui, idle).or(act);
        }
        act = device_sections(ui, self.devices.get(ui), self.bluetooth.get(ui), &needle, idle).or(act);
        hint(ui, "Keyboards, mice, screens and disks can't be disabled here, so you can't lock yourself out.");

        if let Some(act) = act {
            self.perform(act);
        }

        section(ui, "Related settings", |ui| {
            if nav_row(ui, icons::PRINTER, "Printers & scanners", "Windows settings for each printer and scanner") {
                sys::open("ms-settings:printers");
            }
            if nav_row(ui, icons::BLUETOOTH, "Bluetooth & devices", "Pair and manage wireless devices") {
                sys::open("ms-settings:bluetooth");
            }
            if nav_row(ui, icons::CPU, "Device Manager", "View and update hardware drivers") {
                sys::open("devmgmt.msc");
            }
            if nav_row(ui, icons::DEVICES, "Devices and Printers", "Opens the classic Windows view") {
                sys::control("Microsoft.DevicesAndPrinters");
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validates_input() {
        assert!(host_ok("10.100.6.136") && host_ok("print-01.corp.local"));
        assert!(!host_ok("") && !host_ok("a b") && !host_ok("a';x") && !host_ok("-a"));
        assert!(share_ok(r"\\srv\HP Laser") && !share_ok(r"\\srv") && !share_ok("srv\\x") && !share_ok(r"\\srv\a\b"));
        assert!(printer_name_ok("Bob's printer") && !printer_name_ok(" ") && !printer_name_ok("a,b"));
    }

    #[test]
    fn quotes_names_in_scripts() {
        assert!(printer_method("Bob's", "Pause").contains("-eq 'Bob''s'"));
        assert!(disable_script("A'B").contains("-InstanceId 'A''B'"));
    }

    /// Read-only: PowerShell parses every script without running it.
    #[test]
    #[ignore = "starts PowerShell"]
    fn scripts_are_valid_powershell() {
        for script in [
            mark_denied(&printer_method("Bob's", "Pause")),
            add_by_ip_script("10.0.0.1", "Bob's", AUTO_DRIVER),
            add_by_ip_script("10.0.0.1", "Bob's", "O'Driver"),
            disable_script("A'B"),
        ] {
            let check = format!("[void][scriptblock]::Create('{}'); 'ok'", sys::psq(&script));
            assert_eq!(sys::ps_result(&check).as_deref(), Ok("ok"), "{script}");
        }
        // The wrapper passes ordinary errors through and recognises missing rights.
        assert_eq!(sys::ps_result(&mark_denied("throw 'Paper jam'")), Err("Paper jam".into()));
        let denied = "throw (New-Object UnauthorizedAccessException)";
        assert_eq!(sys::ps_result(&mark_denied(denied)), Err(DENIED.into()));
    }

    #[test]
    fn never_disables_input_devices() {
        for class in ["Keyboard", "Mouse", "DiskDrive", "Monitor"] {
            assert!(!Kind::new(class, "X").unwrap().can_disable());
        }
    }
}
