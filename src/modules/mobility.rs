//! Windows Mobility Center: a hub of quick controls. The tiles at the top (brightness,
//! volume, battery and plan, projection, presentation, screen) act right away; the
//! sections below show display and wireless details.

use std::ffi::c_void;
use std::time::Duration;

use eframe::egui::{Align, Color32, CornerRadius, Frame, Layout, Margin, RichText, Slider, Stroke, Ui, vec2};

use crate::modules::{Module, power};
use crate::sys::{self, Job, Loader};
use crate::theme::semibold;
use crate::ui_kit::*;

/// One `key<TAB>field<TAB>…` line per fact. Raw CIM classes are used instead of the
/// `Get-NetAdapter` cmdlets because loading that module can take many seconds.
const SCRIPT: &str = "$t=[string][char]9;$net='root/StandardCimv2';\
    $b=Get-CimInstance -Namespace root/WMI WmiMonitorBrightness|Select-Object -First 1;\
    if($b){'brightness',$b.CurrentBrightness -join $t};\
    powercfg /list|ForEach-Object{'plan',$_ -join $t};\
    $n=@(Get-CimInstance -Namespace $net MSFT_NetConnectionProfile);\
    Get-CimInstance -Namespace $net MSFT_NetAdapter -Filter 'NdisPhysicalMedium=9 AND Hidden=FALSE'|ForEach-Object{\
      $a=$_;$m=@($n|Where-Object InterfaceIndex -eq $a.InterfaceIndex)[0].Name;\
      'wifi',$a.Name,$a.InterfaceDescription,$a.InterfaceOperationalStatus,$a.InterfaceAdminStatus,$m -join $t};\
    Add-Type -AssemblyName System.Runtime.WindowsRuntime;\
    $k=[Windows.Devices.Radios.Radio,Windows.System.Devices,ContentType=WindowsRuntime];\
    $as=[System.WindowsRuntimeSystemExtensions].GetMethods()|Where-Object{$_.Name -eq 'AsTask' -and \
      $_.GetParameters().Count -eq 1 -and $_.GetParameters()[0].ParameterType.Name -eq 'IAsyncOperation`1'}|Select-Object -First 1;\
    $r=$as.MakeGenericMethod([Collections.Generic.IReadOnlyList[Windows.Devices.Radios.Radio]]).Invoke($null,@($k::GetRadiosAsync()));\
    if($r.Wait(4000)){$r.Result|ForEach-Object{'radio',$_.Kind,$_.State -join $t}}";

/// Core Audio through COM: volume and mute of the default playback device.
const AUDIO_TYPES: &str = r#"
Add-Type -TypeDefinition @'
using System;
using System.Runtime.InteropServices;
[ComImport, Guid("BCDE0395-E52F-467C-8E3D-C4579291692E")] class RcpEnumerator { }
[ComImport, Guid("A95664D2-9614-4F35-A746-DE8DB63617E6"), InterfaceType(ComInterfaceType.InterfaceIsIUnknown)]
interface IRcpEnumerator {
  [PreserveSig] int EnumAudioEndpoints(int flow, int mask, IntPtr devices);
  [PreserveSig] int GetDefaultAudioEndpoint(int flow, int role, out IRcpDevice device);
}
[ComImport, Guid("D666063F-1587-4E43-81F1-B948E807363F"), InterfaceType(ComInterfaceType.InterfaceIsIUnknown)]
interface IRcpDevice {
  [PreserveSig] int Activate(ref Guid iid, int context, IntPtr args, [MarshalAs(UnmanagedType.IUnknown)] out object o);
  [PreserveSig] int OpenPropertyStore(int access, IntPtr store);
  [PreserveSig] int GetId([MarshalAs(UnmanagedType.LPWStr)] out string id);
}
[ComImport, Guid("5CDF2C82-841E-4546-9722-0CF74078229A"), InterfaceType(ComInterfaceType.InterfaceIsIUnknown)]
interface IRcpVolume {
  void RegisterControlChangeNotify();
  void UnregisterControlChangeNotify();
  void GetChannelCount();
  void SetMasterVolumeLevel();
  [PreserveSig] int SetMasterVolumeLevelScalar(float level, IntPtr context);
  void GetMasterVolumeLevel();
  [PreserveSig] int GetMasterVolumeLevelScalar(out float level);
  void SetChannelVolumeLevel();
  void SetChannelVolumeLevelScalar();
  void GetChannelVolumeLevel();
  void GetChannelVolumeLevelScalar();
  [PreserveSig] int SetMute([MarshalAs(UnmanagedType.Bool)] bool mute, IntPtr context);
  [PreserveSig] int GetMute([MarshalAs(UnmanagedType.Bool)] out bool mute);
}
public static class RcpAudio {
  static void Ok(int hr) { Marshal.ThrowExceptionForHR(hr); }
  static IRcpDevice Device() {
    IRcpDevice d; Ok(((IRcpEnumerator)new RcpEnumerator()).GetDefaultAudioEndpoint(0, 1, out d)); return d;
  }
  static IRcpVolume Volume() {
    Guid iid = typeof(IRcpVolume).GUID; object o;
    Ok(Device().Activate(ref iid, 23, IntPtr.Zero, out o)); return (IRcpVolume)o;
  }
  public static string Id() { string id; Ok(Device().GetId(out id)); return id; }
  public static float Level() { float v; Ok(Volume().GetMasterVolumeLevelScalar(out v)); return v; }
  public static bool Muted() { bool m; Ok(Volume().GetMute(out m)); return m; }
  public static void SetLevel(float v) { Ok(Volume().SetMasterVolumeLevelScalar(v, IntPtr.Zero)); }
  public static void SetMuted(bool m) { Ok(Volume().SetMute(m, IntPtr.Zero)); }
}
'@
"#;

