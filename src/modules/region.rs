//! Region — date, time and number formats, location, time zone and system locale.

use std::collections::HashMap;

use eframe::egui::{self, Align, Key, Layout, Popup, PopupCloseBehavior, RichText, ScrollArea, Ui, vec2};

use crate::modules::Module;
use crate::sys::{self, Hive, Job, Loader};
use crate::ui_kit::*;

const INTL: &str = r"Control Panel\International";
const GEO: &str = r"Control Panel\International\Geo";
const TIME_SERVICE: &str = r"SYSTEM\CurrentControlSet\Services\W32Time\Parameters";
const TIME_ZONE: &str = r"SYSTEM\CurrentControlSet\Control\TimeZoneInformation";

const SHORT_DATES: &[&str] = &[
    "M/d/yyyy", "M/d/yy", "MM/dd/yy", "MM/dd/yyyy", "d/M/yyyy", "d/M/yy", "dd/MM/yyyy", "dd/MM/yy", "dd-MM-yyyy",
    "dd.MM.yyyy", "dd-MMM-yy", "d MMM yyyy", "yyyy-MM-dd", "yyyy/MM/dd",
];
const LONG_DATES: &[&str] = &[
    "dddd, MMMM d, yyyy", "MMMM d, yyyy", "ddd, MMM d, yyyy", "dddd, d MMMM, yyyy", "dddd d MMMM yyyy", "d MMMM yyyy",
    "d MMMM, yyyy", "yyyy MMMM d",
];
const SHORT_TIMES: &[&str] = &["h:mm tt", "hh:mm tt", "H:mm", "HH:mm"];
const LONG_TIMES: &[&str] = &["h:mm:ss tt", "hh:mm:ss tt", "H:mm:ss", "HH:mm:ss"];
/// Registry value = position.
const WEEKDAYS: &[&str] = &["Monday", "Tuesday", "Wednesday", "Thursday", "Friday", "Saturday", "Sunday"];
const MEASURES: &[&str] = &["Metric", "U.S."];
const DIGITS: &[&str] = &["0", "1", "2", "3", "4", "5", "6", "7", "8", "9"];
const NEGATIVES: &[&str] = &["(1.1)", "-1.1", "- 1.1", "1.1-", "1.1 -"];

/// Every format value this page manages, with the constant that asks Windows for the
/// built-in value of a locale. "Reset" writes all of them.
const MANAGED: &[(&str, u32)] = &[
    ("sShortDate", 0x1F),
    ("sLongDate", 0x20),
    ("sShortTime", 0x79),
    ("sTimeFormat", 0x1003),
    ("sYearMonth", 0x1006),
    ("s1159", 0x28),
    ("s2359", 0x29),
    ("iFirstDayOfWeek", 0x100C),
    ("iMeasure", 0x0D),
    ("sDecimal", 0x0E),
    ("sThousand", 0x0F),
    ("sGrouping", 0x10),
    ("sList", 0x0C),
    ("iDigits", 0x11),
    ("iLZero", 0x12),
    ("iNegNumber", 0x1010),
    ("sNegativeSign", 0x51),
    ("sCurrency", 0x14),
    ("sMonDecimalSep", 0x16),
    ("sMonThousandSep", 0x17),
    ("sMonGrouping", 0x18),
    ("iCurrDigits", 0x19),
    ("iCurrency", 0x1B),
    ("iNegCurr", 0x1C),
];

// ---------------------------------------------------------------- Windows calls

#[link(name = "kernel32")]
unsafe extern "system" {
    fn GetLocaleInfoEx(locale: *const u16, kind: u32, out: *mut u16, len: i32) -> i32;
    fn GetDateFormatEx(
        locale: *const u16,
        flags: u32,
        time: *const std::ffi::c_void,
        format: *const u16,
        out: *mut u16,
        len: i32,
        calendar: *const u16,
    ) -> i32;
    fn GetTimeFormatEx(
        locale: *const u16,
        flags: u32,
        time: *const std::ffi::c_void,
        format: *const u16,
        out: *mut u16,
        len: i32,
    ) -> i32;
}

#[link(name = "user32")]
unsafe extern "system" {
    fn SendMessageTimeoutW(
        hwnd: isize,
        msg: u32,
        wparam: usize,
        lparam: isize,
        flags: u32,
        timeout_ms: u32,
        result: *mut usize,
    ) -> isize;
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(Some(0)).collect()
}

/// Turn the buffer of a call that returned `len` (including the final NUL) into text.
fn from_wide(buffer: &[u16], len: i32) -> Option<String> {
    let len = usize::try_from(len).ok()?.checked_sub(1)?;
    Some(String::from_utf16_lossy(buffer.get(..len)?))
}

/// The built-in value of a locale, ignoring what the user changed.
fn locale_default(locale: &str, kind: u32) -> Option<String> {
    const LOCALE_NOUSEROVERRIDE: u32 = 0x8000_0000;
    let locale = wide(locale);
    let mut out = [0u16; 128];
    // SAFETY: NUL-terminated input, and `out` is as long as we say.
    let len = unsafe { GetLocaleInfoEx(locale.as_ptr(), kind | LOCALE_NOUSEROVERRIDE, out.as_mut_ptr(), 128) };
    from_wide(&out, len)
}

