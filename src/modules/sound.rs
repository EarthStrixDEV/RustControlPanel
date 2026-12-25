//! Sound — volume, default devices and the sound scheme.
//!
//! Endpoint names come from the registry (instant). Volume, mute, defaults and the exact
//! device states come from Core Audio through a small C# helper that PowerShell compiles
//! on the fly; it takes a second or two, so it always runs in the background. Without it
//! the page falls back to a read-only device list.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use eframe::egui::{self, RichText, Ui};
use winreg::RegKey;
use winreg::enums::HKEY_CURRENT_USER;

use super::devices::{menu_item, more_menu, with_shield};
use crate::modules::Module;
use crate::sys::{self, Hive, Job, Loader};
use crate::ui_kit::*;

const AUDIO: &str = r"SOFTWARE\Microsoft\Windows\CurrentVersion\MMDevices\Audio";
const PROP_NAME: &str = "{a45c254e-df1c-4efd-8020-67d146a850e0},2";
const PROP_ADAPTER: &str = "{b3f8fa53-0004-438e-9003-51a46e139bfc},6";
const SCHEMES: &str = r"AppEvents\Schemes";
const TEST_SOUND: &str = r"%SystemRoot%\Media\Windows Notify System Generic.wav";

/// Playback and recording; the numbers are Core Audio's `EDataFlow` values.
const PLAYBACK: usize = 0;
const RECORDING: usize = 1;