/// Prints `level<TAB>muted<TAB>device name`.
const AUDIO_READ: &str = r"
$key = 'HKLM:\SOFTWARE\Microsoft\Windows\CurrentVersion\MMDevices\Audio\Render\' + [RcpAudio]::Id().Split('.')[-1] + '\Properties'
$name = (Get-ItemProperty -LiteralPath $key -ErrorAction SilentlyContinue).'{a45c254e-df1c-4efd-8020-67d146a850e0},2'
[Math]::Round([RcpAudio]::Level() * 100), [int][RcpAudio]::Muted(), $name -join [char]9
";

/// Same order as the options Windows shows for Win+P.
const PROJECTION: [&str; 4] = ["PC screen only", "Duplicate", "Extend", "Second screen only"];

// ---------------------------------------------------------------- data

struct Display {
    main: bool,
    adapter: String,
    width: u32,
    height: u32,
    refresh: u32,
    /// Quarter turns clockwise from landscape.
    orientation: u32,
}

#[derive(PartialEq)]
enum WifiState {
    Up,
    Down,
    Disabled,
}

struct Wifi {
    name: String,
    description: String,
    network: String,
    state: WifiState,
}

#[derive(Default)]
struct Info {
    /// 0–100; `None` when the display does not support software brightness.
    brightness: Option<f32>,
    plans: Vec<power::Plan>,
    wifi: Vec<Wifi>,
    wifi_radio: Option<bool>,
    bluetooth_radio: Option<bool>,
}

/// Facts that come straight from the Windows API, so they load at once.
struct Screens {
    displays: Vec<Display>,
    /// Index into `PROJECTION`.
    projection: Option<usize>,
    has_presentation: bool,
    presenting: bool,
}

struct Audio {
    level: f32,
    muted: bool,
    device: String,
}

fn load() -> Info {
    parse(&sys::ps(SCRIPT))
}

fn load_screens() -> Screens {
    Screens {
        displays: read_displays(),
        projection: read_projection(),
        has_presentation: presentation_exe().exists(),
        presenting: is_presenting(),
    }
}

fn parse(out: &str) -> Info {
    let mut info = Info::default();
    for line in out.lines() {
        let f: Vec<&str> = line.split('\t').map(str::trim).collect();
        let at = |i: usize| f.get(i).copied().unwrap_or_default();
        match at(0) {
            "brightness" => info.brightness = at(1).parse().ok(),
            "plan" => info.plans.extend(power::parse_plan(at(1))),
            "wifi" => info.wifi.push(Wifi {
                name: if at(1).is_empty() { "Wi-Fi".into() } else { at(1).to_string() },
                description: at(2).to_string(),
                network: at(5).to_string(),
                state: match (at(3), at(4)) {
                    ("1", _) => WifiState::Up,
                    (_, "2") => WifiState::Disabled,
                    _ => WifiState::Down,
                },
            }),
            "radio" => {
                let on = Some(at(2) == "On");
                match at(1) {
                    "WiFi" => info.wifi_radio = on,
                    "Bluetooth" => info.bluetooth_radio = on,
                    _ => {}
                }
            }
            _ => {}
        }
    }
    info
}

/// Run `action` (may be empty) against the default playback device, then read it back.
fn audio(action: &str) -> Result<Audio, String> {
    let out = sys::ps_result(&format!("{AUDIO_TYPES}{action}{AUDIO_READ}"))?;
    parse_audio(&out).ok_or_else(|| "Windows did not report the volume".into())
}

/// Compiling the helper needs a temporary file, which can fail for a moment on a busy PC.
fn load_audio() -> Result<Audio, String> {
    audio("").or_else(|_| audio(""))
}

fn parse_audio(out: &str) -> Option<Audio> {
    let mut f = out.trim().split('\t');
    Some(Audio {
        level: f.next()?.trim().parse::<f32>().ok()?.clamp(0.0, 100.0),
        muted: f.next()?.trim() == "1",
        device: f.next().unwrap_or_default().trim().to_string(),
    })
}

fn set_brightness(percent: u8) -> Result<f32, String> {
    let out = sys::ps_result(&format!(
        "$m=@(Get-CimInstance -Namespace root/WMI WmiMonitorBrightnessMethods);\
         if(-not $m.Count){{throw 'This display has no software brightness control'}};\
         $m|Invoke-CimMethod -MethodName WmiSetBrightness -Arguments @{{Timeout=1;Brightness={percent}}}|Out-Null;\
         Start-Sleep -Milliseconds 400;\
         (Get-CimInstance -Namespace root/WMI WmiMonitorBrightness|Select-Object -First 1).CurrentBrightness"
    ))?;
    out.trim().parse().map_err(|_| "Windows did not report the brightness".to_string())
}