/// Today or now, written with `pattern` in the words of `locale`.
fn sample(locale: &str, pattern: &str, date: bool) -> String {
    let (locale, pattern) = (wide(locale), wide(pattern));
    let mut out = [0u16; 256];
    let null = std::ptr::null();
    // SAFETY: NUL-terminated inputs, `out` is as long as we say, and a null time means "now".
    let len = unsafe {
        if date {
            GetDateFormatEx(locale.as_ptr(), 0, null, pattern.as_ptr(), out.as_mut_ptr(), 256, std::ptr::null())
        } else {
            GetTimeFormatEx(locale.as_ptr(), 0, null, pattern.as_ptr(), out.as_mut_ptr(), 256)
        }
    };
    from_wide(&out, len).unwrap_or_default()
}

/// Tell running apps that the regional formats changed. BLOCKS while windows answer.
fn broadcast_formats() {
    const HWND_BROADCAST: isize = 0xffff;
    const WM_SETTINGCHANGE: u32 = 0x1A;
    const SMTO_ABORTIFHUNG: u32 = 2;
    let area = wide("intl");
    let mut result = 0usize;
    // SAFETY: `area` is NUL-terminated and, like `result`, outlives this synchronous call.
    unsafe {
        SendMessageTimeoutW(
            HWND_BROADCAST,
            WM_SETTINGCHANGE,
            0,
            area.as_ptr() as isize,
            SMTO_ABORTIFHUNG,
            300,
            &mut result,
        );
    }
}

// ---------------------------------------------------------------- patterns

/// Rewrite the parts of a date/time pattern that are not 'quoted text'.
fn map_unquoted(pattern: &str, mut f: impl FnMut(char) -> Option<char>) -> String {
    let mut quoted = false;
    pattern
        .chars()
        .filter_map(|c| {
            if c == '\'' {
                quoted = !quoted;
                return Some(c);
            }
            if quoted { Some(c) } else { f(c) }
        })
        .collect()
}

fn unquoted_contains(pattern: &str, wanted: char) -> bool {
    let mut found = false;
    map_unquoted(pattern, |c| {
        found |= c == wanted;
        Some(c)
    });
    found
}

/// "h:mm tt" → "H:mm"
fn to_24_hour(pattern: &str) -> String {
    let out = map_unquoted(pattern, |c| match c {
        't' => None,
        'h' => Some('H'),
        c => Some(c),
    });
    out.trim().to_string()
}

/// "HH:mm" → "hh:mm tt"
fn to_12_hour(pattern: &str) -> String {
    let out = map_unquoted(pattern, |c| Some(if c == 'H' { 'h' } else { c }));
    if unquoted_contains(&out, 't') { out } else { format!("{out} tt") }
}

/// The text between the first two fields of a pattern, e.g. "/" in "d/M/yyyy".
fn separator(pattern: &str, fields: &[char]) -> Option<String> {
    let start = pattern.find(fields)?;
    let rest = pattern[start..].trim_start_matches(fields);
    let end = rest.find(fields)?;
    Some(rest[..end].replace('\'', ""))
}

/// Older programs read these simple values instead of the full patterns.
fn legacy_values(name: &str, pattern: &str) -> Vec<(&'static str, String)> {
    let mut out = Vec::new();
    match name {
        "sShortDate" => {
            if let Some(s) = separator(pattern, &['d', 'M', 'y']) {
                out.push(("sDate", s));
            }
            let order = match pattern.chars().find(|c| "dMy".contains(*c)) {
                Some('M') => "0",
                Some('d') => "1",
                _ => "2",
            };
            out.push(("iDate", order.into()));
        }
        "sTimeFormat" => {
            if let Some(s) = separator(pattern, &['h', 'H', 'm', 's']) {
                out.push(("sTime", s));
            }
            let flag = |on: bool| if on { "1".to_string() } else { "0".to_string() };
            out.push(("iTime", flag(unquoted_contains(pattern, 'H'))));
            out.push(("iTLZero", flag(pattern.contains("hh") || pattern.contains("HH"))));
            out.push(("iTimePrefix", flag(pattern.trim_start().starts_with('t'))));
        }
        _ => {}
    }
    out
}

/// Save one format value together with the older values that follow from it.
fn write_format(name: &str, value: &str) -> bool {
    let mut saved = sys::reg_set_string(Hive::User, INTL, name, value);
    for (name, value) in legacy_values(name, value) {
        saved &= sys::reg_set_string(Hive::User, INTL, name, &value);
    }
    saved
}

fn write_defaults(locale: &str) -> Result<(), String> {
    for (name, kind) in MANAGED {
        if let Some(value) = locale_default(locale, *kind)
            && !write_format(name, &value)
        {
            return Err("Windows did not allow the formats to be changed".into());
        }
    }
    Ok(())
}