/// Defines `[Rcp.A]` with the few Core Audio calls this page needs (C# 5, .NET Framework).
const HELPER: &str = r#"
$src=@'
using System;
using System.Runtime.InteropServices;
namespace Rcp {
[Guid("0BD7A1BE-7A1A-44DB-8397-CC5392387B5E"), InterfaceType(ComInterfaceType.InterfaceIsIUnknown)]
interface IDevColl { [PreserveSig] int GetCount(out uint n); [PreserveSig] int Item(uint i, out IDev d); }
[Guid("D666063F-1587-4E43-81F1-B948E807363F"), InterfaceType(ComInterfaceType.InterfaceIsIUnknown)]
interface IDev {
  [PreserveSig] int Activate(ref Guid iid, int ctx, IntPtr p, [MarshalAs(UnmanagedType.IUnknown)] out object o);
  [PreserveSig] int OpenPropertyStore(int mode, out IntPtr store);
  [PreserveSig] int GetId([MarshalAs(UnmanagedType.LPWStr)] out string id);
  [PreserveSig] int GetState(out int state);
}
[Guid("A95664D2-9614-4F35-A746-DE8DB63617E6"), InterfaceType(ComInterfaceType.InterfaceIsIUnknown)]
interface IDevEnum {
  [PreserveSig] int EnumAudioEndpoints(int flow, int mask, out IDevColl c);
  [PreserveSig] int GetDefaultAudioEndpoint(int flow, int role, out IDev d);
  [PreserveSig] int GetDevice([MarshalAs(UnmanagedType.LPWStr)] string id, out IDev d);
}
[ComImport, Guid("BCDE0395-E52F-467C-8E3D-C4579291692E")] class DevEnumCo {}
[Guid("5CDF2C82-841E-4546-9722-0CF74078229A"), InterfaceType(ComInterfaceType.InterfaceIsIUnknown)]
interface IVol {
  [PreserveSig] int RegisterControlChangeNotify(IntPtr p);
  [PreserveSig] int UnregisterControlChangeNotify(IntPtr p);
  [PreserveSig] int GetChannelCount(out uint n);
  [PreserveSig] int SetMasterVolumeLevel(float db, IntPtr ctx);
  [PreserveSig] int SetMasterVolumeLevelScalar(float v, IntPtr ctx);
  [PreserveSig] int GetMasterVolumeLevel(out float db);
  [PreserveSig] int GetMasterVolumeLevelScalar(out float v);
  [PreserveSig] int SetChannelVolumeLevel(uint n, float db, IntPtr ctx);
  [PreserveSig] int SetChannelVolumeLevelScalar(uint n, float v, IntPtr ctx);
  [PreserveSig] int GetChannelVolumeLevel(uint n, out float db);
  [PreserveSig] int GetChannelVolumeLevelScalar(uint n, out float v);
  [PreserveSig] int SetMute([MarshalAs(UnmanagedType.Bool)] bool m, IntPtr ctx);
  [PreserveSig] int GetMute([MarshalAs(UnmanagedType.Bool)] out bool m);
}
[Guid("F8679F50-850A-41CF-9C72-430F290290C8"), InterfaceType(ComInterfaceType.InterfaceIsIUnknown)]
interface IPolicy {
  [PreserveSig] int GetMixFormat(IntPtr a, IntPtr b);
  [PreserveSig] int GetDeviceFormat(IntPtr a, int b, IntPtr c);
  [PreserveSig] int ResetDeviceFormat(IntPtr a);
  [PreserveSig] int SetDeviceFormat(IntPtr a, IntPtr b, IntPtr c);
  [PreserveSig] int GetProcessingPeriod(IntPtr a, int b, IntPtr c, IntPtr d);
  [PreserveSig] int SetProcessingPeriod(IntPtr a, IntPtr b);
  [PreserveSig] int GetShareMode(IntPtr a, IntPtr b);
  [PreserveSig] int SetShareMode(IntPtr a, IntPtr b);
  [PreserveSig] int GetPropertyValue(IntPtr a, IntPtr b, IntPtr c);
  [PreserveSig] int SetPropertyValue(IntPtr a, IntPtr b, IntPtr c);
  [PreserveSig] int SetDefaultEndpoint([MarshalAs(UnmanagedType.LPWStr)] string id, int role);
  [PreserveSig] int SetEndpointVisibility([MarshalAs(UnmanagedType.LPWStr)] string id, int visible);
}
[ComImport, Guid("870AF99C-171D-4F9E-AF0D-E63DF40C2BC9")] class PolicyCo {}
public static class A {
  static IDevEnum En() { return (IDevEnum)(object)new DevEnumCo(); }
  static IPolicy Po() { return (IPolicy)(object)new PolicyCo(); }
  static void Ck(int hr) { if (hr < 0) Marshal.ThrowExceptionForHR(hr); }
  static IVol Vol(int flow) {
    IDev d; Ck(En().GetDefaultAudioEndpoint(flow, 0, out d));
    Guid g = typeof(IVol).GUID; object o; Ck(d.Activate(ref g, 23, IntPtr.Zero, out o));
    return (IVol)o;
  }
  static string Def(int flow, int role) {
    IDev d; if (En().GetDefaultAudioEndpoint(flow, role, out d) < 0) return "";
    string id; Ck(d.GetId(out id)); return id;
  }
  static int StateOf(string id) { IDev d; Ck(En().GetDevice(id, out d)); int s; Ck(d.GetState(out s)); return s; }
  public static void SetVol(int flow, int percent) { Ck(Vol(flow).SetMasterVolumeLevelScalar(percent / 100f, IntPtr.Zero)); }
  public static void SetMute(int flow, bool on) { Ck(Vol(flow).SetMute(on, IntPtr.Zero)); }
  public static void SetDefault(string id, bool callsOnly) {
    if (!callsOnly) { Ck(Po().SetDefaultEndpoint(id, 0)); Ck(Po().SetDefaultEndpoint(id, 1)); }
    Ck(Po().SetDefaultEndpoint(id, 2));
  }
  public static void Enable(string id, bool on) {
    Ck(Po().SetEndpointVisibility(id, on ? 1 : 0));
    for (int i = 0; i < 20; i++) {
      if ((StateOf(id) != 2) == on) return;
      System.Threading.Thread.Sleep(100);
    }
    throw new Exception("Windows did not change the device");
  }
  public static void Print() {
    for (int f = 0; f < 2; f++) {
      string level = "", mute = "";
      try {
        IVol v = Vol(f); float x; bool m;
        Ck(v.GetMasterVolumeLevelScalar(out x)); Ck(v.GetMute(out m));
        level = ((int)Math.Round(x * 100)).ToString(); mute = m ? "1" : "0";
      } catch (Exception) { }
      Console.WriteLine("vol\t" + f + "\t" + level + "\t" + mute + "\t" + Def(f, 0) + "\t" + Def(f, 2));
      IDevColl c; Ck(En().EnumAudioEndpoints(f, 15, out c)); uint n; Ck(c.GetCount(out n));
      for (uint i = 0; i < n; i++) {
        IDev d; Ck(c.Item(i, out d)); string id; int s; Ck(d.GetId(out id)); Ck(d.GetState(out s));
        Console.WriteLine("dev\t" + id + "\t" + s);
      }
    }
  }
}
}
'@
Add-Type -TypeDefinition $src
"#;

/// Safe wrappers around two small Windows calls.
pub(super) mod win {
    use std::ffi::c_void;
    use std::ptr::{null, null_mut};