// ---------------------------------------------------------------- Windows calls

#[repr(C)]
#[derive(Default)]
struct PowerStatus {
    ac_line: u8,
    battery_flag: u8,
    percent: u8,
    saver_on: u8,
    seconds_left: u32,
    full_seconds: u32,
}

/// DISPLAY_DEVICEW
#[repr(C)]
struct DisplayDevice {
    size: u32,
    name: [u16; 32],
    description: [u16; 128],
    flags: u32,
    id: [u16; 128],
    key: [u16; 128],
}

/// DEVMODEW, display variant
#[repr(C)]
struct DevMode {
    device: [u16; 32],
    spec_version: u16,
    driver_version: u16,
    size: u16,
    driver_extra: u16,
    fields: u32,
    position: [i32; 2],
    orientation: u32,
    fixed_output: u32,
    printer: [i16; 5],
    form: [u16; 32],
    log_pixels: u16,
    bits_per_pixel: u32,
    width: u32,
    height: u32,
    display_flags: u32,
    frequency: u32,
    reserved: [u32; 8],
}

const _: () = assert!(size_of::<DisplayDevice>() == 840 && size_of::<DevMode>() == 220);

#[link(name = "user32")]
unsafe extern "system" {
    fn LockWorkStation() -> i32;
    fn EnumDisplayDevicesW(device: *const u16, index: u32, out: *mut DisplayDevice, flags: u32) -> i32;
    fn EnumDisplaySettingsW(device: *const u16, mode: u32, out: *mut DevMode) -> i32;
    fn GetDisplayConfigBufferSizes(flags: u32, paths: *mut u32, modes: *mut u32) -> i32;
    fn QueryDisplayConfig(
        flags: u32,
        path_count: *mut u32,
        paths: *mut c_void,
        mode_count: *mut u32,
        modes: *mut c_void,
        topology: *mut u32,
    ) -> i32;
    fn SetDisplayConfig(
        path_count: u32,
        paths: *const c_void,
        mode_count: u32,
        modes: *const c_void,
        flags: u32,
    ) -> i32;
}

#[link(name = "kernel32")]
unsafe extern "system" {
    fn GetSystemPowerStatus(out: *mut PowerStatus) -> i32;
}

#[link(name = "shell32")]
unsafe extern "system" {
    fn SHQueryUserNotificationState(state: *mut i32) -> i32;
}

struct Battery {
    percent: u32,
    plugged_in: bool,
    charging: bool,
    minutes_left: Option<u32>,
    saver_on: bool,
}

/// Instant, so the page can call it every frame and always be current.
fn read_battery() -> Option<Battery> {
    let mut s = PowerStatus::default();
    // SAFETY: `s` is a valid SYSTEM_POWER_STATUS to write into.
    let ok = unsafe { GetSystemPowerStatus(&mut s) } != 0;
    // 128 = no battery, 255 = unknown
    if !ok || s.battery_flag == 255 || s.battery_flag & 128 != 0 || s.percent > 100 {
        return None;
    }
    Some(Battery {
        percent: s.percent.into(),
        plugged_in: s.ac_line == 1,
        charging: s.battery_flag & 8 != 0,
        minutes_left: Some(s.seconds_left / 60).filter(|m| s.seconds_left != u32::MAX && *m > 0),
        saver_on: s.saver_on == 1,
    })
}

fn read_displays() -> Vec<Display> {
    const ATTACHED: u32 = 1;
    const PRIMARY: u32 = 4;
    const CURRENT_MODE: u32 = u32::MAX;
    let mut list = Vec::new();
    for index in 0..32 {
        // SAFETY: plain integers and arrays; all zeroes is a valid value.
        let mut device: DisplayDevice = unsafe { std::mem::zeroed() };
        device.size = size_of::<DisplayDevice>() as u32;
        // SAFETY: `device` is writable and its size field is set.
        if unsafe { EnumDisplayDevicesW(std::ptr::null(), index, &mut device, 0) } == 0 {
            break;
        }
        if device.flags & ATTACHED == 0 {
            continue;
        }
        // SAFETY: plain integers and arrays; all zeroes is a valid value.
        let mut mode: DevMode = unsafe { std::mem::zeroed() };
        mode.size = size_of::<DevMode>() as u16;
        // SAFETY: the name is NUL-terminated by Windows and `mode` has its size set.
        if unsafe { EnumDisplaySettingsW(device.name.as_ptr(), CURRENT_MODE, &mut mode) } == 0 {
            continue;
        }
        let len = device.description.iter().position(|c| *c == 0).unwrap_or(128);
        list.push(Display {
            main: device.flags & PRIMARY != 0,
            adapter: String::from_utf16_lossy(&device.description[..len]),
            width: mode.width,
            height: mode.height,
            refresh: mode.frequency,
            orientation: mode.orientation,
        });
    }
    list.sort_by_key(|d| !d.main);
    list
}

