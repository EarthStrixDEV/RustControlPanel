//! Mouse — reads and writes the live settings through user32. Nothing is written
//! until the user moves a slider, flips a switch or picks a scheme.

use eframe::egui::{self, Align2, FontId, Sense, Ui, vec2};
use winreg::enums::{HKEY_CURRENT_USER, KEY_SET_VALUE, REG_EXPAND_SZ};
use winreg::{RegKey, RegValue};

use super::sound::win::indirect_string;
use crate::modules::Module;
use crate::sys::{self, Hive};
use crate::ui_kit::*;

/// Safe wrappers around the few user32 calls this page needs.
mod win {
    use std::ffi::c_void;
    use std::ptr::null_mut;

    #[link(name = "user32")]
    unsafe extern "system" {
        fn SystemParametersInfoW(action: u32, param: u32, pv: *mut c_void, win_ini: u32) -> i32;
        fn GetSystemMetrics(index: i32) -> i32;
        fn GetDoubleClickTime() -> u32;
    }

    const SM_SWAPBUTTON: i32 = 23;
    const SPI_GETMOUSE: u32 = 0x03;
    const SPI_SETMOUSE: u32 = 0x04;
    const SPI_SETDOUBLECLICKTIME: u32 = 0x20;
    const SPI_SETMOUSEBUTTONSWAP: u32 = 0x21;
    const SPI_SETCURSORS: u32 = 0x57;
    const SPI_SETMOUSETRAILS: u32 = 0x5D;
    const SPI_GETMOUSETRAILS: u32 = 0x5E;
    const SPI_GETSNAPTODEFBUTTON: u32 = 0x5F;
    const SPI_SETSNAPTODEFBUTTON: u32 = 0x60;
    const SPI_GETMOUSEHOVERTIME: u32 = 0x66;
    const SPI_SETMOUSEHOVERTIME: u32 = 0x67;
    const SPI_GETWHEELSCROLLLINES: u32 = 0x68;
    const SPI_SETWHEELSCROLLLINES: u32 = 0x69;
    const SPI_GETWHEELSCROLLCHARS: u32 = 0x6C;
    const SPI_SETWHEELSCROLLCHARS: u32 = 0x6D;
    const SPI_GETMOUSESPEED: u32 = 0x70;
    const SPI_SETMOUSESPEED: u32 = 0x71;
    const SPI_GETMOUSESONAR: u32 = 0x101C;
    const SPI_SETMOUSESONAR: u32 = 0x101D;
    const SPI_GETMOUSECLICKLOCK: u32 = 0x101E;
    const SPI_SETMOUSECLICKLOCK: u32 = 0x101F;
    const SPI_GETMOUSEVANISH: u32 = 0x1020;
    const SPI_SETMOUSEVANISH: u32 = 0x1021;
    const SPI_GETMOUSECLICKLOCKTIME: u32 = 0x2008;
    const SPI_SETMOUSECLICKLOCKTIME: u32 = 0x2009;
    const SPI_GETMOUSEWHEELROUTING: u32 = 0x201C;
    const SPI_SETMOUSEWHEELROUTING: u32 = 0x201D;
    /// Not in the public headers, but it is what Windows' own Settings app uses.
    const SPI_GETCURSORSIZE: u32 = 0x2028;
    const SPI_SETCURSORSIZE: u32 = 0x2029;
    /// SPIF_UPDATEINIFILE | SPIF_SENDCHANGE: keep after sign-out and tell other apps.
    const SAVE_AND_NOTIFY: u32 = 0x3;

    fn get_u32(action: u32) -> Option<u32> {
        let mut value = 0u32;
        // SAFETY: every action passed here writes exactly one 32-bit integer to `pv`.
        let ok = unsafe { SystemParametersInfoW(action, 0, (&raw mut value).cast(), 0) };
        (ok != 0).then_some(value)
    }

    fn set_param(action: u32, value: u32) -> bool {
        // SAFETY: these actions take their value in `param` and ignore `pv`.
        unsafe { SystemParametersInfoW(action, value, null_mut(), SAVE_AND_NOTIFY) != 0 }
    }

    /// For the newer actions that carry the value itself in the pointer argument.
    fn set_value(action: u32, value: u32) -> bool {
        let pv = std::ptr::without_provenance_mut(value as usize);
        // SAFETY: these actions read `pv` as an integer; a bad pointer only makes the call fail.
        unsafe { SystemParametersInfoW(action, 0, pv, SAVE_AND_NOTIFY) != 0 }
    }