/// Switch to a locale and to its standard formats. Set-Culture alone can leave
/// customised patterns behind when the locale stays the same.
fn apply_culture(locale: &str) -> Result<(), String> {
    sys::ps_result(&format!("Set-Culture -CultureInfo '{}'", sys::psq(locale)))?;
    write_defaults(locale)?;
    broadcast_formats();
    Ok(())
}

// ---------------------------------------------------------------- editable symbols

struct Symbol {
    name: &'static str,
    label: &'static str,
    desc: &'static str,
    max: usize,
    can_be_empty: bool,
    digits_ok: bool,
}

const fn symbol(name: &'static str, label: &'static str, desc: &'static str, max: usize) -> Symbol {
    Symbol { name, label, desc, max, can_be_empty: false, digits_ok: false }
}

const NUMBER_SYMBOLS: &[Symbol] = &[
    symbol("sDecimal", "Decimal symbol", "Between whole numbers and decimals", 3),
    Symbol { can_be_empty: true, ..symbol("sThousand", "Digit grouping symbol", "Between groups of thousands", 3) },
    symbol("sCurrency", "Currency symbol", "Shown with amounts of money", 12),
    symbol("sList", "List separator", "Between columns in CSV files and Excel formulas", 3),
];
const TIME_SYMBOLS: &[Symbol] = &[
    Symbol { can_be_empty: true, digits_ok: true, ..symbol("s1159", "AM symbol", "Used with the 12-hour clock", 14) },
    Symbol { can_be_empty: true, digits_ok: true, ..symbol("s2359", "PM symbol", "Used with the 12-hour clock", 14) },
];

impl Symbol {
    fn check(&self, text: &str, formats: &Formats) -> Result<(), String> {
        let clash = match self.name {
            "sDecimal" => formats.get("sThousand"),
            "sThousand" => formats.get("sDecimal"),
            _ => "",
        };
        if text.is_empty() && !self.can_be_empty {
            Err("This cannot be empty".into())
        } else if text.chars().count() > self.max {
            Err(format!("Use at most {} characters", self.max))
        } else if text.chars().any(|c| c.is_control() || (!self.digits_ok && c.is_numeric())) {
            Err("Digits are not allowed here".into())
        } else if !text.is_empty() && text == clash {
            Err("The decimal and grouping symbols must be different".into())
        } else {
            Ok(())
        }
    }
}

/// Blanks would look like a missing value, so name them.
fn blank_name(s: &str) -> Option<&'static str> {
    if s.is_empty() {
        Some("None")
    } else if s.trim().is_empty() {
        Some("A space")
    } else {
        None
    }
}

// ---------------------------------------------------------------- current settings

/// Patterns offered in a menu, with today's date or time next to each.
struct Patterns {
    name: &'static str,
    values: Vec<String>,
    labels: Vec<String>,
    selected: usize,
}

impl Patterns {
    fn new(name: &'static str, common: &[&str], current: &str, locale: &str, date: bool) -> Self {
        let mut values: Vec<String> = common.iter().map(|s| s.to_string()).collect();
        let selected = values.iter().position(|v| v == current).unwrap_or_else(|| {
            values.insert(0, current.to_string());
            0
        });
        let labels = values.iter().map(|v| format!("{}   ({v})", sample(locale, v, date))).collect();
        Self { name, values, labels, selected }
    }
}

/// Format settings stored in the registry (instant to read).
struct Formats {
    values: HashMap<&'static str, String>,
    locale: String,
    dates: [Patterns; 2],
    times: [Patterns; 2],
    clock_24: bool,
    /// Text being typed for each symbol.
    edits: HashMap<&'static str, String>,
}

impl Formats {
    fn read() -> Self {
        let raw = |name: &str| sys::reg_string(Hive::User, INTL, name).unwrap_or_default();
        let values: HashMap<&'static str, String> = MANAGED.iter().map(|(name, _)| (*name, raw(name))).collect();
        let locale = raw("LocaleName");
        let patterns = |name, common, date| Patterns::new(name, common, &values[name], &locale, date);
        Self {
            dates: [patterns("sShortDate", SHORT_DATES, true), patterns("sLongDate", LONG_DATES, true)],
            times: [patterns("sShortTime", SHORT_TIMES, false), patterns("sTimeFormat", LONG_TIMES, false)],
            clock_24: unquoted_contains(&values["sTimeFormat"], 'H'),
            edits: NUMBER_SYMBOLS.iter().chain(TIME_SYMBOLS).map(|s| (s.name, values[s.name].clone())).collect(),
            values,
            locale,
        }
    }

    fn get(&self, name: &str) -> &str {
        self.values.get(name).map_or("", String::as_str)
    }

    /// Position in a menu for values stored as a small number.
    fn index(&self, name: &str) -> usize {
        self.get(name).trim().parse().unwrap_or(usize::MAX)
    }
}

/// `key=value` lines printed by a PowerShell script.
struct Info(Vec<(String, String)>);

impl Info {
    fn load(script: &str) -> Self {
        let out = sys::ps(script);
        Self(
            out.lines()
                .filter_map(|l| l.trim_end().split_once('='))
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .collect(),
        )
    }

    fn find<'a>(&'a self, key: &'a str) -> Option<&'a str> {
        self.all(key).next()
    }