    #[link(name = "shlwapi")]
    unsafe extern "system" {
        fn SHLoadIndirectString(src: *const u16, out: *mut u16, len: u32, r: *mut *mut c_void) -> i32;
    }
    #[link(name = "winmm")]
    unsafe extern "system" {
        fn PlaySoundW(name: *const u16, module: *const c_void, flags: u32) -> i32;
    }
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn ExpandEnvironmentStringsW(src: *const u16, out: *mut u16, len: u32) -> u32;
    }

    /// SND_ASYNC | SND_NODEFAULT | SND_FILENAME
    const PLAY_FILE: u32 = 0x1 | 0x2 | 0x2_0000;

    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain([0]).collect()
    }

    fn text(buf: &[u16]) -> String {
        String::from_utf16_lossy(&buf[..buf.iter().position(|c| *c == 0).unwrap_or(buf.len())])
    }

    /// Resolve "@file.dll,-123" to the text Windows shows for it.
    pub fn indirect_string(source: &str) -> Option<String> {
        if !source.starts_with('@') {
            return None;
        }
        let mut buf = [0u16; 260];
        // SAFETY: both strings are valid for the call and `buf` holds the length passed.
        let hr = unsafe {
            SHLoadIndirectString(wide(source).as_ptr(), buf.as_mut_ptr(), buf.len() as u32, null_mut())
        };
        (hr >= 0).then(|| text(&buf)).filter(|s| !s.is_empty())
    }

    /// Replace %VARIABLES% in a path.
    pub fn expand(path: &str) -> String {
        let mut buf = [0u16; 1024];
        // SAFETY: the source is NUL-terminated and `buf` holds the length passed.
        let n = unsafe { ExpandEnvironmentStringsW(wide(path).as_ptr(), buf.as_mut_ptr(), buf.len() as u32) };
        if n == 0 || n as usize > buf.len() { path.to_string() } else { text(&buf) }
    }

    /// Play a .wav on the default device without waiting for it to end.
    pub fn play(path: &str) -> bool {
        // SAFETY: the name is NUL-terminated; Windows copies it before returning.
        unsafe { PlaySoundW(wide(&expand(path)).as_ptr(), null(), PLAY_FILE) != 0 }
    }
}

// ---------------------------------------------------------------- model

/// Declared in the order the list is sorted.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum State {
    Active,
    Unplugged,
    Disabled,
}

impl State {
    /// Documented `DEVICE_STATE_*` values; "not present" (4) is not listed on the page.
    fn new(value: u32) -> Option<Self> {
        match value {
            1 => Some(State::Active),
            2 => Some(State::Disabled),
            8 => Some(State::Unplugged),
            _ => None,
        }
    }
}

struct Endpoint {
    /// Core Audio id, lower case: "{0.0.0.00000000}.{guid}".
    id: String,
    state: State,
    name: String,
    adapter: String,
}

struct Level {
    percent: u32,
    muted: bool,
}

/// What Core Audio reports; arrays are indexed by `PLAYBACK` / `RECORDING`.
#[derive(Default)]
struct Audio {
    level: [Option<Level>; 2],
    default: [String; 2],
    calls: [String; 2],
    states: HashMap<String, u32>,
}

struct Card {
    name: String,
    maker: String,
    working: bool,
}

struct SoundEvent {
    key: &'static str,
    label: String,
    /// Path as stored; empty = silent.
    file: String,
}

struct Sounds {
    /// Raw id of the active scheme.
    scheme: String,
    /// (id, name)
    schemes: Vec<(String, String)>,
    events: Vec<SoundEvent>,
    /// Paths of the sounds that come with Windows.
    files: Vec<String>,
}

/// The sounds people actually notice; the rest stays in the classic dialog.
const EVENTS: &[(&str, &str)] = &[
    ("Notification.Default", "Notification"),
    ("Notification.Mail", "New mail"),
    ("SystemAsterisk", "Information message"),
    ("SystemExclamation", "Warning message"),
    ("SystemHand", "Error message"),
    ("WindowsUAC", "Administrator prompt"),
    ("DeviceConnect", "Device connected"),
    ("DeviceDisconnect", "Device disconnected"),
    ("LowBatteryAlarm", "Low battery"),
];

/// Devices of one kind, ready-to-use ones first. Devices Windows merely remembers
/// (state "not present") are left out, as in the classic dialog.
fn endpoints(flow: usize, audio: Option<&Audio>) -> Vec<Endpoint> {
    let kind = if flow == PLAYBACK { "Render" } else { "Capture" };
    let root = format!(r"{AUDIO}\{kind}");
    let mut list: Vec<Endpoint> = sys::reg_subkeys(Hive::Machine, &root)
        .iter()
        .filter_map(|guid| {
            let key = format!(r"{root}\{guid}");
            let id = format!("{{0.0.{flow}.00000000}}.{}", guid.to_lowercase());
            let state = match audio {
                // Core Audio also hides duplicates, such as the hands-free half of a headset.
                Some(a) => State::new(*a.states.get(&id)?)?,
                None => {
                    let raw = sys::reg_u32(Hive::Machine, &key, "DeviceState")?;
                    // This flag marks a device the user disabled.
                    if raw & 0x1000_0000 != 0 { State::Disabled } else { State::new(raw & 0xF)? }
                }
            };
            let props = format!(r"{key}\Properties");
            let text = |name: &str| {
                sys::reg_string(Hive::Machine, &props, name)
                    .map(|s| s.trim().to_string())
                    .unwrap_or_default()
            };
            let (mut name, mut adapter) = (text(PROP_NAME), text(PROP_ADAPTER));
            if name.is_empty() {
                name = std::mem::take(&mut adapter);
            }
            if name.is_empty() {
                name = "Unknown device".into();
            }
            Some(Endpoint { id, state, name, adapter })
        })
        .collect();
    list.sort_by(|a, b| (a.state, &a.name, &a.adapter).cmp(&(b.state, &b.name, &b.adapter)));
    list
}