    pub fn speed() -> Option<u32> {
        get_u32(SPI_GETMOUSESPEED)
    }

    pub fn set_speed(speed: u32) -> bool {
        set_value(SPI_SETMOUSESPEED, speed)
    }

    pub fn precision() -> bool {
        let mut params = [0i32; 3];
        // SAFETY: SPI_GETMOUSE writes three 32-bit integers.
        let ok = unsafe { SystemParametersInfoW(SPI_GETMOUSE, 0, params.as_mut_ptr().cast(), 0) };
        ok != 0 && params[2] != 0
    }

    pub fn set_precision(on: bool) -> bool {
        // The same threshold values the classic Mouse dialog writes.
        let mut params: [i32; 3] = if on { [6, 10, 1] } else { [0, 0, 0] };
        // SAFETY: SPI_SETMOUSE reads three 32-bit integers.
        unsafe {
            SystemParametersInfoW(SPI_SETMOUSE, 0, params.as_mut_ptr().cast(), SAVE_AND_NOTIFY) != 0
        }
    }

    pub fn swapped() -> bool {
        // SAFETY: plain query without pointers.
        unsafe { GetSystemMetrics(SM_SWAPBUTTON) != 0 }
    }

    /// Like `SwapMouseButton`, but the choice also survives signing out.
    pub fn set_swapped(on: bool) -> bool {
        set_param(SPI_SETMOUSEBUTTONSWAP, on.into())
    }

    pub fn double_click_ms() -> u32 {
        // SAFETY: plain query without pointers.
        unsafe { GetDoubleClickTime() }
    }

    pub fn set_double_click_ms(ms: u32) -> bool {
        set_param(SPI_SETDOUBLECLICKTIME, ms)
    }

    pub fn scroll_lines() -> Option<u32> {
        get_u32(SPI_GETWHEELSCROLLLINES)
    }

    pub fn set_scroll_lines(lines: u32) -> bool {
        set_param(SPI_SETWHEELSCROLLLINES, lines)
    }

    pub fn scroll_chars() -> Option<u32> {
        get_u32(SPI_GETWHEELSCROLLCHARS)
    }

    pub fn set_scroll_chars(chars: u32) -> bool {
        set_param(SPI_SETWHEELSCROLLCHARS, chars)
    }

    /// Trail length; 0 and 1 both mean "off".
    pub fn trails() -> u32 {
        get_u32(SPI_GETMOUSETRAILS).unwrap_or(0)
    }

    pub fn set_trails(length: u32) -> bool {
        set_param(SPI_SETMOUSETRAILS, length)
    }

    pub fn hover_ms() -> Option<u32> {
        get_u32(SPI_GETMOUSEHOVERTIME)
    }

    pub fn set_hover_ms(ms: u32) -> bool {
        set_param(SPI_SETMOUSEHOVERTIME, ms)
    }

    pub fn snap() -> bool {
        get_u32(SPI_GETSNAPTODEFBUTTON) == Some(1)
    }

    pub fn set_snap(on: bool) -> bool {
        set_param(SPI_SETSNAPTODEFBUTTON, on.into())
    }

    pub fn hide_while_typing() -> bool {
        get_u32(SPI_GETMOUSEVANISH) == Some(1)
    }

    pub fn set_hide_while_typing(on: bool) -> bool {
        set_value(SPI_SETMOUSEVANISH, on.into())
    }

    pub fn locate_with_ctrl() -> bool {
        get_u32(SPI_GETMOUSESONAR) == Some(1)
    }

    pub fn set_locate_with_ctrl(on: bool) -> bool {
        set_value(SPI_SETMOUSESONAR, on.into())
    }

    pub fn click_lock() -> bool {
        get_u32(SPI_GETMOUSECLICKLOCK) == Some(1)
    }

    pub fn set_click_lock(on: bool) -> bool {
        set_value(SPI_SETMOUSECLICKLOCK, on.into())
    }

    pub fn click_lock_ms() -> Option<u32> {
        get_u32(SPI_GETMOUSECLICKLOCKTIME)
    }

    pub fn set_click_lock_ms(ms: u32) -> bool {
        set_value(SPI_SETMOUSECLICKLOCKTIME, ms) && click_lock_ms() == Some(ms)
    }