/// Current projection mode as an index into `PROJECTION`.
fn read_projection() -> Option<usize> {
    const DATABASE_CURRENT: u32 = 4;
    let (mut paths, mut modes, mut topology) = (0u32, 0u32, 0u32);
    // SAFETY: both counters are valid for writing.
    if unsafe { GetDisplayConfigBufferSizes(DATABASE_CURRENT, &mut paths, &mut modes) } != 0 {
        return None;
    }
    // A path is 72 bytes and a mode 64; u64 gives the alignment they need.
    let mut path_buf = vec![0u64; paths as usize * 9];
    let mut mode_buf = vec![0u64; modes as usize * 8];
    // SAFETY: the buffers hold as many elements as the counters say.
    let status = unsafe {
        QueryDisplayConfig(
            DATABASE_CURRENT,
            &mut paths,
            path_buf.as_mut_ptr().cast(),
            &mut modes,
            mode_buf.as_mut_ptr().cast(),
            &mut topology,
        )
    };
    if status != 0 {
        return None;
    }
    [1, 2, 4, 8].iter().position(|t| *t == topology)
}

/// The call behind Win+P. DisplaySwitch.exe is avoided because its command line changed
/// between Windows 11 releases and it never reports failure.
fn set_projection(index: usize) -> Result<String, String> {
    const SDC_APPLY: u32 = 0x80;
    // SAFETY: with a topology flag, Windows expects no arrays (null, zero length).
    let status = unsafe {
        SetDisplayConfig(0, std::ptr::null(), 0, std::ptr::null(), SDC_APPLY | (1 << index))
    };
    if status != 0 {
        return Err(format!(
            "Windows couldn't switch to “{}”. Check that a second display is connected.",
            PROJECTION[index]
        ));
    }
    std::thread::sleep(Duration::from_millis(1500));
    match read_projection() {
        Some(now) if now != index => Err(format!("Windows stayed on “{}”", PROJECTION[now])),
        _ => Ok(format!("Projection: {}", PROJECTION[index])),
    }
}

fn presentation_exe() -> std::path::PathBuf {
    let windir = std::env::var("WINDIR").unwrap_or_else(|_| "C:\\Windows".into());
    std::path::Path::new(&windir).join("System32").join("PresentationSettings.exe")
}

fn is_presenting() -> bool {
    const PRESENTATION_MODE: i32 = 4;
    let mut state = 0;
    // SAFETY: `state` is valid for writing.
    let status = unsafe { SHQueryUserNotificationState(&mut state) };
    status == 0 && state == PRESENTATION_MODE
}

fn set_presenting(on: bool) -> Result<String, String> {
    let exe = presentation_exe();
    sys::spawn(&exe.display().to_string(), &[if on { "/start" } else { "/stop" }]);
    for _ in 0..24 {
        std::thread::sleep(Duration::from_millis(250));
        if is_presenting() == on {
            return Ok(format!("Presentation mode is {}", if on { "on" } else { "off" }));
        }
    }
    Err("Windows didn't change presentation mode. Try Presentation settings below.".into())
}

// ---------------------------------------------------------------- page

enum Action {
    Project(usize),
    ScreenOff,
}

/// Result of a slider or mute change, applied without a banner so the page doesn't jump.
enum Quick {
    Brightness(f32),
    Audio(Audio),
}

pub struct Page {
    info: Loader<Info>,
    screens: Loader<Screens>,
    /// Separate because compiling the audio helper takes a moment. The error says why it's unavailable.
    audio: Loader<Result<Audio, String>>,
    job: Job,
    banner: Banner,
    confirm: Confirm<Action>,
    /// The slider change being applied, and the newest values waiting for their turn.
    quick: Option<Loader<Result<Quick, String>>>,
    want_brightness: Option<u8>,
    want_volume: Option<u8>,
    want_mute: Option<bool>,
    dragging: bool,
    had_focus: bool,
}

pub fn new() -> Box<dyn Module> {
    Box::new(Page {
        info: Loader::new(load),
        screens: Loader::new(load_screens),
        audio: Loader::new(load_audio),
        job: Job::default(),
        banner: Banner::default(),
        confirm: Confirm::default(),
        quick: None,
        want_brightness: None,
        want_volume: None,
        want_mute: None,
        dragging: false,
        had_focus: true,
    })
}

impl Page {
    fn reload(&mut self) {
        self.info.reload(load);
        self.screens.reload(load_screens);
        self.audio.reload(load_audio);
    }