fn parse_audio(out: &str) -> Option<Audio> {
    let mut audio = Audio::default();
    let mut seen = false;
    for line in out.lines() {
        let f: Vec<&str> = line.split('\t').map(str::trim).collect();
        match f[..] {
            ["vol", flow, percent, muted, default, calls] => {
                let i = usize::from(flow == "1");
                seen = true;
                audio.level[i] = percent.parse().ok().map(|percent| Level { percent, muted: muted == "1" });
                audio.default[i] = default.to_lowercase();
                audio.calls[i] = calls.to_lowercase();
            }
            ["dev", id, state] => {
                audio.states.insert(id.to_lowercase(), state.parse().unwrap_or(0));
            }
            _ => {}
        }
    }
    seen.then_some(audio)
}

/// `None` when the helper can't run on this PC.
fn load_audio() -> Option<Audio> {
    parse_audio(&sys::ps(&format!("{HELPER}[Rcp.A]::Print()")))
}

fn load_sounds() -> Sounds {
    let scheme = sys::reg_string(Hive::User, SCHEMES, "").unwrap_or_default();
    let mut schemes: Vec<(String, String)> = sys::reg_subkeys(Hive::User, &format!(r"{SCHEMES}\Names"))
        .into_iter()
        .filter(|id| id != ".Current" && id != ".Modified")
        .map(|id| {
            let raw = sys::reg_string(Hive::User, &format!(r"{SCHEMES}\Names\{id}"), "").unwrap_or_default();
            let name = win::indirect_string(&raw)
                // A leftover "@file,-id" is a pointer to a translated string, not a readable name.
                .or_else(|| Some(raw).filter(|n| !n.is_empty() && !n.starts_with('@')))
                .unwrap_or_else(|| match id.as_str() {
                    ".Default" => "Windows Default".into(),
                    ".None" => "No Sounds".into(),
                    _ => id.clone(),
                });
            (id, name)
        })
        .collect();
    schemes.sort_by_key(|(id, name)| (id != ".Default", id != ".None", name.to_lowercase()));

    let events = EVENTS
        .iter()
        .filter_map(|&(key, label)| {
            let path = format!(r"{SCHEMES}\Apps\.Default\{key}\.Current");
            let file = sys::reg_string(Hive::User, &path, "")?;
            Some(SoundEvent { key, label: label.into(), file })
        })
        .collect();

    let mut files: Vec<String> = std::fs::read_dir(win::expand(r"%SystemRoot%\Media"))
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.path().display().to_string())
        .filter(|p| p.to_lowercase().ends_with(".wav"))
        .collect();
    files.sort_by_key(|f| f.to_lowercase());
    Sounds { scheme, schemes, events, files }
}

fn load_cards() -> Vec<Card> {
    sys::ps("Get-CimInstance Win32_SoundDevice | ForEach-Object { \"$($_.Name)`t$($_.Manufacturer)`t$($_.Status)\" }")
        .lines()
        .filter_map(|line| {
            let mut parts = line.split('\t').map(str::trim);
            let name = parts.next().filter(|n| !n.is_empty())?.to_string();
            let maker = parts.next().unwrap_or_default().to_string();
            let working = parts.next() == Some("OK");
            Some(Card { name, maker, working })
        })
        .collect()
}

// ---------------------------------------------------------------- actions

enum Act {
    SetVolume(usize, u32),
    SetMute(usize, bool),
    SetDefault { id: String, name: String, calls_only: bool },
    AskDisable { id: String, name: String },
    Enable { id: String, name: String, on: bool },
    /// Scheme id and name.
    PickScheme(String, String),
    ApplyScheme(String, String),
    /// Event key and file path ("" = silent).
    SetEvent(&'static str, String),
    Play(String),
}

/// Makes `id` the active scheme by copying its sound for every event to `.Current`.
fn scheme_script(id: &str) -> String {
    format!(
        "$id='{}'\n\
         $root=[Microsoft.Win32.Registry]::CurrentUser.OpenSubKey('AppEvents\\Schemes',$true)\n\
         $apps=$root.OpenSubKey('Apps')\n\
         foreach($a in $apps.GetSubKeyNames()){{ $ak=$apps.OpenSubKey($a)\n\
         foreach($e in $ak.GetSubKeyNames()){{ $ek=$ak.OpenSubKey($e,$true); $v=''; $kind='String'\n\
         $s=$ek.OpenSubKey($id)\n\
         if($s){{ if($s.GetValueNames() -contains ''){{ $kind=$s.GetValueKind('') }}\n\
         $v=[string]$s.GetValue('','','DoNotExpandEnvironmentNames') }}\n\
         $c=$ek.CreateSubKey('.Current'); $c.SetValue('',$v,$kind); $c.Close(); $ek.Close() }} }}\n\
         $root.SetValue('',$id)",
        sys::psq(id)
    )
}

/// Write one event sound; Windows marks a scheme with own changes as ".Current".
fn set_event(key: &str, file: &str) -> std::io::Result<()> {
    let root = RegKey::predef(HKEY_CURRENT_USER);
    let (event, _) = root.create_subkey(format!(r"{SCHEMES}\Apps\.Default\{key}\.Current"))?;
    event.set_value("", &file)?;
    let (schemes, _) = root.create_subkey(SCHEMES)?;
    schemes.set_value("", &".Current")
}

fn device_icon(name: &str, recording: bool) -> &'static str {
    let name = name.to_lowercase();
    if name.contains("headset") {
        icons::HEADSET
    } else if recording {
        icons::MICROPHONE
    } else if name.contains("headphone") || name.contains("earphone") {
        icons::HEADPHONES
    } else if name.contains("speaker") {
        icons::SPEAKER_HIGH
    } else {
        icons::MONITOR
    }
}