    /// 0 = the focused window, 1 = hybrid, 2 = the window under the pointer.
    pub fn wheel_routing() -> Option<u32> {
        get_u32(SPI_GETMOUSEWHEELROUTING)
    }

    pub fn set_wheel_routing(mode: u32) -> bool {
        set_value(SPI_SETMOUSEWHEELROUTING, mode) && wheel_routing() == Some(mode)
    }

    /// Pointer height in pixels; 32 is the normal size.
    pub fn cursor_px() -> Option<u32> {
        get_u32(SPI_GETCURSORSIZE)
    }

    pub fn set_cursor_px(px: u32) -> bool {
        set_value(SPI_SETCURSORSIZE, px) && cursor_px() == Some(px)
    }

    /// Load the pointers again from the registry.
    pub fn reload_cursors() -> bool {
        set_param(SPI_SETCURSORS, 0)
    }
}

/// `SPI_GETWHEELSCROLLLINES` value meaning "one screen at a time".
const PAGE_SCROLL: u32 = u32::MAX;
const DEFAULT_TRAILS: u32 = 7;

/// A whole-number setting edited with a slider.
struct Stepper {
    /// Value Windows is using now (may lie outside the slider's range).
    applied: u32,
    /// Slider position, always a multiple of `step`.
    draft: f32,
    min: f32,
    max: f32,
    step: f32,
}

impl Stepper {
    fn new(applied: u32, min: f32, max: f32, step: f32) -> Self {
        Self { applied, draft: (applied as f32).clamp(min, max), min, max, step }
    }

    /// What to describe to the user: the position being dragged to, else the real value.
    fn shown(&self) -> u32 {
        if self.draft == (self.applied as f32).clamp(self.min, self.max) {
            self.applied
        } else {
            self.draft as u32
        }
    }

    /// Draws the slider; returns the new value once the user has settled on one.
    fn ui(&mut self, ui: &mut Ui, label: &str, desc: &str) -> Option<u32> {
        let before = self.draft;
        let mut raw = before;
        let resp = slider_row(ui, label, desc, &mut raw, self.min..=self.max);
        let dragging = resp.dragged() || resp.drag_stopped();
        if raw != before {
            let delta = raw - before;
            // Arrow keys nudge by less than one step; make each press count.
            self.draft = if !dragging && delta.abs() < self.step {
                before + self.step.copysign(delta)
            } else {
                (raw / self.step).round() * self.step
            }
            .clamp(self.min, self.max);
        }
        let settled = resp.drag_stopped() || (!dragging && self.draft != before);
        let value = self.shown();
        (settled && value != self.applied).then_some(value)
    }

    /// Show what Windows reports after a write (which is the old value if it was refused).
    fn sync(&mut self, applied: u32) {
        *self = Self::new(applied, self.min, self.max, self.step);
    }
}

// ---------------------------------------------------------------- pointer schemes

const CURSORS: &str = r"Control Panel\Cursors";
const SYSTEM_SCHEMES: &str = r"SOFTWARE\Microsoft\Windows\CurrentVersion\Control Panel\Cursors\Schemes";
const POINTER_SIZE_KEY: &str = r"Software\Microsoft\Accessibility";
const WHEEL_KEY: &str = r"Control Panel\Desktop";

/// The order in which a scheme lists its files.
const ROLES: [&str; 17] = [
    "Arrow", "Help", "AppStarting", "Wait", "Crosshair", "IBeam", "NWPen", "No", "SizeNS", "SizeWE",
    "SizeNWSE", "SizeNESW", "SizeAll", "UpArrow", "Hand", "Pin", "Person",
];

/// "Scheme Source" values Windows stores next to the active scheme.
const SOURCE_NONE: u32 = 0;
const SOURCE_USER: u32 = 1;
const SOURCE_SYSTEM: u32 = 2;

struct Scheme {
    /// Registry name, which is also what Windows stores as the active scheme.
    key: String,
    /// Name shown to the user.
    label: String,
    files: Vec<String>,
    source: u32,
}

/// Splits "a.cur,b.cur,…,@main.cpl,-1020" into its files and readable name.
fn parse_scheme(key: String, value: &str, source: u32) -> Scheme {
    let (files, title) = match value.find(",@") {
        Some(i) => (&value[..i], indirect_string(&value[i + 1..])),
        None => (value, None),
    };
    let label = title.unwrap_or_else(|| key.clone());
    let files = files.split(',').take(ROLES.len()).map(|f| f.trim().to_string()).collect();
    Scheme { key, label, files, source }
}