    /// Apply finished slider changes, then start the next one. Only the latest value of
    /// each control is kept, so quick drags don't pile up.
    fn pump_quick(&mut self, ui: &Ui) {
        if let Some(result) = self.quick.as_mut().and_then(|q| {
            q.get(ui)?;
            // Loader only lends its value; swap in the parts we need.
            q.get_mut(ui).map(|r| std::mem::replace(r, Err(String::new())))
        }) {
            self.quick = None;
            match result {
                Ok(_) if self.dragging => {}
                Ok(Quick::Brightness(now)) if self.want_brightness.is_none() => {
                    if let Some(v) = self.info.get_mut(ui).and_then(|i| i.brightness.as_mut()) {
                        *v = now;
                    }
                }
                Ok(Quick::Audio(now)) if self.want_volume.is_none() && self.want_mute.is_none() => {
                    if let Some(a) = self.audio.get_mut(ui) {
                        *a = Ok(now);
                    }
                }
                Ok(_) => {}
                Err(e) => {
                    self.banner.err(e);
                    self.reload();
                }
            }
        }
        if self.quick.is_some() {
            return;
        }
        if let Some(n) = self.want_brightness.take() {
            self.quick = Some(Loader::new(move || set_brightness(n).map(Quick::Brightness)));
        } else if self.want_volume.is_some() || self.want_mute.is_some() {
            let mut action = String::new();
            if let Some(n) = self.want_volume.take() {
                action += &format!("[RcpAudio]::SetLevel({:.2})\n", f32::from(n) / 100.0);
            }
            if let Some(mute) = self.want_mute.take() {
                action += &format!("[RcpAudio]::SetMuted(${mute})\n");
            }
            self.quick = Some(Loader::new(move || audio(&action).map(Quick::Audio)));
        }
    }

    fn confirmed(&mut self, action: Action) {
        match action {
            Action::Project(index) => {
                self.job
                    .start(&format!("Switching to {}…", PROJECTION[index]), move || set_projection(index));
            }
            Action::ScreenOff => {
                self.job.start("Turning the display off…", || {
                    power::turn_off_display().map(|()| "Display turned off".into())
                });
            }
        }
    }

    fn brightness_tile(&mut self, ui: &mut Ui) {
        let Some(info) = self.info.get_mut(ui) else {
            return loading_tile(ui, icons::SUN, "Brightness");
        };
        let color = pal(ui).orange;
        let Some(value) = &mut info.brightness else {
            tile(ui, icons::SUN, color, "Brightness", "Not available on this display", |_| {}, |ui| {
                if button(ui, "Display settings").clicked() {
                    sys::open("ms-settings:display");
                }
            });
            return;
        };
        let text = format!("{}%", value.round());
        tile(ui, icons::SUN, color, "Brightness", &text, |_| {}, |ui| {
            if let Some(n) = level_slider(ui, value, &mut self.dragging) {
                self.want_brightness = Some(n);
            }
        });
    }

    fn volume_tile(&mut self, ui: &mut Ui) {
        let Some(audio) = self.audio.get_mut(ui) else {
            return loading_tile(ui, icons::SPEAKER_HIGH, "Volume");
        };
        let color = pal(ui).red;
        let audio = match audio {
            Ok(audio) => audio,
            Err(reason) => {
                // 0x80070490 (element not found): Windows has no default playback device,
                // e.g. the headphones disconnected and the speakers are disabled.
                let no_device = reason.contains("80070490");
                let text = if no_device {
                    "No output device connected".to_string()
                } else {
                    format!("Not available. {reason}")
                };
                let mut retry = false;
                tile(ui, icons::SPEAKER_X, color, "Volume", &text, |_| {}, |ui| {
                    if no_device {
                        if button(ui, "Sound devices").clicked() {
                            sys::open("mmsys.cpl");
                        }
                    } else if button(ui, "Open volume mixer").clicked() {
                        sys::open("sndvol.exe");
                    }
                    retry = button(ui, "Try again").clicked();
                });
                if retry && !self.audio.is_loading() {
                    self.audio.reload(load_audio);
                }
                return;
            }
        };
        let icon = match audio.level as u32 {
            _ if audio.muted => icons::SPEAKER_X,
            0 => icons::SPEAKER_NONE,
            1..=49 => icons::SPEAKER_LOW,
            _ => icons::SPEAKER_HIGH,
        };
        let mut text = if audio.muted { "Muted".into() } else { format!("{}%", audio.level.round()) };
        if !audio.device.is_empty() {
            text += &format!(" · {}", audio.device);
        }
        let mut toggle_mute = false;
        tile(
            ui,
            icon,
            color,
            "Volume",
            &text,
            |ui| toggle_mute = button(ui, if audio.muted { "Unmute" } else { "Mute" }).clicked(),
            |ui| {
                if let Some(n) = level_slider(ui, &mut audio.level, &mut self.dragging) {
                    self.want_volume = Some(n);
                }
            },
        );
        if toggle_mute {
            audio.muted = !audio.muted;
            self.want_mute = Some(audio.muted);
        }
    }