    fn get<'a>(&'a self, key: &'a str) -> &'a str {
        self.find(key).unwrap_or("—")
    }

    fn all<'a>(&'a self, key: &'a str) -> impl Iterator<Item = &'a str> {
        self.0.iter().filter(move |(k, v)| k == key && !v.trim().is_empty()).map(|(_, v)| v.as_str())
    }
}

/// A new process always sees the current formats, exactly like any app started now.
fn load_examples() -> Info {
    Info::load(
        "$d=Get-Date;\
         'format='+[cultureinfo]::CurrentCulture.EnglishName;\
         'longdate='+(Get-Date $d -Format D);\
         'shortdate='+(Get-Date $d -Format d);\
         'longtime='+(Get-Date $d -Format T);\
         'shorttime='+(Get-Date $d -Format t);\
         'number='+(1234567.891).ToString('N');\
         'negative='+(-1234.5).ToString('N');\
         'currency='+(1234.5).ToString('C')",
    )
}

fn load_system() -> Info {
    Info::load(
        "'home='+(Get-WinHomeLocation).HomeLocation;\
         $z=Get-TimeZone;'timezone='+$z.DisplayName;'zoneid='+$z.Id;'zonedst='+$z.SupportsDaylightSavingTime;\
         'display='+(Get-UICulture).EnglishName;\
         foreach($l in (Get-WinUserLanguageList)){'language='+$l.EnglishName+' ('+$l.LanguageTag+')'};\
         'system='+(Get-WinSystemLocale).EnglishName;\
         'systemid='+(Get-WinSystemLocale).Name",
    )
}

/// Everything the searchable menus offer, as (identifier, display name).
#[derive(Default)]
struct Lists {
    cultures: Vec<(String, String)>,
    countries: Vec<(String, String)>,
    zones: Vec<(String, String)>,
}

fn load_lists() -> Lists {
    let out = sys::ps(
        "$c=[Globalization.CultureInfo]::GetCultures('SpecificCultures')|sort EnglishName;\
         $c|%{'c|'+$_.Name+'|'+$_.EnglishName};\
         $c|%{try{[Globalization.RegionInfo]::new($_.Name)}catch{}}|sort GeoId -Unique|sort EnglishName|\
         %{'g|'+$_.GeoId+'|'+$_.EnglishName};\
         Get-TimeZone -ListAvailable|%{'z|'+$_.Id+'|'+$_.DisplayName}",
    );
    let mut lists = Lists::default();
    for line in out.lines() {
        let mut parts = line.trim().splitn(3, '|');
        let (Some(kind), Some(id), Some(name)) = (parts.next(), parts.next(), parts.next()) else { continue };
        let list = match kind {
            "c" => &mut lists.cultures,
            "g" => &mut lists.countries,
            "z" => &mut lists.zones,
            _ => continue,
        };
        list.push((id.to_string(), name.to_string()));
    }
    lists
}

// ---------------------------------------------------------------- widgets

/// Button that opens a searchable list. Returns the item the user picked.
/// While `items` is still loading, only the current choice is shown.
fn search_menu(
    ui: &mut Ui,
    current: &str,
    query: &mut String,
    items: Option<&Vec<(String, String)>>,
) -> Option<(String, String)> {
    const ROW: f32 = 26.0;
    let short: String = if current.chars().count() > 42 {
        current.chars().take(40).chain(['…']).collect()
    } else {
        current.to_string()
    };
    let Some(items) = items else {
        ui.spinner();
        let color = pal(ui).text2;
        ui.colored_label(color, short);
        return None;
    };
    let opener = button(ui, &format!("{short}  {}", icons::CARET_DOWN));
    if opener.clicked() {
        query.clear();
    }
    let mut picked = None;
    Popup::menu(&opener).close_behavior(PopupCloseBehavior::CloseOnClickOutside).width(340.0).show(|ui| {
        ui.set_width(340.0);
        let field = search_field(ui, query, "Search");
        if opener.clicked() {
            field.request_focus();
        }
        ui.add_space(4.0);
        let wanted = query.trim().to_lowercase();
        let found: Vec<_> = items
            .iter()
            .filter(|(id, name)| name.to_lowercase().contains(&wanted) || id.to_lowercase().contains(&wanted))
            .collect();
        if found.is_empty() {
            let color = pal(ui).text2;
            ui.label(RichText::new("No matches").color(color));
        }
        ui.spacing_mut().item_spacing.y = 0.0;
        ui.spacing_mut().button_padding.y = 0.0;
        ScrollArea::vertical().max_height(280.0).auto_shrink([false, true]).show_rows(ui, ROW, found.len(), |ui, rows| {
            for item in &found[rows] {
                let row = egui::Button::selectable(item.1 == current, item.1.as_str()).truncate();
                if ui.add(row.min_size(vec2(0.0, ROW))).clicked() {
                    picked = Some((*item).clone());
                    ui.close();
                }
            }
        });
    });
    picked
}