fn schemes() -> Vec<Scheme> {
    let mut list: Vec<Scheme> = [
        (Hive::Machine, SYSTEM_SCHEMES.to_string(), SOURCE_SYSTEM),
        (Hive::User, format!(r"{CURSORS}\Schemes"), SOURCE_USER),
    ]
    .into_iter()
    .flat_map(|(hive, path, source)| {
        sys::reg_values(hive, &path)
            .into_iter()
            .filter(|(name, value)| !name.is_empty() && value.contains(','))
            .map(move |(name, value)| parse_scheme(name, &value, source))
    })
    .collect();
    list.sort_by_key(|s| (s.source, s.key != "Windows Aero", s.label.to_lowercase()));
    list.insert(0, Scheme { key: String::new(), label: "None".into(), files: Vec::new(), source: SOURCE_NONE });
    list
}

/// Index of the scheme in use; `None` when the user mixed their own pointers.
fn active_scheme(list: &[Scheme]) -> Option<usize> {
    let name = sys::reg_string(Hive::User, CURSORS, "").unwrap_or_default();
    list.iter().position(|s| s.key.eq_ignore_ascii_case(&name))
}

fn apply_scheme(scheme: &Scheme) -> std::io::Result<()> {
    let key = RegKey::predef(HKEY_CURRENT_USER).open_subkey_with_flags(CURSORS, KEY_SET_VALUE)?;
    for (i, role) in ROLES.iter().enumerate() {
        // An empty path means "use the built-in pointer".
        let path = scheme.files.get(i).map(String::as_str).unwrap_or_default();
        let bytes: Vec<u8> = path.encode_utf16().chain([0]).flat_map(u16::to_le_bytes).collect();
        // The paths contain %SystemRoot%, so they must stay expandable strings.
        key.set_raw_value(role, &RegValue { bytes: bytes.into(), vtype: REG_EXPAND_SZ })?;
    }
    key.set_value("", &scheme.key)?;
    key.set_value("Scheme Source", &scheme.source)
}

// ---------------------------------------------------------------- page

/// Pointer size as shown in Windows Settings: 1 (normal, 32 px) to 15 (256 px).
fn pointer_size() -> u32 {
    (win::cursor_px().unwrap_or(32).saturating_sub(32) / 16 + 1).min(15)
}

fn set_pointer_size(size: u32) -> bool {
    win::set_cursor_px(32 + (size.clamp(1, 15) - 1) * 16)
        // Keeps the slider in Windows Settings in step with ours.
        && sys::reg_set_u32(Hive::User, POINTER_SIZE_KEY, "CursorSize", size)
}

fn set_scroll_inactive(on: bool) -> bool {
    let mode = if on { 2 } else { 0 };
    win::set_wheel_routing(mode) && sys::reg_set_u32(Hive::User, WHEEL_KEY, "MouseWheelRouting", mode)
}

pub struct Page {
    speed: Stepper,
    double_click: Stepper,
    scroll: Stepper,
    scroll_side: Stepper,
    hover: Stepper,
    click_lock_time: Stepper,
    trail_length: Stepper,
    size: Stepper,
    precision: bool,
    swapped: bool,
    trails: bool,
    snap: bool,
    hide_typing: bool,
    locate: bool,
    click_lock: bool,
    /// Lines per notch to go back to when "one screen" is switched off.
    lines: u32,
    scroll_inactive: bool,
    schemes: Vec<Scheme>,
    scheme: Option<usize>,
    /// Test pad: time of the first click, and whether the folder is open.
    first_click: Option<f64>,
    pad_open: bool,
    confirm: Confirm<()>,
    banner: Banner,
}