    fn power_tile(&mut self, ui: &mut Ui, battery: Option<&Battery>) {
        let p = pal(ui);
        let (icon, title, text) = match battery {
            Some(b) => (battery_icon(b), format!("Battery {}%", b.percent), battery_detail(b)),
            None => (icons::PLUG, "Power".to_string(), "Running on mains power".into()),
        };
        let color = match battery {
            Some(b) if !b.plugged_in && b.percent <= 10 => p.red,
            Some(b) if !b.plugged_in && b.percent <= 20 => p.orange,
            _ => p.green,
        };
        let busy = self.job.busy();
        let plans = self.info.get(ui).map(|i| &i.plans);
        let mut chosen = None;
        tile(ui, icon, color, &title, &text, |_| {}, |ui| {
            let Some(plans) = plans else {
                ui.spinner();
                return;
            };
            ui.label(RichText::new("Power plan").size(13.0).color(p.text2));
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                ui.add_enabled_ui(!busy, |ui| {
                    ui.spacing_mut().combo_width = 170.0;
                    let names: Vec<&str> = plans.iter().map(|p| p.name.as_str()).collect();
                    let mut selected = plans.iter().position(|p| p.active).unwrap_or(usize::MAX);
                    if dropdown(ui, "plan", &mut selected, &names) {
                        chosen = plans.get(selected).map(|p| (p.guid.clone(), p.name.clone()));
                    }
                });
            });
        });
        if let Some((guid, name)) = chosen {
            self.job.start(&format!("Switching to {name}…"), move || {
                power::set_active(&guid).map(|()| format!("{name} is now active"))
            });
        }
    }

    fn projection_tile(&mut self, ui: &mut Ui) {
        let p = pal(ui);
        let busy = self.job.busy();
        let Some(screens) = self.screens.get(ui) else {
            return loading_tile(ui, icons::PROJECTOR_SCREEN, "External display");
        };
        let text = match screens.displays.len() {
            _ if screens.projection == Some(1) => "Same picture on every display".to_string(),
            0 => "No display information".into(),
            1 => "1 display in use".into(),
            n => format!("{n} displays in use"),
        };
        let mut selected = screens.projection.unwrap_or(usize::MAX);
        let mut changed = false;
        tile(ui, icons::PROJECTOR_SCREEN, p.accent, "External display", &text, |_| {}, |ui| {
            ui.label(RichText::new("Projection").size(13.0).color(p.text2));
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                ui.add_enabled_ui(!busy, |ui| {
                    ui.spacing_mut().combo_width = 170.0;
                    changed = dropdown(ui, "projection", &mut selected, &PROJECTION);
                });
            });
        });
        if changed && selected < PROJECTION.len() {
            let what = match selected {
                0 => "Every external display will go dark and windows move to this PC's own screen. If the lid is closed, open it first.",
                1 => "All screens will show the same picture.",
                2 => "The desktop will spread across all screens.",
                _ => "This PC's own screen will go dark and only the external display stays on.",
            };
            self.confirm.ask(
                &format!("Switch to “{}”?", PROJECTION[selected]),
                &format!("{what} Screens may go black for a few seconds. Press Windows+P to switch back at any time."),
                "Switch",
                false,
                Action::Project(selected),
            );
        }
    }

    fn presentation_tile(&mut self, ui: &mut Ui) {
        let p = pal(ui);
        let busy = self.job.busy();
        let Some(screens) = self.screens.get(ui) else {
            return loading_tile(ui, icons::PRESENTATION, "Presentation");
        };
        if !screens.has_presentation {
            tile(ui, icons::PRESENTATION, p.text3, "Presentation", "Not included in this edition of Windows", |_| {}, |ui| {
                if button(ui, "Notification settings").clicked() {
                    sys::open("ms-settings:notifications");
                }
            });
            return;
        }
        let mut on = screens.presenting;
        let mut changed = false;
        let text = if on { "On" } else { "Off" };
        tile(
            ui,
            icons::PRESENTATION,
            p.orange,
            "Presentation",
            text,
            |ui| {
                ui.add_enabled_ui(!busy, |ui| changed = toggle(ui, &mut on).changed());
            },
            |ui| {
                ui.label(RichText::new("Stays awake and hides notifications").size(13.0).color(p.text2));
            },
        );
        if changed {
            let label = if on { "Starting presentation mode…" } else { "Ending presentation mode…" };
            self.job.start(label, move || set_presenting(on));
        }
    }

    fn screen_tile(&mut self, ui: &mut Ui) {
        let p = pal(ui);
        let busy = self.job.busy();
        let (mut off, mut lock) = (false, false);
        tile(ui, icons::LOCK_SIMPLE, p.accent, "Step away", "Lock this PC or rest the screen", |_| {}, |ui| {
            lock = primary_button(ui, "Lock now").clicked();
            ui.add_enabled_ui(!busy, |ui| off = button(ui, "Turn off display").clicked());
        });
        if lock {
            // SAFETY: takes no arguments; asks Windows to show the lock screen.
            if unsafe { LockWorkStation() } == 0 {
                self.banner.err("Windows didn't lock this PC. Press Windows+L instead.");
            }
        }
        if off {
            self.confirm.ask(
                "Turn the display off now?",
                "All screens go dark until you move the mouse or press a key. Some laptops also go to sleep.",
                "Turn off",
                false,
                Action::ScreenOff,
            );
        }
    }
}

// ---------------------------------------------------------------- drawing

fn battery_icon(b: &Battery) -> &'static str {
    match b.percent {
        _ if b.charging => icons::BATTERY_CHARGING,
        90.. => icons::BATTERY_FULL,
        60..=89 => icons::BATTERY_HIGH,
        35..=59 => icons::BATTERY_MEDIUM,
        10..=34 => icons::BATTERY_LOW,
        _ => icons::BATTERY_WARNING,
    }
}