/// Menu of patterns. Returns the newly chosen one.
fn pattern_row(ui: &mut Ui, label: &str, patterns: &mut Patterns) -> Option<(&'static str, String)> {
    let labels: Vec<&str> = patterns.labels.iter().map(String::as_str).collect();
    dropdown_row(ui, label, "", &mut patterns.selected, &labels)
        .then(|| (patterns.name, patterns.values[patterns.selected].clone()))
}

// ---------------------------------------------------------------- page

enum Action {
    Culture { id: String, name: String },
    ResetFormats,
    SystemLocale { id: String, name: String },
    StopClockSync,
}

pub struct Page {
    formats: Formats,
    examples: Loader<Info>,
    system: Loader<Info>,
    lists: Loader<Lists>,
    /// Text in the search box of the open menu (only one can be open).
    menu_query: String,
    banner: Banner,
    job: Job,
    confirm: Confirm<Action>,
}

pub fn new() -> Box<dyn Module> {
    Box::new(Page {
        formats: Formats::read(),
        examples: Loader::new(load_examples),
        system: Loader::new(load_system),
        lists: Loader::new(load_lists),
        menu_query: String::new(),
        banner: Banner::default(),
        job: Job::default(),
        confirm: Confirm::default(),
    })
}

impl Page {
    /// Re-read the formats but keep what the user is typing in other boxes.
    fn reload_formats(&mut self) {
        let old = std::mem::replace(&mut self.formats, Formats::read());
        for (name, text) in old.edits {
            if old.values.get(name) != Some(&text) {
                self.formats.edits.insert(name, text);
            }
        }
        self.examples.reload(load_examples);
    }