/// "C:\Windows\Media\Windows Ding.wav" → "Windows Ding"
fn sound_name(path: &str) -> String {
    let file = path.rsplit('\\').next().unwrap_or(path);
    match file.to_lowercase().strip_suffix(".wav") {
        Some(stem) => file[..stem.len()].to_string(),
        None => file.to_string(),
    }
}

fn action_button(ui: &mut Ui, enabled: bool, text: &str) -> bool {
    ui.add_enabled(enabled, egui::Button::new(RichText::new(text).size(13.0)).corner_radius(7)).clicked()
}

// ---------------------------------------------------------------- page

pub struct Page {
    devices: [Vec<Endpoint>; 2],
    /// `Some(None)` = the helper can't run here.
    audio: Loader<Option<Audio>>,
    /// The device lists already reflect the last `audio` result.
    listed: bool,
    /// State read back by the action that just ran.
    fresh: Arc<Mutex<Option<Audio>>>,
    /// Slider position while the user is moving it, until Windows confirms.
    dragged: [Option<f32>; 2],
    sounds: Loader<Sounds>,
    /// The user picked individual sounds; switching schemes would lose them.
    custom_scheme: bool,
    cards: Loader<Vec<Card>>,
    job: Job,
    banner: Banner,
    confirm: Confirm<Act>,
}

pub fn new() -> Box<dyn Module> {
    Box::new(Page {
        devices: [endpoints(PLAYBACK, None), endpoints(RECORDING, None)],
        audio: Loader::new(load_audio),
        listed: false,
        fresh: Arc::default(),
        dragged: [None, None],
        sounds: Loader::new(load_sounds),
        custom_scheme: false,
        cards: Loader::new(load_cards),
        job: Job::default(),
        banner: Banner::default(),
        confirm: Confirm::default(),
    })
}

/// Volume slider and mute switch for one default device.
fn level_card(
    ui: &mut Ui,
    flow: usize,
    level: Option<&Level>,
    device: &str,
    dragged: &mut Option<f32>,
    idle: bool,
) -> Option<Act> {
    let mut act = None;
    let (title, label, mute_label) = if flow == PLAYBACK {
        ("Output", "Volume", "Mute")
    } else {
        ("Input", "Microphone level", "Mute microphone")
    };
    section(ui, title, |ui| {
        let Some(level) = level else {
            let text = if flow == PLAYBACK { "No speakers or headphones in use" } else { "No microphone in use" };
            empty_state(ui, if flow == PLAYBACK { icons::SPEAKER_X } else { icons::MICROPHONE_SLASH }, text);
            return;
        };
        ui.add_enabled_ui(idle, |ui| {
            let real = level.percent as f32;
            let before = dragged.unwrap_or(real);
            let mut value = before;
            let desc = format!("{}% · {device}", before.round() as u32);
            let resp = slider_row(ui, label, &desc, &mut value, 0.0..=100.0);
            if value != before {
                *dragged = Some(value);
            }
            let moving = resp.dragged() || resp.drag_stopped();
            let settled = resp.drag_stopped() || (!moving && value != before);
            let target = value.round() as u32;
            if settled && target != level.percent {
                act = Some(Act::SetVolume(flow, target));
            } else if settled {
                *dragged = None;
            }
        });
        ui.add_enabled_ui(idle, |ui| {
            let mut muted = level.muted;
            if toggle_row(ui, mute_label, "", &mut muted) {
                act = Some(Act::SetMute(flow, muted));
            }
        });
    });
    act
}