impl Page {
    /// Everything as Windows reports it right now.
    fn read() -> Self {
        let trails = win::trails();
        let lines = win::scroll_lines().unwrap_or(3);
        let schemes = schemes();
        Page {
            speed: Stepper::new(win::speed().unwrap_or(10), 1.0, 20.0, 1.0),
            double_click: Stepper::new(win::double_click_ms(), 200.0, 900.0, 10.0),
            scroll: Stepper::new(if lines == PAGE_SCROLL { 3 } else { lines }, 1.0, 20.0, 1.0),
            scroll_side: Stepper::new(win::scroll_chars().unwrap_or(3), 1.0, 20.0, 1.0),
            hover: Stepper::new(win::hover_ms().unwrap_or(400), 100.0, 2000.0, 50.0),
            click_lock_time: Stepper::new(win::click_lock_ms().unwrap_or(1200), 200.0, 2200.0, 100.0),
            trail_length: Stepper::new(if trails > 1 { trails } else { DEFAULT_TRAILS }, 2.0, 16.0, 1.0),
            size: Stepper::new(pointer_size(), 1.0, 15.0, 1.0),
            precision: win::precision(),
            swapped: win::swapped(),
            trails: trails > 1,
            snap: win::snap(),
            hide_typing: win::hide_while_typing(),
            locate: win::locate_with_ctrl(),
            click_lock: win::click_lock(),
            lines,
            scroll_inactive: win::wheel_routing().unwrap_or(2) != 0,
            scheme: active_scheme(&schemes),
            schemes,
            first_click: None,
            pad_open: false,
            confirm: Confirm::default(),
            banner: Banner::default(),
        }
    }

    fn restore_defaults(&mut self) {
        let ok = [
            win::set_speed(10),
            win::set_precision(true),
            win::set_trails(0),
            win::set_snap(false),
            win::set_hide_while_typing(true),
            win::set_locate_with_ctrl(false),
            win::set_swapped(false),
            win::set_double_click_ms(500),
            win::set_click_lock(false),
            win::set_scroll_lines(3),
            win::set_scroll_chars(3),
            set_scroll_inactive(true),
            win::set_hover_ms(400),
        ]
        .iter()
        .all(|ok| *ok);
        *self = Self::read();
        if ok {
            self.banner.ok("Mouse settings are back to the Windows defaults");
        } else {
            self.banner.err("Windows didn't accept every change; the page shows what is in use now");
        }
    }

    fn pointer(&mut self, ui: &mut Ui, wrote: &mut Option<bool>) {
        section(ui, "Pointer", |ui| {
            let desc = format!("{} of 20 · 10 is the Windows default", self.speed.shown());
            if let Some(v) = self.speed.ui(ui, "Pointer speed", &desc) {
                *wrote = Some(win::set_speed(v));
                self.speed.sync(win::speed().unwrap_or(v));
            }
            if toggle_row(
                ui,
                "Enhance pointer precision",
                "Moves the pointer further when you move the mouse quickly",
                &mut self.precision,
            ) {
                *wrote = Some(win::set_precision(self.precision));
                self.precision = win::precision();
            }
            if toggle_row(
                ui,
                "Snap to the default button",
                "Moves the pointer to the main button when a dialog opens",
                &mut self.snap,
            ) {
                *wrote = Some(win::set_snap(self.snap));
                self.snap = win::snap();
            }
        });
    }

    fn buttons(&mut self, ui: &mut Ui, wrote: &mut Option<bool>) {
        section(ui, "Buttons", |ui| {
            if toggle_row(
                ui,
                "Swap left and right buttons",
                if self.swapped {
                    "The right button is your main button"
                } else {
                    "The left button is your main button"
                },
                &mut self.swapped,
            ) {
                *wrote = Some(win::set_swapped(self.swapped));
                self.swapped = win::swapped();
            }
            let desc =
                format!("Two clicks within {} ms count as a double-click", self.double_click.shown());
            if let Some(v) = self.double_click.ui(ui, "Double-click speed", &desc) {
                *wrote = Some(win::set_double_click_ms(v));
                self.double_click.sync(win::double_click_ms());
            }
            self.test_pad(ui);
            if toggle_row(
                ui,
                "ClickLock",
                "Drag without holding the button: press briefly to lock, click to release",
                &mut self.click_lock,
            ) {
                *wrote = Some(win::set_click_lock(self.click_lock));
                self.click_lock = win::click_lock();
            }
            if self.click_lock {
                let desc = format!("Hold the button for {} ms to lock it", self.click_lock_time.shown());
                if let Some(v) = self.click_lock_time.ui(ui, "ClickLock delay", &desc) {
                    *wrote = Some(win::set_click_lock_ms(v));
                    self.click_lock_time.sync(win::click_lock_ms().unwrap_or(v));
                }
            }
        });
    }