fn battery_detail(b: &Battery) -> String {
    if b.charging {
        return "Plugged in and charging".into();
    }
    if b.plugged_in {
        return if b.percent >= 95 { "Plugged in, fully charged" } else { "Plugged in, not charging" }.into();
    }
    match b.minutes_left {
        Some(m) if m >= 60 => format!("About {} h {} min left", m / 60, m % 60),
        Some(m) => format!("About {m} min left"),
        None => "Running on battery".into(),
    }
}

/// One Mobility Center tile: icon, title and state on top, the control underneath.
fn tile(
    ui: &mut Ui,
    icon: &str,
    color: Color32,
    title: &str,
    text: &str,
    right: impl FnOnce(&mut Ui),
    body: impl FnOnce(&mut Ui),
) {
    let p = pal(ui);
    let border = if p.dark { p.separator } else { Color32::from_black_alpha(14) };
    Frame::new()
        .fill(p.card)
        .corner_radius(CornerRadius::same(10))
        .stroke(Stroke::new(1.0, border))
        .inner_margin(Margin::symmetric(14, 11))
        .show(ui, |ui| {
            let width = ui.available_width();
            ui.set_width(width);
            ui.spacing_mut().item_spacing = vec2(8.0, 0.0);
            ui.allocate_ui_with_layout(vec2(width, 36.0), Layout::right_to_left(Align::Center), |ui| {
                ui.set_min_height(36.0);
                right(ui);
                ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                    icon_tile(ui, icon, color, 32.0);
                    ui.vertical(|ui| {
                        ui.spacing_mut().item_spacing.y = 1.0;
                        ui.label(RichText::new(title).font(semibold(14.0)).color(p.text));
                        ui.add(
                            eframe::egui::Label::new(RichText::new(text).size(12.0).color(p.text2)).truncate(),
                        );
                    });
                });
            });
            ui.add_space(8.0);
            ui.allocate_ui_with_layout(vec2(width, 30.0), Layout::left_to_right(Align::Center), |ui| {
                ui.set_min_size(vec2(width, 30.0));
                body(ui);
            });
        });
}

fn loading_tile(ui: &mut Ui, icon: &str, title: &str) {
    let color = pal(ui).text3;
    tile(ui, icon, color, title, "Reading…", |_| {}, |ui| {
        ui.spinner();
    });
}

/// Full-width 0–100 slider. Returns the value to apply once the user lets go
/// (or right away for arrow keys and clicks on the track).
fn level_slider(ui: &mut Ui, value: &mut f32, dragging: &mut bool) -> Option<u8> {
    ui.spacing_mut().slider_width = ui.available_width() - 2.0;
    let resp = ui.add(Slider::new(value, 0.0..=100.0).show_value(false).trailing_fill(true));
    *dragging |= resp.dragged();
    (resp.drag_stopped() || (resp.changed() && !resp.dragged())).then(|| value.round().clamp(0.0, 100.0) as u8)
}

fn display_section(ui: &mut Ui, displays: &[Display]) {
    let scale = ui.ctx().native_pixels_per_point();
    section(ui, "Displays", |ui| {
        for (i, d) in displays.iter().enumerate() {
            let name = if d.main { "Main display".into() } else { format!("Display {}", i + 1) };
            let turn = match d.orientation {
                0 => "Landscape",
                1 => "Portrait",
                2 => "Landscape (flipped)",
                _ => "Portrait (flipped)",
            };
            item_row(ui, icons::MONITOR, &name, &format!("{turn} · {}", d.adapter), |ui| {
                let p = pal(ui);
                // 0 and 1 mean "the hardware's default rate".
                let rate = if d.refresh > 1 { format!(" · {} Hz", d.refresh) } else { String::new() };
                ui.colored_label(p.text2, format!("{} × {}{rate}", d.width, d.height));
            });
        }
        if let Some(scale) = scale {
            row(ui, "Scale of the display showing this window", &format!("{}%", (scale * 100.0).round()));
        }
        if nav_row(ui, icons::DEVICE_ROTATE, "Resolution, scale and orientation", "Opens display settings") {
            sys::open("ms-settings:display");
        }
        if nav_row(ui, icons::MOON_STARS, "Night light", "Warmer colours to help you sleep") {
            sys::open("ms-settings:nightlight");
        }
    });
}

fn wireless_section(ui: &mut Ui, info: &Info) {
    section(ui, "Wireless", |ui| {
        let p = pal(ui);
        if info.wifi.is_empty() {
            row(ui, "Wi-Fi", "No Wi-Fi adapter found");
        }
        for w in &info.wifi {
            let (icon, text, color) = match w.state {
                _ if info.wifi_radio == Some(false) => (icons::WIFI_SLASH, "Off", p.text2),
                WifiState::Disabled => (icons::WIFI_SLASH, "Turned off", p.text2),
                WifiState::Up => (icons::WIFI_HIGH, "Connected", p.green),
                WifiState::Down => (icons::WIFI_SLASH, "Not connected", p.orange),
            };
            let detail = if w.state == WifiState::Up && !w.network.is_empty() {
                format!("Connected to {}", w.network)
            } else {
                w.description.clone()
            };
            item_row(ui, icon, &w.name, &detail, |ui| {
                if button(ui, "Turn on or off…").clicked() {
                    sys::open("ms-settings:network-wifi");
                }
                badge(ui, text, color);
            });
        }
        match info.bluetooth_radio {
            None => row(ui, "Bluetooth", "No Bluetooth adapter found"),
            Some(on) => {
                let (icon, text, color) = if on {
                    (icons::BLUETOOTH, "On", p.green)
                } else {
                    (icons::BLUETOOTH_SLASH, "Off", p.text2)
                };
                item_row(ui, icon, "Bluetooth", "Headphones, mice and other nearby devices", |ui| {
                    if button(ui, "Turn on or off…").clicked() {
                        sys::open("ms-settings:bluetooth");
                    }
                    badge(ui, text, color);
                });
            }
        }
        if nav_row(ui, icons::AIRPLANE_TILT, "Airplane mode", "Turns all wireless connections off at once") {
            sys::open("ms-settings:network-airplanemode");
        }
    });
}