fn device_row(ui: &mut Ui, dev: &Endpoint, flow: usize, audio: Option<&Audio>, idle: bool) -> Option<Act> {
    let mut act = None;
    let is_default = audio.is_some_and(|a| a.default[flow] == dev.id);
    let is_calls = audio.is_some_and(|a| a.calls[flow] == dev.id);
    let name = || if dev.adapter.is_empty() { dev.name.clone() } else { format!("{} ({})", dev.name, dev.adapter) };
    item_row(ui, device_icon(&dev.name, flow == RECORDING), &dev.name, &dev.adapter, |ui| {
        let p = pal(ui);
        // Without the helper there is nothing to act with.
        if audio.is_some() {
            let picked = more_menu(ui, idle, |ui| {
                let mut act = None;
                if dev.state == State::Active
                    && !is_calls
                    && menu_item(ui, icons::PHONE, "Use for calls only", false)
                {
                    act = Some(Act::SetDefault { id: dev.id.clone(), name: name(), calls_only: true });
                }
                if menu_item(ui, icons::GEAR, "Device settings", false) {
                    sys::open(if flow == PLAYBACK {
                        "ms-settings:sound-defaultoutputproperties"
                    } else {
                        "ms-settings:sound-defaultinputproperties"
                    });
                }
                if dev.state != State::Disabled {
                    ui.separator();
                    if menu_item(ui, icons::POWER, &with_shield("Disable…"), true) {
                        act = Some(Act::AskDisable { id: dev.id.clone(), name: name() });
                    }
                }
                act
            });
            if picked.is_some() {
                act = picked;
            }
        }
        match dev.state {
            State::Active if is_default => {
                if flow == PLAYBACK && button(ui, "Test").clicked() {
                    act = Some(Act::Play(TEST_SOUND.into()));
                }
                badge(ui, "Default", p.accent);
            }
            State::Active if audio.is_some() => {
                if action_button(ui, idle, "Set as default") {
                    act = Some(Act::SetDefault { id: dev.id.clone(), name: name(), calls_only: false });
                }
            }
            State::Active => badge(ui, "Ready", p.green),
            State::Unplugged => badge(ui, "Not plugged in", p.text2),
            State::Disabled => {
                if audio.is_some() {
                    if action_button(ui, idle, "Enable") {
                        act = Some(Act::Enable { id: dev.id.clone(), name: name(), on: true });
                    }
                    admin_badge(ui);
                }
                badge(ui, "Disabled", p.orange);
            }
        }
        if is_calls && !is_default {
            badge(ui, "Calls", p.accent);
        }
    });
    act
}

fn device_list(ui: &mut Ui, list: &[Endpoint], flow: usize, audio: Option<&Audio>, idle: bool) -> Option<Act> {
    let mut act = None;
    let recording = flow == RECORDING;
    section(ui, if recording { "Recording devices" } else { "Playback devices" }, |ui| {
        if list.is_empty() {
            let (icon, text) = if recording {
                (icons::MICROPHONE_SLASH, "No microphones or other inputs found")
            } else {
                (icons::SPEAKER_X, "No speakers or headphones found")
            };
            empty_state(ui, icon, text);
        }
        for dev in list {
            ui.push_id(&dev.id, |ui| {
                if let Some(a) = device_row(ui, dev, flow, audio, idle) {
                    act = Some(a);
                }
            });
        }
    });
    act
}

/// Pop-up list of the Windows sounds for one event.
fn event_row(ui: &mut Ui, event: &SoundEvent, files: &[String], idle: bool) -> Option<Act> {
    let mut act = None;
    let current = win::expand(&event.file);
    row_with(ui, &event.label, "", |ui| {
        let play = ui.add_enabled(
            !event.file.is_empty(),
            egui::Button::new(RichText::new(icons::PLAY).size(13.0)).corner_radius(7),
        );
        if play.on_hover_text("Play").clicked() {
            act = Some(Act::Play(event.file.clone()));
        }
        ui.add_enabled_ui(idle, |ui| {
            let shown = if event.file.is_empty() { "None".into() } else { sound_name(&event.file) };
            egui::ComboBox::from_id_salt(event.key).width(250.0).truncate().selected_text(shown).show_ui(ui, |ui| {
                if ui.selectable_label(event.file.is_empty(), "None").clicked() && !event.file.is_empty() {
                    act = Some(Act::SetEvent(event.key, String::new()));
                }
                for f in files {
                    let selected = f.eq_ignore_ascii_case(&current);
                    if ui.selectable_label(selected, sound_name(f)).clicked() && !selected {
                        act = Some(Act::SetEvent(event.key, f.clone()));
                    }
                }
            });
        });
    });
    act
}

fn sounds_section(ui: &mut Ui, sounds: Option<&Sounds>, idle: bool) -> Option<Act> {
    let mut act = None;
    section(ui, "System sounds", |ui| {
        let Some(s) = sounds else {
            loading(ui, "Reading system sounds…");
            return;
        };
        let mut names: Vec<&str> = s.schemes.iter().map(|(_, n)| n.as_str()).collect();
        let mut selected = s.schemes.iter().position(|(id, _)| *id == s.scheme).unwrap_or_else(|| {
            names.push("Custom");
            names.len() - 1
        });
        ui.add_enabled_ui(idle, |ui| {
            if dropdown_row(ui, "Sound scheme", "The set of sounds Windows plays for events", &mut selected, &names)
                && let Some((id, name)) = s.schemes.get(selected)
            {
                act = Some(Act::PickScheme(id.clone(), name.clone()));
            }
        });
        for event in &s.events {
            if let Some(a) = event_row(ui, event, &s.files, idle) {
                act = Some(a);
            }
        }
    });
    act
}