    /// Opens and closes a folder on double-click, timed with the setting above
    /// (egui's own double-click detection uses a fixed delay).
    fn test_pad(&mut self, ui: &mut Ui) {
        let p = pal(ui);
        divider(ui);
        ui.add_space(8.0);
        let (rect, resp) = ui.allocate_exact_size(vec2(ui.available_width(), 58.0), Sense::click());
        if resp.clicked() {
            let now = ui.input(|i| i.time);
            let limit = f64::from(self.double_click.applied) / 1000.0;
            if self.first_click.is_some_and(|t| now - t <= limit) {
                self.pad_open = !self.pad_open;
                self.first_click = None;
            } else {
                self.first_click = Some(now);
            }
        }
        let painter = ui.painter();
        let fill = if resp.hovered() { lerp_color(p.control, p.accent, 0.12) } else { p.control };
        painter.rect_filled(rect, 8.0, fill);
        let (icon, text) = if self.pad_open {
            (icons::FOLDER_OPEN, "That worked. Double-click again to close it")
        } else {
            (icons::FOLDER, "Double-click here to test the speed")
        };
        painter.text(
            egui::pos2(rect.left() + 30.0, rect.center().y),
            Align2::CENTER_CENTER,
            icon,
            FontId::proportional(32.0),
            if self.pad_open { p.accent } else { p.text2 },
        );
        painter.text(
            egui::pos2(rect.left() + 60.0, rect.center().y),
            Align2::LEFT_CENTER,
            text,
            FontId::proportional(13.0),
            p.text2,
        );
        ui.add_space(8.0);
    }

    fn scrolling(&mut self, ui: &mut Ui, wrote: &mut Option<bool>) {
        section(ui, "Scrolling", |ui| {
            let mut mode = usize::from(self.lines == PAGE_SCROLL);
            let changed = row_with(ui, "Roll the wheel to scroll", "", |ui| {
                segmented(ui, &mut mode, &["Several lines", "One screen"])
            });
            if changed {
                let target = if mode == 1 { PAGE_SCROLL } else { self.scroll.applied.max(1) };
                *wrote = Some(win::set_scroll_lines(target));
                self.lines = win::scroll_lines().unwrap_or(target);
            }
            if self.lines != PAGE_SCROLL {
                let desc = scroll_text(self.scroll.shown());
                if let Some(v) = self.scroll.ui(ui, "Scroll distance", &desc) {
                    *wrote = Some(win::set_scroll_lines(v));
                    self.lines = win::scroll_lines().unwrap_or(v);
                    self.scroll.sync(self.lines);
                }
            }
            let desc = match self.scroll_side.shown() {
                1 => "1 character when you tilt the wheel".to_string(),
                n => format!("{n} characters when you tilt the wheel"),
            };
            if let Some(v) = self.scroll_side.ui(ui, "Sideways scroll distance", &desc) {
                *wrote = Some(win::set_scroll_chars(v));
                self.scroll_side.sync(win::scroll_chars().unwrap_or(v));
            }
            if toggle_row(
                ui,
                "Scroll the window under the pointer",
                "Works even when another window is active",
                &mut self.scroll_inactive,
            ) {
                *wrote = Some(set_scroll_inactive(self.scroll_inactive));
                self.scroll_inactive = win::wheel_routing().unwrap_or(2) != 0;
            }
        });
    }

    fn appearance(&mut self, ui: &mut Ui, wrote: &mut Option<bool>) {
        section(ui, "Pointer appearance", |ui| {
            let mut names: Vec<&str> = self.schemes.iter().map(|s| s.label.as_str()).collect();
            let mut selected = self.scheme.unwrap_or_else(|| {
                names.push("Custom");
                names.len() - 1
            });
            let changed =
                dropdown_row(ui, "Pointer scheme", "The set of pointers Windows uses", &mut selected, &names);
            if changed && let Some(scheme) = self.schemes.get(selected) {
                *wrote = Some(apply_scheme(scheme).is_ok() && win::reload_cursors());
                self.scheme = active_scheme(&self.schemes);
            }
            let desc = format!("{} of 15 · 1 is the normal size", self.size.shown());
            if let Some(v) = self.size.ui(ui, "Pointer size", &desc) {
                *wrote = Some(set_pointer_size(v));
                self.size.sync(pointer_size());
            }
        });
    }