fn saver_section(ui: &mut Ui, battery: &Battery) {
    section(ui, "Battery saver", |ui| {
        let p = pal(ui);
        let desc = "Limits background activity to make the charge last longer";
        item_row(ui, icons::LEAF, "Battery saver", desc, |ui| {
            if button(ui, "Turn on or off…").clicked() {
                sys::open("ms-settings:batterysaver");
            }
            let (text, color) = if battery.saver_on { ("On", p.green) } else { ("Off", p.text2) };
            badge(ui, text, color);
        });
    });
}

impl Module for Page {
    fn ui(&mut self, ui: &mut Ui) {
        if self.banner.track(ui, &mut self.job).is_some() {
            self.info.reload(load);
            self.screens.reload(load_screens);
        }
        // Pick up changes made with the keyboard or in a Windows dialog.
        let focus = ui.input(|i| i.focused);
        if focus
            && !self.had_focus
            && !self.job.busy()
            && self.quick.is_none()
            && !self.info.is_loading()
            && !self.audio.is_loading()
        {
            self.reload();
        }
        self.had_focus = focus;
        self.pump_quick(ui);
        if let Some(action) = self.confirm.show(ui) {
            self.confirmed(action);
        }

        let battery = read_battery();
        ui.ctx().request_repaint_after(Duration::from_secs(10));

        self.dragging = false;
        ui.add_space(4.0);
        ui.scope(|ui| {
            ui.spacing_mut().item_spacing = vec2(12.0, 0.0);
            ui.columns(2, |cols| {
                self.brightness_tile(&mut cols[0]);
                self.volume_tile(&mut cols[1]);
            });
            ui.add_space(12.0);
            ui.columns(2, |cols| {
                self.power_tile(&mut cols[0], battery.as_ref());
                self.projection_tile(&mut cols[1]);
            });
            ui.add_space(12.0);
            ui.columns(2, |cols| {
                self.presentation_tile(&mut cols[0]);
                self.screen_tile(&mut cols[1]);
            });
        });
        ui.add_space(6.0);

        if let Some(screens) = self.screens.get(ui) {
            display_section(ui, &screens.displays);
        }
        if let Some(info) = self.info.get(ui) {
            wireless_section(ui, info);
        }
        if let Some(battery) = &battery {
            saver_section(ui, battery);
        }

        section(ui, "Related settings", |ui| {
            if nav_row(ui, icons::LAPTOP, "Open Windows Mobility Center", "The classic window with all mobility tiles") {
                sys::open("mblctr.exe");
            }
            if nav_row(ui, icons::SPEAKER_HIGH, "Volume mixer", "Set the volume of each app") {
                sys::open("sndvol.exe");
            }
            if self.screens.get(ui).is_some_and(|s| s.has_presentation)
                && nav_row(ui, icons::PRESENTATION, "Presentation settings", "Volume, background and screen saver while presenting")
            {
                sys::open("PresentationSettings.exe");
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_script_output() {
        let info = parse(
            "brightness\t61\n\
             plan\tPower Scheme GUID: 381b4222-f694-41f0-9685-ff5bb260df2e  (Balanced) *\n\
             wifi\tWi-Fi\tIntel(R) Wi-Fi 7\t1\t1\tHome\n\
             radio\tBluetooth\tOn\nradio\tWiFi\tOff",
        );
        assert_eq!(info.brightness, Some(61.0));
        assert!(info.plans[0].active);
        assert_eq!(info.wifi[0].network, "Home");
        assert_eq!((info.bluetooth_radio, info.wifi_radio), (Some(true), Some(false)));
    }

    #[test]
    fn parses_audio_line() {
        let a = parse_audio("38\t0\tHeadphones\r\n").unwrap();
        assert!(a.level == 38.0 && !a.muted && a.device == "Headphones");
        assert!(parse_audio("").is_none());
    }

    /// Read-only: talks to the real PC. Run with `--ignored --nocapture`.
    #[test]
    #[ignore]
    fn reads_this_pc() {
        let d: Vec<_> = read_displays().iter().map(|d| (d.width, d.height, d.refresh, d.orientation)).collect();
        println!("{d:?} projection {:?} presenting {}", read_projection(), is_presenting());
        println!("audio {:?}", audio("").map(|a| (a.level, a.muted, a.device)));
    }
}