impl Page {
    /// Run `[Rcp.A]::<call>` and read the state back in the same process.
    fn helper_job(&mut self, label: &str, call: String, done: String) {
        let fresh = Arc::clone(&self.fresh);
        self.job.start(label, move || {
            let out = sys::ps_result(&format!("{HELPER}[Rcp.A]::{call}\n[Rcp.A]::Print()"))?;
            *fresh.lock().unwrap_or_else(|e| e.into_inner()) = parse_audio(&out);
            Ok(done)
        });
    }

    fn perform(&mut self, act: Act) {
        match act {
            Act::SetVolume(flow, percent) => {
                let what = if flow == PLAYBACK { "Volume" } else { "Microphone level" };
                self.helper_job(
                    "Setting the level…",
                    format!("SetVol({flow},{})", percent.min(100)),
                    format!("{what} set to {percent}%"),
                );
            }
            Act::SetMute(flow, on) => {
                let what = if flow == PLAYBACK { "Sound" } else { "The microphone" };
                self.helper_job(
                    if on { "Muting…" } else { "Turning the sound back on…" },
                    format!("SetMute({flow},${on})"),
                    format!("{what} is {}", if on { "muted" } else { "on" }),
                );
            }
            Act::SetDefault { id, name, calls_only } => self.helper_job(
                "Changing the default device…",
                format!("SetDefault('{}',${calls_only})", sys::psq(&id)),
                if calls_only { format!("Calls now use {name}") } else { format!("{name} is now the default device") },
            ),
            Act::AskDisable { id, name } => self.confirm.ask(
                "Disable this sound device?",
                &format!("Apps can't use “{name}” until you enable it here again. Sound that is playing on it moves to another device or stops."),
                "Disable",
                true,
                Act::Enable { id, name, on: false },
            ),
            Act::Enable { id, name, on } => {
                let fresh = Arc::clone(&self.fresh);
                let label = if on { "Enabling the device…" } else { "Disabling the device…" };
                self.job.start(label, move || {
                    let script = format!("{HELPER}[Rcp.A]::Enable('{}',${on})", sys::psq(&id));
                    // Some PCs allow this for standard users; ask for an administrator only if not.
                    sys::ps_result(&script).or_else(|_| sys::ps_elevated(&script))?;
                    *fresh.lock().unwrap_or_else(|e| e.into_inner()) = load_audio();
                    Ok(format!("“{name}” is {}", if on { "enabled" } else { "disabled" }))
                });
            }
            Act::PickScheme(id, name) => {
                if self.custom_scheme {
                    self.confirm.ask(
                        "Replace your own sounds?",
                        &format!("The sounds you picked yourself will be replaced by the “{name}” scheme."),
                        "Replace",
                        false,
                        Act::ApplyScheme(id, name),
                    );
                } else {
                    self.perform(Act::ApplyScheme(id, name));
                }
            }
            Act::ApplyScheme(id, name) => {
                self.job.start("Changing the sound scheme…", move || {
                    sys::ps_result(&scheme_script(&id)).map(|_| format!("Sound scheme set to “{name}”"))
                });
            }
            Act::SetEvent(key, file) => {
                match set_event(key, &file) {
                    Ok(()) if !file.is_empty() => {
                        win::play(&file);
                    }
                    Ok(()) => {}
                    Err(e) => self.banner.err(format!("Windows didn't accept that sound: {e}")),
                }
                self.sounds.reload(load_sounds);
            }
            Act::Play(file) => {
                if !win::play(&file) {
                    self.banner.err("That sound file can't be played");
                }
            }
        }
    }
}