    fn visibility(&mut self, ui: &mut Ui, wrote: &mut Option<bool>) {
        section(ui, "Finding the pointer", |ui| {
            if toggle_row(
                ui,
                "Pointer trails",
                "Leaves a short trail so the pointer is easier to follow",
                &mut self.trails,
            ) {
                *wrote = Some(win::set_trails(if self.trails { self.trail_length.applied } else { 0 }));
                self.trails = win::trails() > 1;
            }
            if self.trails {
                let desc = format!("{} of 16", self.trail_length.shown());
                if let Some(v) = self.trail_length.ui(ui, "Trail length", &desc) {
                    *wrote = Some(win::set_trails(v));
                    self.trail_length.sync(win::trails());
                }
            }
            if toggle_row(
                ui,
                "Show location with Ctrl",
                "Press Ctrl to see circles closing in on the pointer",
                &mut self.locate,
            ) {
                *wrote = Some(win::set_locate_with_ctrl(self.locate));
                self.locate = win::locate_with_ctrl();
            }
            if toggle_row(
                ui,
                "Hide pointer while typing",
                "It comes back as soon as you move the mouse",
                &mut self.hide_typing,
            ) {
                *wrote = Some(win::set_hide_while_typing(self.hide_typing));
                self.hide_typing = win::hide_while_typing();
            }
            let desc = format!("Rest the pointer for {} ms to show tips", self.hover.shown());
            if let Some(v) = self.hover.ui(ui, "Hover time", &desc) {
                *wrote = Some(win::set_hover_ms(v));
                self.hover.sync(win::hover_ms().unwrap_or(v));
            }
        });
    }
}

pub fn new() -> Box<dyn Module> {
    Box::new(Page::read())
}

fn scroll_text(lines: u32) -> String {
    match lines {
        0 => "Wheel scrolling is off".into(),
        1 => "1 line per wheel notch".into(),
        n => format!("{n} lines per wheel notch"),
    }
}

impl Module for Page {
    fn ui(&mut self, ui: &mut Ui) {
        self.banner.show(ui);
        if self.confirm.show(ui).is_some() {
            self.restore_defaults();
        }

        // Result of the write made this frame, if any.
        let mut wrote = None;
        self.pointer(ui, &mut wrote);
        self.buttons(ui, &mut wrote);
        self.scrolling(ui, &mut wrote);
        self.appearance(ui, &mut wrote);
        self.visibility(ui, &mut wrote);
        if wrote == Some(false) {
            self.banner.err("Windows didn't accept that change, so the previous setting is still in use");
        }
        hint(ui, "Changes apply immediately.");

        section(ui, "Reset", |ui| {
            row_with(ui, "Restore defaults", "Speed, buttons, scrolling and visibility", |ui| {
                if button(ui, "Restore defaults…").clicked() {
                    self.confirm.ask(
                        "Restore mouse defaults?",
                        "Pointer speed, buttons, scrolling and visibility options go back to how Windows sets them up. \
                         Your pointer scheme and size stay as they are.",
                        "Restore",
                        false,
                        (),
                    );
                }
            });
        });

        section(ui, "Related settings", |ui| {
            if nav_row(ui, icons::CURSOR, "Pointer colour", "Pick a white, black, inverted or custom colour") {
                sys::open("ms-settings:easeofaccess-mousepointer");
            }
            if nav_row(ui, icons::MOUSE, "Classic mouse dialog", "Individual pointers and options from your mouse's maker") {
                sys::open("main.cpl");
            }
            if nav_row(ui, icons::HAND_SWIPE_LEFT, "Touchpad", "Gestures, taps and sensitivity") {
                sys::open("ms-settings:devices-touchpad");
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn splits_schemes() {
        let s = parse_scheme("X".into(), r"a.cur,,c.ani,@nothing.dll,-1", SOURCE_SYSTEM);
        assert_eq!(s.files, ["a.cur", "", "c.ani"]);
        assert_eq!(s.label, "X");
        let s = parse_scheme("Mine".into(), &",x".repeat(20), SOURCE_USER);
        assert_eq!(s.files.len(), ROLES.len());
    }

    /// Read-only check against the real registry.
    #[test]
    fn reads_system_schemes() {
        let list = schemes();
        let aero = list.iter().find(|s| s.key == "Windows Aero").unwrap();
        assert_eq!(aero.files.len(), ROLES.len());
        assert!(aero.files[16].ends_with("aero_person.cur"), "{:?}", aero.files);
        assert!(aero.files[0].starts_with("%SystemRoot%"));
        assert_ne!(aero.label, "Windows Aero");
    }
}