    /// Save format values right away (no administrator needed) and show the result.
    fn save(&mut self, changes: &[(&'static str, String)]) {
        // Not `all`: that would stop at the first failure.
        let failed = changes.iter().filter(|(name, value)| !write_format(name, value)).count();
        if failed == 0 {
            self.banner.ok("Saved. Open apps may need a restart to notice");
        } else {
            self.banner.err("Windows did not allow that change");
        }
        std::thread::spawn(broadcast_formats);
        self.reload_formats();
    }

    fn examples(&mut self, ui: &mut Ui) {
        let updating = self.examples.is_loading();
        section(ui, "Examples", |ui| {
            let Some(e) = self.examples.get(ui) else {
                loading(ui, "Preparing examples…");
                return;
            };
            item_row(ui, icons::GLOBE, e.get("format"), "Regional format", |ui| {
                if updating {
                    ui.spinner();
                }
            });
            row(ui, "Date", &format!("{}  ·  {}", e.get("shortdate"), e.get("longdate")));
            row(ui, "Time", &format!("{}  ·  {}", e.get("shorttime"), e.get("longtime")));
            row(ui, "Numbers", &format!("{}  ·  {}", e.get("number"), e.get("negative")));
            row(ui, "Currency", e.get("currency"));
        });
    }

    fn regional_format(&mut self, ui: &mut Ui) {
        let busy = self.job.busy();
        let locale = &self.formats.locale;
        let mut ask = None;
        section(ui, "Regional format", |ui| {
            row_with(ui, "Format", "Standard formats of a language and country", |ui| {
                let cultures = self.lists.get(ui).map(|l| &l.cultures);
                let named = cultures.and_then(|c| c.iter().find(|(id, _)| id == locale));
                let current = named.map_or(locale.as_str(), |c| &c.1);
                ui.add_enabled_ui(!busy, |ui| {
                    if let Some((id, name)) = search_menu(ui, current, &mut self.menu_query, cultures) {
                        ask = Some(Action::Culture { id, name });
                    }
                });
            });
            row_with(ui, "Customised formats", "Go back to the standard formats of this region", |ui| {
                if ui.add_enabled_ui(!busy, |ui| button(ui, "Reset formats…").clicked()).inner {
                    ask = Some(Action::ResetFormats);
                }
            });
        });
        match ask {
            Some(Action::Culture { id, name }) => {
                let body = format!(
                    "Dates, times, numbers and currency will use the standard formats of {name}. \
                     Formats you customised below are replaced."
                );
                self.confirm.ask("Change the regional format?", &body, "Change", false, Action::Culture { id, name });
            }
            Some(action) => {
                let body = format!(
                    "Every date, time and number format goes back to the standard for {}. Your own choices are replaced.",
                    self.formats.locale
                );
                self.confirm.ask("Reset formats?", &body, "Reset", true, action);
            }
            None => {}
        }
    }

    fn dates_and_times(&mut self, ui: &mut Ui) {
        let mut changes: Vec<(&'static str, String)> = Vec::new();
        section(ui, "Dates and times", |ui| {
            let f = &mut self.formats;
            changes.extend(pattern_row(ui, "Short date", &mut f.dates[0]));
            changes.extend(pattern_row(ui, "Long date", &mut f.dates[1]));
            changes.extend(pattern_row(ui, "Short time", &mut f.times[0]));
            changes.extend(pattern_row(ui, "Long time", &mut f.times[1]));
            let mut on = f.clock_24;
            if toggle_row(ui, "24-hour clock", "For example 17:30 instead of 5:30", &mut on) {
                let convert = if on { to_24_hour } else { to_12_hour };
                for name in ["sShortTime", "sTimeFormat"] {
                    changes.push((name, convert(f.get(name))));
                }
            }
            if !f.clock_24 {
                changes.extend(symbol_rows(ui, TIME_SYMBOLS, f));
            }
            let mut day = f.index("iFirstDayOfWeek");
            if dropdown_row(ui, "First day of week", "", &mut day, WEEKDAYS) {
                changes.push(("iFirstDayOfWeek", day.to_string()));
            }
        });
        if !changes.is_empty() {
            self.save(&changes);
        }
    }

    fn numbers(&mut self, ui: &mut Ui) {
        let mut changes: Vec<(&'static str, String)> = Vec::new();
        section(ui, "Numbers and units", |ui| {
            let f = &mut self.formats;
            changes.extend(symbol_rows(ui, NUMBER_SYMBOLS, f));
            let mut menu = |ui: &mut Ui, label: &str, name: &'static str, options: &[&str]| {
                let mut selected = f.index(name);
                if dropdown_row(ui, label, "", &mut selected, options) {
                    changes.push((name, selected.to_string()));
                }
            };
            menu(ui, "Digits after the decimal", "iDigits", DIGITS);
            menu(ui, "Negative numbers", "iNegNumber", NEGATIVES);
            menu(ui, "Measurement system", "iMeasure", MEASURES);
            let mut zero = f.get("iLZero") != "0";
            if toggle_row(ui, "Show leading zero", "0.7 instead of .7", &mut zero) {
                changes.push(("iLZero", u8::from(zero).to_string()));
            }
        });
        if !changes.is_empty() {
            self.save(&changes);
        }
    }

    fn location(&mut self, ui: &mut Ui) {
        let busy = self.job.busy();
        let mut chosen = None;
        section(ui, "Location", |ui| {
            row_with(ui, "Country or region", "Apps may use this for local content", |ui| {
                let home = self.system.get(ui).and_then(|s| s.find("home")).map(str::to_string);
                let geo = |name: &str| sys::reg_string(Hive::User, GEO, name).filter(|v| !v.is_empty());
                let current = home.or_else(|| geo("Name")).unwrap_or_else(|| "—".into());
                let countries = self.lists.get(ui).map(|l| &l.countries);
                ui.add_enabled_ui(!busy, |ui| {
                    chosen = search_menu(ui, &current, &mut self.menu_query, countries);
                });
            });
        });
        if let Some((id, name)) = chosen
            && let Ok(id) = id.parse::<u32>()
        {
            self.job.start("Changing your country or region…", move || {
                sys::ps_result(&format!("Set-WinHomeLocation -GeoId {id}"))
                    .map(|_| format!("Country or region set to {name}"))
            });
        }
    }

    fn clock(&mut self, ui: &mut Ui) {
        let busy = self.job.busy();
        // The id for tzutil and what to say when it worked.
        let mut zone: Option<(String, String)> = None;
        let (mut sync_now, mut auto): (bool, Option<bool>) = (false, None);
        section(ui, "Time zone and clock", |ui| {
            let Some(s) = self.system.get(ui) else {
                loading(ui, "Reading time settings…");
                return;
            };
            let id = s.get("zoneid");
            row_with(ui, "Time zone", "", |ui| {
                let zones = self.lists.get(ui).map(|l| &l.zones);
                ui.add_enabled_ui(!busy, |ui| {
                    zone = search_menu(ui, s.get("timezone"), &mut self.menu_query, zones)
                        .map(|(id, name)| (id, format!("Time zone set to {name}")));
                });
            });
            if s.get("zonedst") == "True" {
                let off = sys::reg_u32(Hive::Machine, TIME_ZONE, "DynamicDaylightTimeDisabled") == Some(1);
                let mut on = !off;
                let changed = ui
                    .add_enabled_ui(!busy, |ui| {
                        toggle_row(ui, "Adjust for daylight saving time", "Change the clock automatically", &mut on)
                    })
                    .inner;
                if changed {
                    zone = Some(if on {
                        (id.to_string(), "Daylight saving time is on".into())
                    } else {
                        (format!("{id}_dstoff"), "Daylight saving time is off".into())
                    });
                }
            } else {
                row(ui, "Daylight saving time", "Not used in this time zone");
            }

            let service = sys::reg_string(Hive::Machine, TIME_SERVICE, "Type").unwrap_or_default();
            if service.eq_ignore_ascii_case("NT5DS") {
                // Company PCs follow their domain; switching that off could break sign-in.
                row_with(ui, "Set time automatically", "The clock follows your company network", |ui| {
                    let color = pal(ui).text2;
                    badge(ui, "Managed by your organization", color);
                });
            } else {
                row_with(ui, "Set time automatically", "Keep the clock right using an internet time server", |ui| {
                    let mut on = !service.eq_ignore_ascii_case("NoSync");
                    if ui.add_enabled_ui(!busy, |ui| toggle(ui, &mut on).changed()).inner {
                        auto = Some(on);
                    }
                    admin_badge(ui);
                });
            }
            row_with(ui, "Synchronise the clock", "Check the time server and correct the clock now", |ui| {
                sync_now = ui.add_enabled_ui(!busy, |ui| button(ui, "Sync now").clicked()).inner;
                admin_badge(ui);
            });
        });

        if let Some((id, message)) = zone {
            self.job.start("Changing the time zone…", move || {
                sys::run_result("tzutil.exe", &["/s", &id])
                    .map(|_| message)
                    .map_err(|e| format!("Windows did not change the time zone: {}", e.lines().next().unwrap_or("")))
            });
        } else if sync_now {
            self.job.start("Synchronising the clock…", || {
                sys::ps_elevated(
                    "if((Get-Service w32time).Status -ne 'Running'){Start-Service w32time}\r\n\
                     $o=& w32tm.exe /resync | Where-Object {$_.Trim()}\r\n\
                     if($LASTEXITCODE -ne 0){throw ($o | Select-Object -Last 1)}",
                )
                .map(|_| "The clock is synchronised".into())
            });
        } else if auto == Some(true) {
            self.set_clock_sync(true);
        } else if auto == Some(false) {
            self.confirm.ask(
                "Stop setting the time automatically?",
                "The clock of this PC will slowly drift. A wrong time can cause sign-in and website errors.",
                "Stop",
                true,
                Action::StopClockSync,
            );
        }
    }

    fn set_clock_sync(&mut self, on: bool) {
        let kind = if on { "NTP" } else { "NoSync" };
        self.job.start("Changing clock settings…", move || {
            sys::ps_elevated(&format!(
                "Set-ItemProperty -LiteralPath 'HKLM:\\{TIME_SERVICE}' -Name Type -Value '{kind}'\r\n\
                 if((Get-Service w32time).Status -ne 'Running'){{Start-Service w32time}}\r\n\
                 $o=& w32tm.exe /config /update | Where-Object {{$_.Trim()}}\r\n\
                 if($LASTEXITCODE -ne 0){{throw ($o | Select-Object -Last 1)}}"
            ))
            .map(|_| if on { "The clock is set automatically".into() } else { "Automatic time is off".into() })
        });
    }

    fn languages(&mut self, ui: &mut Ui) {
        let busy = self.job.busy();
        let mut ask = None;
        section(ui, "Languages", |ui| {
            let Some(s) = self.system.get(ui) else {
                loading(ui, "Reading language settings…");
                return;
            };
            row(ui, "Windows display language", s.get("display"));
            row(ui, "Preferred languages", &s.all("language").collect::<Vec<_>>().join(", "));
            row_with(ui, "System locale", "For older apps that don't support Unicode", |ui| {
                let cultures = self.lists.get(ui).map(|l| &l.cultures);
                ui.add_enabled_ui(!busy, |ui| {
                    ask = search_menu(ui, s.get("system"), &mut self.menu_query, cultures)
                        .filter(|(id, _)| id != s.get("systemid"));
                });
                admin_badge(ui);
            });
        });
        if let Some((id, name)) = ask {
            let body = format!(
                "Older apps will use {name} for their text, for everyone on this PC. Apps made for another language \
                 may show wrong characters. Restart the PC to finish."
            );
            self.confirm.ask("Change the system locale?", &body, "Change", true, Action::SystemLocale { id, name });
        }
    }

    fn run(&mut self, action: Action) {
        match action {
            Action::Culture { id, name } => {
                self.job.start("Changing the regional format…", move || {
                    apply_culture(&id).map(|_| format!("Regional format changed to {name}"))
                });
            }
            Action::ResetFormats => {
                let locale = self.formats.locale.clone();
                self.job.start("Resetting formats…", move || {
                    apply_culture(&locale).map(|_| "Formats are back to the standard".into())
                });
            }
            Action::SystemLocale { id, name } => {
                self.job.start("Changing the system locale…", move || {
                    sys::ps_elevated(&format!("Set-WinSystemLocale -SystemLocale '{}'", sys::psq(&id)))
                        .map(|_| format!("System locale changed to {name}. Restart the PC to finish"))
                });
            }
            Action::StopClockSync => self.set_clock_sync(false),
        }
    }
}

/// Text boxes for symbols, each with an Apply button while it differs from Windows.
/// Returns the values the user applied.
fn symbol_rows(ui: &mut Ui, symbols: &'static [Symbol], formats: &mut Formats) -> Vec<(&'static str, String)> {
    let mut applied = Vec::new();
    for symbol in symbols {
        let mut text = formats.edits.remove(symbol.name).unwrap_or_default();
        let changed = text != formats.get(symbol.name);
        let check = symbol.check(&text, formats);
        let desc = match (&check, blank_name(&text)) {
            (Err(why), _) if changed => why.clone(),
            (_, Some(blank)) => format!("{} · now: {}", symbol.desc, blank.to_lowercase()),
            _ => symbol.desc.to_string(),
        };
        row_with(ui, symbol.label, &desc, |ui| {
            // Without a fixed height the box would stretch to fill the row.
            let field = ui
                .allocate_ui_with_layout(vec2(96.0, 28.0), Layout::left_to_right(Align::Center), |ui| {
                    text_field(ui, &mut text, "", 80.0)
                })
                .inner;
            if changed {
                let enter = field.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter));
                let apply = ui.add_enabled_ui(check.is_ok(), |ui| primary_button(ui, "Apply").clicked()).inner;
                if check.is_ok() && (apply || enter) {
                    applied.push((symbol.name, text.clone()));
                }
                if button(ui, "Undo").clicked() {
                    text = formats.get(symbol.name).to_string();
                }
            }
        });
        formats.edits.insert(symbol.name, text);
    }
    applied
}

impl Module for Page {
    fn ui(&mut self, ui: &mut Ui) {
        if self.banner.track(ui, &mut self.job).is_some() {
            self.formats = Formats::read();
            self.examples.reload(load_examples);
            self.system.reload(load_system);
        }

        self.examples(ui);
        self.regional_format(ui);
        self.dates_and_times(ui);
        self.numbers(ui);
        self.location(ui);
        self.clock(ui);
        self.languages(ui);

        section(ui, "Related settings", |ui| {
            if nav_row(ui, icons::CALENDAR_BLANK, "Region dialog", "Type your own date and time patterns") {
                sys::open("intl.cpl");
            }
            if nav_row(ui, icons::TRANSLATE, "Language & region", "Add languages or a keyboard") {
                sys::open("ms-settings:regionlanguage");
            }
            if nav_row(ui, icons::CLOCK, "Date & time", "Set the clock by hand") {
                sys::open("ms-settings:dateandtime");
            }
            if nav_row(ui, icons::GEAR, "Administrative language settings", "Welcome screen and new user accounts") {
                sys::spawn("control.exe", &["intl.cpl,,1"]);
            }
        });

        if let Some(action) = self.confirm.show(ui) {
            self.run(action);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clock_patterns() {
        assert_eq!(to_24_hour("h:mm:ss tt"), "H:mm:ss");
        assert_eq!(to_24_hour("tt h:mm"), "H:mm");
        assert_eq!(to_12_hour("H:mm"), "h:mm tt");
        assert_eq!(to_12_hour("h:mm tt"), "h:mm tt");
        assert_eq!(to_24_hour("hh 'h' mm"), "HH 'h' mm");
        assert!(!unquoted_contains("h 'H' mm", 'H'));
    }

    #[test]
    fn older_values() {
        let get = |name, pattern| legacy_values(name, pattern);
        assert_eq!(get("sShortDate", "dd-MM-yyyy"), [("sDate", "-".to_string()), ("iDate", "1".to_string())]);
        assert_eq!(get("sShortDate", "yyyy/MM/dd")[1].1, "2");
        let time: Vec<String> = get("sTimeFormat", "HH:mm:ss").into_iter().map(|(_, v)| v).collect();
        assert_eq!(time, [":", "1", "1", "0"]);
        let time: Vec<String> = get("sTimeFormat", "h:mm:ss tt").into_iter().map(|(_, v)| v).collect();
        assert_eq!(time, [":", "0", "0", "0"]);
    }

    /// Checks the locale constants against the well-known en-US and th-TH formats.
    #[test]
    fn built_in_formats() {
        let get = |locale: &str, name: &str| {
            let kind = MANAGED.iter().find(|(n, _)| *n == name).unwrap().1;
            locale_default(locale, kind).unwrap()
        };
        for (name, value) in [
            ("sShortDate", "M/d/yyyy"),
            ("sLongDate", "dddd, MMMM d, yyyy"),
            ("sShortTime", "h:mm tt"),
            ("sTimeFormat", "h:mm:ss tt"),
            ("sYearMonth", "MMMM yyyy"),
            ("s1159", "AM"),
            ("s2359", "PM"),
            ("iFirstDayOfWeek", "6"),
            ("iMeasure", "1"),
            ("sDecimal", "."),
            ("sThousand", ","),
            ("sGrouping", "3;0"),
            ("sList", ","),
            ("iDigits", "2"),
            ("iLZero", "1"),
            ("iNegNumber", "1"),
            ("sNegativeSign", "-"),
            ("sCurrency", "$"),
            ("sMonDecimalSep", "."),
            ("sMonThousandSep", ","),
            ("sMonGrouping", "3;0"),
            ("iCurrDigits", "2"),
            ("iCurrency", "0"),
        ] {
            assert_eq!(get("en-US", name), value, "{name}");
        }
        assert_eq!(get("th-TH", "sCurrency"), "฿");
        assert_eq!(get("th-TH", "iMeasure"), "0");
        assert!(!sample("en-US", "dddd, MMMM d, yyyy", true).is_empty());
        assert!(sample("en-US", "h:mm tt", false).ends_with('M'));
    }

    #[test]
    fn lists_are_complete() {
        let lists = load_lists();
        assert!(lists.cultures.len() > 300 && lists.countries.len() > 150 && lists.zones.len() > 100);
        assert!(lists.countries.iter().any(|(id, name)| id == "227" && name == "Thailand"));
        assert!(lists.zones.iter().any(|(id, _)| id == "SE Asia Standard Time"));
    }
}