impl Module for Page {
    fn ui(&mut self, ui: &mut Ui) {
        if self.banner.track(ui, &mut self.job).is_some() {
            self.dragged = [None, None];
            let fresh = self.fresh.lock().unwrap_or_else(|e| e.into_inner()).take();
            match (fresh, self.audio.get_mut(ui)) {
                (Some(a), Some(slot)) => *slot = Some(a),
                _ => self.audio.reload(load_audio),
            }
            self.listed = false;
            self.sounds.reload(load_sounds);
        }
        let idle = !self.job.busy();
        let mut act = self.confirm.show(ui);

        // Poll first, so the lists below are rebuilt in the very frame the reading arrives.
        self.audio.get(ui);
        let refreshing = self.audio.is_loading();
        let loaded = self.audio.get(ui);
        let audio = loaded.and_then(Option::as_ref);
        // Rebuild the lists once per new reading.
        if !refreshing && !self.listed {
            self.devices = [endpoints(PLAYBACK, audio), endpoints(RECORDING, audio)];
            self.listed = true;
        }

        for flow in [PLAYBACK, RECORDING] {
            if let Some(a) = audio {
                let device = self.devices[flow].iter().find(|d| d.id == a.default[flow]);
                let device = device.map_or("Default device".into(), |d| match d.adapter.as_str() {
                    "" => d.name.clone(),
                    adapter => format!("{} ({adapter})", d.name),
                });
                let slot = &mut self.dragged[flow];
                act = level_card(ui, flow, a.level[flow].as_ref(), &device, slot, idle).or(act);
            } else if flow == PLAYBACK {
                if loaded.is_none() {
                    section(ui, "Output", |ui| loading(ui, "Reading the volume…"));
                } else {
                    hint(ui, "Volume can't be changed from here on this PC. Use Sound settings below instead.");
                }
            }
        }
        for flow in [PLAYBACK, RECORDING] {
            act = device_list(ui, &self.devices[flow], flow, audio, idle).or(act);
        }

        let mut refresh = false;
        section(ui, "", |ui| {
            row_with(ui, "Plugged something in?", "", |ui| {
                if refreshing {
                    let color = pal(ui).text2;
                    ui.colored_label(color, "Checking…");
                    ui.spinner();
                } else {
                    refresh = button(ui, "Refresh").clicked();
                }
            });
        });
        if refresh {
            self.audio.reload(load_audio);
            self.listed = false;
        }

        let sounds = self.sounds.get(ui);
        self.custom_scheme = sounds.is_some_and(|s| !s.schemes.iter().any(|(id, _)| *id == s.scheme));
        act = sounds_section(ui, sounds, idle).or(act);

        if let Some(act) = act {
            self.perform(act);
        }

        section(ui, "Sound hardware", |ui| match self.cards.get(ui) {
            None => loading(ui, "Looking for sound hardware…"),
            Some(cards) if cards.is_empty() => {
                empty_state(ui, icons::SPEAKER_X, "No sound hardware found");
            }
            Some(cards) => {
                for card in cards {
                    item_row(ui, icons::SPEAKER_HIFI, &card.name, &card.maker, |ui| {
                        let p = pal(ui);
                        if card.working {
                            badge(ui, "Working", p.green);
                        } else {
                            badge(ui, "Needs attention", p.orange);
                        }
                    });
                }
            }
        });

        section(ui, "Related settings", |ui| {
            if nav_row(ui, icons::FADERS, "Volume mixer", "Set the volume of each app") {
                sys::spawn("sndvol.exe", &[]);
            }
            if nav_row(ui, icons::WAVEFORM, "Spatial sound and enhancements", "Extra effects for the output you use now") {
                sys::open("ms-settings:sound-defaultoutputproperties");
            }
            if nav_row(ui, icons::SPEAKER_HIGH, "Sound control panel", "All event sounds, formats and communications") {
                sys::open("mmsys.cpl");
            }
            if nav_row(ui, icons::GEAR, "Sound settings", "Choose your output and input, and set the volume") {
                sys::open("ms-settings:sound");
            }
            if nav_row(ui, icons::MICROPHONE, "Microphone privacy", "Choose which apps can use your microphone") {
                sys::open("ms-settings:privacy-microphone");
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_helper_output() {
        let a = parse_audio("vol\t0\t38\t0\t{0.0.0.00000000}.{AB}\t\r\ndev\t{0.0.0.00000000}.{AB}\t1\r\nvol\t1\t\t\t\t").unwrap();
        assert_eq!(a.level[0].as_ref().unwrap().percent, 38);
        assert!(a.level[1].is_none());
        assert_eq!(a.states[&a.default[0]], 1);
        assert!(parse_audio("Add-Type : error").is_none());
    }

    #[test]
    fn names_sounds() {
        assert_eq!(sound_name(r"C:\windows\media\Windows Ding.WAV"), "Windows Ding");
        assert_eq!(sound_name("odd.mp3"), "odd.mp3");
    }

    /// Read-only: PowerShell parses the script without running it.
    #[test]
    #[ignore = "starts PowerShell"]
    fn scheme_script_is_valid_powershell() {
        let check = format!("[void][scriptblock]::Create('{}'); 'ok'", sys::psq(&scheme_script(".None")));
        assert_eq!(sys::ps_result(&check).as_deref(), Ok("ok"));
    }

    /// Read-only: compiles the C# helper for real and reads the volume.
    #[test]
    #[ignore = "needs a sound device"]
    fn helper_reads_volume() {
        let a = load_audio().expect("helper runs");
        assert!(!a.states.is_empty());
        // A level exists exactly when there is a default device.
        for flow in [PLAYBACK, RECORDING] {
            assert_eq!(a.level[flow].is_some(), !a.default[flow].is_empty());
        }
        // The same script must also survive the ps_result wrapper used by actions.
        let out = sys::ps_result(&format!("{HELPER}\n[Rcp.A]::Print()")).unwrap();
        assert!(parse_audio(&out).is_some());
    }
}
