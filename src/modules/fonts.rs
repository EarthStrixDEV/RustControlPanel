//! Fonts — browse, preview, install and remove typefaces.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use eframe::egui::{
    self, Color32, CornerRadius, FontData, FontDefinitions, FontFamily, FontId, Frame, Margin, RichText, Sense, Ui,
    epaint::text::{FontInsert, FontPriority, Fonts, InsertFontFamily, TextOptions},
};
use winreg::RegKey;
use winreg::enums::{HKEY_CURRENT_USER, KEY_SET_VALUE};

use crate::modules::Module;
use crate::sys::{self, Hive, Job, Loader};
use crate::ui_kit::*;

const FONTS: &str = r"SOFTWARE\Microsoft\Windows NT\CurrentVersion\Fonts";
/// Rows shown before the user searches or asks for everything.
const FIRST_ROWS: usize = 30;
const MAX_ROWS: usize = 400;

/// Each loaded preview keeps its font file in memory, so start over at this many.
const MAX_PREVIEWS: usize = 30;
const PREVIEW_PREFIX: &str = "preview:";
const PANGRAM: &str = "The quick brown fox jumps over the lazy dog";
const DIGITS: &str = "0123456789 (!?&@%)";
const THAI: &str = "สวัสดี ภาษาไทย";

/// Windows and many apps draw their own text with these; every font whose name starts so stays.
const CORE_PREFIXES: &[&str] =
    &["Segoe UI", "Segoe MDL2", "Segoe Fluent", "Segoe Icons", "Marlett", "Microsoft Sans Serif", "Leelawadee UI"];
/// Same, but only the family itself: "Arial Bold" is core, "Arial Narrow" is not.
const CORE_FAMILIES: &[&str] = &["Tahoma", "Arial", "Times New Roman", "Courier New", "Consolas", "Calibri"];
const STYLE_WORDS: &[&str] = &["Regular", "Bold", "Italic", "Light", "Black"];

// ---------------------------------------------------------------- Windows font table

#[link(name = "gdi32")]
unsafe extern "system" {
    fn AddFontResourceW(path: *const u16) -> i32;
    fn RemoveFontResourceW(path: *const u16) -> i32;
}

#[link(name = "user32")]
unsafe extern "system" {
    fn SendNotifyMessageW(hwnd: *mut std::ffi::c_void, msg: u32, wparam: usize, lparam: isize) -> i32;
}

fn wide(path: &Path) -> Vec<u16> {
    use std::os::windows::ffi::OsStrExt;
    path.as_os_str().encode_wide().chain(Some(0)).collect()
}

/// Make a font usable right away. False when Windows does not accept the file.
fn load_font(path: &Path) -> bool {
    let path = wide(path);
    // SAFETY: `path` is a NUL-terminated UTF-16 string that outlives the call.
    unsafe { AddFontResourceW(path.as_ptr()) > 0 }
}

/// Take a font out of use so that its file can be deleted.
fn unload_font(path: &Path) {
    let path = wide(path);
    // It can have been added several times; Windows counts every one.
    for _ in 0..20 {
        // SAFETY: `path` is a NUL-terminated UTF-16 string that outlives the call.
        if unsafe { RemoveFontResourceW(path.as_ptr()) } == 0 {
            break;
        }
    }
}

/// Tell running apps that the list of fonts changed.
fn notify_fonts_changed() {
    const HWND_BROADCAST: usize = 0xffff;
    const WM_FONTCHANGE: u32 = 0x1D;
    // SAFETY: plain values only; the call does not wait for the receiving windows.
    unsafe { SendNotifyMessageW(HWND_BROADCAST as *mut _, WM_FONTCHANGE, 0, 0) };
}

fn system_dir() -> PathBuf {
    PathBuf::from(std::env::var_os("WINDIR").unwrap_or_else(|| r"C:\Windows".into())).join("Fonts")
}

fn user_dir() -> Option<PathBuf> {
    Some(PathBuf::from(std::env::var_os("LOCALAPPDATA")?).join(r"Microsoft\Windows\Fonts"))
}

fn is_inside(path: &Path, dir: &Path) -> bool {
    path.parent().is_some_and(|p| p.as_os_str().eq_ignore_ascii_case(dir.as_os_str()))
}

// ---------------------------------------------------------------- font files

fn u16_at(data: &[u8], at: usize) -> Option<usize> {
    Some(u16::from_be_bytes(data.get(at..at + 2)?.try_into().ok()?).into())
}

fn u32_at(data: &[u8], at: usize) -> Option<usize> {
    usize::try_from(u32::from_be_bytes(data.get(at..at + 4)?.try_into().ok()?)).ok()
}

/// Full name (for example "Arial Bold Italic") of the face that starts at `start`.
fn face_name(data: &[u8], start: usize) -> Option<String> {
    let tables = u16_at(data, start + 4)?;
    let record = (0..tables).map(|i| start + 12 + i * 16).find(|&at| data.get(at..at + 4) == Some(b"name"))?;
    let table = u32_at(data, record + 8)?;
    let strings = table + u16_at(data, table + 4)?;
    let mut best: Option<(u8, String)> = None;
    for i in 0..u16_at(data, table + 2)? {
        let at = table + 6 + i * 12;
        let (platform, language, id) = (u16_at(data, at)?, u16_at(data, at + 4)?, u16_at(data, at + 6)?);
        if platform != 3 {
            continue; // every font Windows accepts has names for Windows
        }
        let score = match (id, language) {
            (4, 0x409) => 4,
            (4, _) => 3,
            (1, 0x409) => 2,
            (1, _) => 1,
            _ => continue,
        };
        if best.as_ref().is_some_and(|(s, _)| *s >= score) {
            continue;
        }
        let from = strings + u16_at(data, at + 10)?;
        let bytes = data.get(from..from + u16_at(data, at + 8)?)?;
        let units: Vec<u16> = bytes.chunks_exact(2).map(|b| u16::from_be_bytes([b[0], b[1]])).collect();
        let name = String::from_utf16_lossy(&units).replace(char::is_control, "").trim().to_string();
        if !name.is_empty() {
            best = Some((score, name));
        }
    }
    best.map(|(_, name)| name)
}

/// The name Windows registers a font file under, e.g. "Cambria & Cambria Math (TrueType)".
fn registry_name(data: &[u8]) -> Option<String> {
    let starts = match data.get(..4)? {
        b"ttcf" => (0..u32_at(data, 8)?.min(64)).map(|i| u32_at(data, 12 + i * 4)).collect::<Option<Vec<_>>>()?,
        b"OTTO" | b"true" | [0, 1, 0, 0] => vec![0],
        _ => return None,
    };
    let first = *starts.first()?;
    let kind = if data.get(first..first + 4)? == b"OTTO" { "OpenType" } else { "TrueType" };
    let mut names: Vec<String> = Vec::new();
    for start in starts {
        let name = face_name(data, start)?;
        if !names.contains(&name) {
            names.push(name);
        }
    }
    Some(format!("{} ({kind})", names.join(" & ")))
}

/// `dir\file`, or `dir\file-2` and so on when that is taken.
fn free_path(dir: &Path, file: &str) -> PathBuf {
    let (stem, ext) = file.rsplit_once('.').unwrap_or((file, "ttf"));
    std::iter::once(dir.join(file))
        .chain((2..).map(|n| dir.join(format!("{stem}-{n}.{ext}"))))
        .find(|p| !p.exists())
        .expect("the sequence is endless")
}

fn size_text(bytes: u64) -> String {
    let mb = bytes as f64 / 1_048_576.0;
    if mb >= 1024.0 {
        format!("{:.1} GB", mb / 1024.0)
    } else if mb >= 10.0 {
        format!("{mb:.0} MB")
    } else if mb >= 1.0 {
        format!("{mb:.1} MB")
    } else {
        format!("{:.0} KB", (bytes as f64 / 1024.0).max(1.0))
    }
}

// ---------------------------------------------------------------- installed fonts

#[derive(Clone)]
struct Font {
    name: String,
    /// Name of the registry value.
    registered: String,
    path: PathBuf,
    file: String,
    /// Installed for this user only.
    user: bool,
    kind: &'static str,
    size: u64,
    /// Lower-cased name and file, for searching.
    search: String,
}

impl Font {
    fn new(registered: String, value: &str, user: bool) -> Self {
        let path = if value.contains(['\\', '/']) { PathBuf::from(value) } else { system_dir().join(value) };
        let file = path.file_name().unwrap_or_default().to_string_lossy().into_owned();
        let (name, kind) = if let Some(n) = registered.strip_suffix(" (TrueType)") {
            (n, "TrueType")
        } else if let Some(n) = registered.strip_suffix(" (OpenType)") {
            (n, "OpenType")
        } else {
            (registered.as_str(), "Font")
        };
        let kind = match file.rsplit('.').next().unwrap_or("").to_ascii_lowercase().as_str() {
            "otf" | "otc" => "OpenType",
            "ttf" | "ttc" if kind == "Font" => "TrueType",
            "fon" => "Classic",
            _ => kind,
        };
        Self {
            search: format!("{name} {file}").to_lowercase(),
            size: std::fs::metadata(&path).map_or(0, |m| m.len()),
            name: name.to_string(),
            registered,
            path,
            file,
            user,
            kind,
        }
    }

    /// Collections register every face they contain, which would fill several lines.
    fn title(&self) -> String {
        let faces: Vec<&str> = self.name.split(" & ").collect();
        if faces.len() > 2 { format!("{} and {} more", faces[0], faces.len() - 1) } else { self.name.clone() }
    }

    fn subtitle(&self) -> String {
        let size = if self.size == 0 { "file missing".into() } else { size_text(self.size) };
        let owner = if self.user { " · Only for you" } else { "" };
        format!("{} · {size}{owner}", self.file)
    }

    /// Fonts the Windows interface cannot do without. A user's own extra copy is not one of them.
    fn is_core(&self) -> bool {
        !self.user
            && (CORE_PREFIXES.iter().any(|p| self.name.starts_with(p))
                || CORE_FAMILIES.iter().any(|f| {
                    self.name
                        .strip_prefix(f)
                        .is_some_and(|rest| rest.split_whitespace().all(|word| STYLE_WORDS.contains(&word)))
                }))
    }
}

fn load_fonts() -> Vec<Font> {
    let read = |hive, user| {
        sys::reg_values(hive, FONTS)
            .into_iter()
            .filter(|(name, value)| !name.is_empty() && !value.is_empty())
            .map(move |(name, value)| Font::new(name, &value, user))
    };
    let mut fonts: Vec<Font> = read(Hive::Machine, false).chain(read(Hive::User, true)).collect();
    fonts.sort_by(|a, b| a.search.cmp(&b.search));
    fonts
}

/// Lower-cased names of the font files that belong to Windows itself (not even an
/// administrator may delete them).
fn load_protected() -> HashSet<String> {
    sys::ps(
        "Get-ChildItem -LiteralPath (Join-Path $env:WINDIR 'Fonts') -File | ForEach-Object {\
         if([IO.File]::GetAccessControl($_.FullName,'Owner').GetOwner([Security.Principal.NTAccount]).Value \
         -like '*TrustedInstaller'){$_.Name}}",
    )
    .lines()
    .map(|l| l.trim().to_lowercase())
    .collect()
}

// ---------------------------------------------------------------- install & remove

/// A file chosen in the file picker.
#[derive(Clone)]
struct Picked {
    path: PathBuf,
    size: u64,
    /// The name to register, or why the file cannot be installed.
    name: Result<String, &'static str>,
}

impl Picked {
    fn file(&self) -> String {
        self.path.file_name().unwrap_or_default().to_string_lossy().into_owned()
    }
}

/// Show the Windows file picker and look into the chosen files. BLOCKS until it is closed.
fn pick_fonts() -> Vec<Picked> {
    let script = "[Console]::OutputEncoding=[Text.Encoding]::UTF8;\
         Add-Type -AssemblyName System.Windows.Forms;\
         $o=New-Object Windows.Forms.Form;$o.TopMost=$true;\
         $d=New-Object Windows.Forms.OpenFileDialog;\
         $d.Title='Choose fonts to install';$d.Filter='Font files|*.ttf;*.otf;*.ttc';$d.Multiselect=$true;\
         if($d.ShowDialog($o) -eq 'OK'){$d.FileNames}";
    sys::run("powershell.exe", &["-NoProfile", "-STA", "-ExecutionPolicy", "Bypass", "-Command", script])
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .map(|line| {
            let path = PathBuf::from(line);
            let data = std::fs::read(&path);
            let size = data.as_ref().map_or(0, |d| d.len() as u64);
            let name = match data {
                Ok(data) => registry_name(&data).ok_or("Not a font file Windows can use"),
                Err(_) => Err("The file could not be read"),
            };
            Picked { path, size, name }
        })
        .collect()
}

fn count_text(n: usize) -> String {
    if n == 1 { "1 font".into() } else { format!("{n} fonts") }
}

fn install_for_me(fonts: &[(PathBuf, String)]) -> Result<String, String> {
    let dir = user_dir().ok_or("Your font folder was not found")?;
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let (key, _) = RegKey::predef(HKEY_CURRENT_USER)
        .create_subkey_with_flags(FONTS, KEY_SET_VALUE)
        .map_err(|e| e.to_string())?;
    let mut failed = Vec::new();
    for (source, name) in fonts {
        let file = source.file_name().unwrap_or_default().to_string_lossy().into_owned();
        let target = free_path(&dir, &file);
        let result = std::fs::copy(source, &target).map_err(|e| e.to_string()).and_then(|_| {
            if !load_font(&target) {
                return Err("Windows did not accept the file".into());
            }
            key.set_value(name, &target.as_os_str()).map_err(|e| {
                unload_font(&target);
                e.to_string()
            })
        });
        if let Err(e) = result {
            // Only our own fresh copy: `free_path` never returns an existing file.
            let _ = std::fs::remove_file(&target);
            failed.push(format!("{file}: {e}"));
        }
    }
    notify_fonts_changed();
    if failed.is_empty() {
        Ok(format!("{} installed for you", count_text(fonts.len())))
    } else {
        Err(format!("{} could not be installed. {}", count_text(failed.len()), failed.join(" · ")))
    }
}

fn install_for_all(fonts: &[(PathBuf, String)]) -> Result<String, String> {
    let dir = system_dir();
    let mut script = format!(
        "$k=[Microsoft.Win32.Registry]::LocalMachine.OpenSubKey('{FONTS}',$true)\r\n\
         if(-not $k){{throw 'The font list could not be opened'}}\r\n"
    );
    let mut targets: Vec<PathBuf> = Vec::new();
    for (source, name) in fonts {
        let file = source.file_name().unwrap_or_default().to_string_lossy().into_owned();
        let mut target = free_path(&dir, &file);
        // Two chosen files from different folders can share a file name.
        if targets.contains(&target) {
            target = free_path(&dir, &format!("{}-{file}", targets.len()));
        }
        script += &format!(
            "[IO.File]::Copy('{}','{}',$false)\r\n$k.SetValue('{}','{}')\r\n",
            sys::psq(&source.display().to_string()),
            sys::psq(&target.display().to_string()),
            sys::psq(name),
            sys::psq(&target.file_name().unwrap_or_default().to_string_lossy()),
        );
        targets.push(target);
    }
    let result = sys::ps_elevated(&script);
    // Also after an error: the ones copied before it are installed.
    for target in targets.iter().filter(|t| t.exists()) {
        load_font(target);
    }
    notify_fonts_changed();
    result.map(|_| format!("{} installed for everyone on this PC", count_text(fonts.len())))
}

fn remove_user_font(font: &Font) -> Result<String, String> {
    let key = RegKey::predef(HKEY_CURRENT_USER)
        .open_subkey_with_flags(FONTS, KEY_SET_VALUE)
        .map_err(|e| e.to_string())?;
    unload_font(&font.path);
    if let Err(e) = key.delete_value(&font.registered) {
        load_font(&font.path);
        return Err(format!("{} was not removed: {e}", font.title()));
    }
    // A font registered from somewhere else keeps its file: it is not Windows' copy.
    let ours = user_dir().is_some_and(|dir| is_inside(&font.path, &dir));
    let left_behind = ours && font.path.exists() && std::fs::remove_file(&font.path).is_err();
    notify_fonts_changed();
    Ok(if left_behind {
        format!("{} was removed. An open app still uses its file, which stays in your font folder", font.title())
    } else {
        format!("{} was removed", font.title())
    })
}

fn remove_system_font(font: &Font) -> Result<String, String> {
    let file = sys::psq(&font.path.display().to_string());
    let mut script = format!(
        "$k=[Microsoft.Win32.Registry]::LocalMachine.OpenSubKey('{FONTS}',$true)\r\n\
         if(-not $k){{throw 'The font list could not be opened'}}\r\n\
         $k.DeleteValue('{}',$true)\r\n",
        sys::psq(&font.registered)
    );
    if is_inside(&font.path, &system_dir()) {
        // 4 = MOVEFILE_DELAY_UNTIL_REBOOT: without a destination the file is deleted at the next start.
        script += &format!(
            "try{{[IO.File]::Delete('{file}')}}catch{{\r\n\
             $t=Add-Type -PassThru -Namespace Rcp -Name Kernel -MemberDefinition \
             '[DllImport(\"kernel32.dll\",CharSet=CharSet.Unicode)] public static extern bool MoveFileEx(string a, IntPtr b, int c);'\r\n\
             [void]$t::MoveFileEx('{file}',[IntPtr]::Zero,4)\r\n'pending'}}\r\n"
        );
    }
    unload_font(&font.path);
    let result = sys::ps_elevated(&script);
    if result.is_err() && font.path.exists() {
        load_font(&font.path);
    }
    notify_fonts_changed();
    result.map(|out| {
        if out.contains("pending") {
            format!("{} was removed. Its file goes away when you restart this PC", font.title())
        } else {
            format!("{} was removed", font.title())
        }
    })
}

// ---------------------------------------------------------------- previews

struct Sample {
    data: FontData,
    text: String,
    has_latin: bool,
    has_thai: bool,
}

enum Preview {
    Loading(Loader<Result<Sample, String>>),
    Ready { text: String, has_latin: bool, has_thai: bool },
    Failed(String),
}

fn preview_family(path: &Path) -> FontFamily {
    FontFamily::Name(format!("{PREVIEW_PREFIX}{}", path.display()).into())
}

/// Read a font file and try it out away from the UI: egui panics on fonts it cannot
/// parse, so a bad file must never reach the real font list.
fn load_sample(path: &Path) -> Result<Sample, String> {
    let bytes = std::fs::read(path).map_err(|e| format!("The font file could not be read: {e}"))?;
    if registry_name(&bytes).is_none() {
        return Err("This older font format cannot be previewed here".into());
    }
    let data = FontData::from_owned(bytes);
    let trial = data.clone();
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(move || {
        let family = FontFamily::Name("trial".into());
        let mut definitions = FontDefinitions::empty();
        definitions.font_data.insert("trial".into(), trial.clone().into());
        definitions.families.insert(family.clone(), vec!["trial".into()]);
        let mut fonts = Fonts::new(TextOptions::default(), definitions);
        let mut fonts = fonts.with_pixels_per_point(1.0);
        let id = FontId::new(24.0, family.clone());
        let has_latin = fonts.has_glyphs(&id, "Thequickbrown0123");
        let has_thai = fonts.has_glyphs(&id, "สวัดีภาษไทย");
        let text = if has_latin {
            PANGRAM.to_string()
        } else {
            // Symbol fonts and other scripts: show what the font does have.
            let own = fonts.characters(&family).keys().filter(|c| !c.is_control() && !c.is_whitespace());
            own.take(24).flat_map(|c| [*c, ' ']).collect()
        };
        for sample in [text.as_str(), DIGITS, THAI] {
            fonts.layout_no_wrap(sample.to_string(), id.clone(), Color32::WHITE);
        }
        Sample { data: trial, text, has_latin, has_thai }
    }))
    .map_err(|_| "This font cannot be previewed here".to_string())
}

#[derive(Default)]
struct Previews(HashMap<PathBuf, Preview>);

impl Previews {
    fn ui(&mut self, ui: &mut Ui, path: &Path) {
        if !self.0.contains_key(path) {
            if self.0.len() >= MAX_PREVIEWS {
                self.forget_all(ui.ctx());
            }
            let file = path.to_path_buf();
            self.0.insert(path.to_path_buf(), Preview::Loading(Loader::new(move || load_sample(&file))));
        }
        let preview = self.0.get_mut(path).expect("just inserted");
        if let Preview::Loading(loader) = preview
            && let Some(result) = loader.get_mut(ui)
        {
            *preview = match std::mem::replace(result, Err(String::new())) {
                Ok(sample) => {
                    let family = InsertFontFamily { family: preview_family(path), priority: FontPriority::Highest };
                    let name = format!("{PREVIEW_PREFIX}{}", path.display());
                    ui.ctx().add_font(FontInsert::new(&name, sample.data, vec![family]));
                    Preview::Ready { text: sample.text, has_latin: sample.has_latin, has_thai: sample.has_thai }
                }
                Err(e) => Preview::Failed(e),
            };
        }

        let p = pal(ui);
        match preview {
            Preview::Failed(e) => {
                ui.label(RichText::new(e.as_str()).color(p.text2));
            }
            Preview::Ready { text, has_latin, has_thai } => {
                let family = preview_family(path);
                // A new font only becomes usable on the next pass.
                if !ui.ctx().fonts(|f| f.definitions().families.contains_key(&family)) {
                    ui.ctx().request_repaint();
                    ui.spinner();
                    return;
                }
                ui.spacing_mut().item_spacing.y = 6.0;
                let line = |ui: &mut Ui, text: &str, size: f32| {
                    ui.add(egui::Label::new(RichText::new(text).font(FontId::new(size, family.clone()))).wrap());
                };
                line(ui, text, 28.0);
                line(ui, text, 18.0);
                line(ui, text, 13.0);
                if *has_latin {
                    line(ui, DIGITS, 20.0);
                }
                if *has_thai {
                    line(ui, THAI, 24.0);
                } else {
                    ui.label(RichText::new("This font has no Thai characters").size(12.0).color(p.text2));
                }
            }
            Preview::Loading(_) => {
                ui.horizontal(|ui| {
                    ui.spinner();
                    ui.label(RichText::new("Loading preview…").color(p.text2));
                });
            }
        }
    }

    /// Give the memory of all loaded preview fonts back.
    fn forget_all(&mut self, ctx: &egui::Context) {
        self.0.clear();
        let mut fonts = ctx.fonts(|f| f.definitions().clone());
        fonts.font_data.retain(|name, _| !name.starts_with(PREVIEW_PREFIX));
        fonts.families.retain(|family, _| !matches!(family, FontFamily::Name(n) if n.starts_with(PREVIEW_PREFIX)));
        ctx.set_fonts(fonts);
    }
}

// ---------------------------------------------------------------- page

pub struct Page {
    fonts: Loader<Vec<Font>>,
    protected: Loader<HashSet<String>>,
    query: String,
    /// 0 = all, 1 = user-installed, 2 = system
    scope: usize,
    /// 0 = all, 1 = TrueType, 2 = OpenType
    kind: usize,
    show_all: bool,
    /// Registry name and "user" flag of the expanded font.
    open: Option<(String, bool)>,
    previews: Previews,
    picker: Option<Loader<Vec<Picked>>>,
    picked: Vec<Picked>,
    banner: Banner,
    job: Job,
    confirm: Confirm<Font>,
}

pub fn new() -> Box<dyn Module> {
    Box::new(Page {
        fonts: Loader::new(load_fonts),
        protected: Loader::new(load_protected),
        query: String::new(),
        scope: 0,
        kind: 0,
        show_all: false,
        open: None,
        previews: Previews::default(),
        picker: None,
        picked: Vec::new(),
        banner: Banner::default(),
        job: Job::default(),
        confirm: Confirm::default(),
    })
}

/// What the user clicked inside a font's preview card.
enum Click {
    ShowFile,
    CopyName,
    Remove,
}

/// Clickable list row. Returns true when clicked.
fn font_row(ui: &mut Ui, font: &Font, open: bool) -> bool {
    let p = pal(ui);
    let top = ui.cursor().top();
    item_row(ui, icons::TEXT_AA, &font.title(), &font.subtitle(), |ui| {
        let caret = if open { icons::CARET_DOWN } else { icons::CARET_RIGHT };
        ui.label(RichText::new(caret).size(14.0).color(p.text3));
        badge(ui, font.kind, p.text2);
    });
    let x = ui.max_rect().x_range();
    let rect = egui::Rect::from_x_y_ranges(x, top..=ui.min_rect().bottom());
    let resp = ui.interact(rect, ui.scope_id().with((&font.registered, font.user)), Sense::click());
    if resp.hovered() {
        let tint = if p.dark { Color32::from_white_alpha(10) } else { Color32::from_black_alpha(10) };
        ui.painter().rect_filled(rect.expand2(egui::vec2(8.0, -2.0)), 7.0, tint);
    }
    resp.on_hover_cursor(egui::CursorIcon::PointingHand).clicked()
}

fn preview_card(
    ui: &mut Ui,
    font: &Font,
    previews: &mut Previews,
    protected: Option<&HashSet<String>>,
    busy: bool,
) -> Option<Click> {
    let p = pal(ui);
    let mut click = None;
    Frame::new().fill(p.bg).corner_radius(CornerRadius::same(8)).inner_margin(Margin::same(14)).show(ui, |ui| {
        ui.set_width(ui.available_width());
        previews.ui(ui, &font.path);
        ui.add_space(12.0);
        ui.horizontal(|ui| {
            if button(ui, "Open file location").clicked() {
                click = Some(Click::ShowFile);
            }
            if button(ui, "Copy name").clicked() {
                click = Some(Click::CopyName);
            }
            let note = |ui: &mut Ui, text: &str| {
                ui.label(RichText::new(text).size(12.0).color(p.text2));
            };
            match protected {
                _ if font.is_core() => note(ui, "Windows needs this font for menus and apps, so it stays."),
                _ if font.user => {
                    if ui.add_enabled_ui(!busy, |ui| danger_button(ui, "Remove…").clicked()).inner {
                        click = Some(Click::Remove);
                    }
                }
                None => note(ui, "Checking whether this font can be removed…"),
                Some(files) if files.contains(&font.file.to_lowercase()) => {
                    note(ui, "Part of Windows, so it cannot be removed.");
                }
                Some(_) => {
                    if ui.add_enabled_ui(!busy, |ui| danger_button(ui, "Remove…").clicked()).inner {
                        click = Some(Click::Remove);
                    }
                    admin_badge(ui);
                }
            }
        });
    });
    ui.add_space(10.0);
    click
}

impl Page {
    fn overview(&mut self, ui: &mut Ui) {
        let mut pick = false;
        let picking = self.picker.is_some();
        let busy = self.job.busy() || picking;
        section(ui, "", |ui| {
            let Some(fonts) = self.fonts.get(ui) else {
                loading(ui, "Reading your fonts…");
                return;
            };
            let files: HashMap<&Path, u64> = fonts.iter().map(|f| (f.path.as_path(), f.size)).collect();
            let mine = fonts.iter().filter(|f| f.user).count();
            let title = format!("{} installed", count_text(fonts.len()));
            let desc = format!("{} on disk · {mine} only for you", size_text(files.values().sum()));
            item_row(ui, icons::TEXT_AA, &title, &desc, |ui| {
                let text = if picking { "Choosing files…" } else { "Install font…" };
                pick = ui.add_enabled_ui(!busy, |ui| primary_button(ui, text).clicked()).inner;
            });
        });
        if pick {
            self.picker = Some(Loader::new(pick_fonts));
        }
    }

    /// The chosen files, waiting for "for me" or "for everyone".
    fn ready_to_install(&mut self, ui: &mut Ui) {
        if let Some(picker) = &mut self.picker
            && let Some(picked) = picker.get_mut(ui)
        {
            self.picked = std::mem::take(picked);
            self.picker = None;
        }
        if self.picked.is_empty() {
            return;
        }

        let installed: HashSet<(&str, bool)> =
            self.fonts.get(ui).into_iter().flatten().map(|f| (f.registered.as_str(), f.user)).collect();
        let everyone_has = |name: &str| installed.contains(&(name, false));
        let i_have = |name: &str| installed.contains(&(name, true));
        // The same font can be chosen twice; register it once.
        let choose = |skip: &dyn Fn(&str) -> bool| {
            let mut seen = HashSet::new();
            self.picked
                .iter()
                .filter_map(|p| Some((p.path.clone(), p.name.clone().ok()?)))
                .filter(|(_, name)| !skip(name) && seen.insert(name.clone()))
                .collect::<Vec<_>>()
        };
        let for_me = choose(&|name| everyone_has(name) || i_have(name));
        let for_all = choose(&everyone_has);

        let busy = self.job.busy();
        let (mut me, mut all, mut cancel) = (false, false, false);
        section(ui, "Ready to install", |ui| {
            for font in &self.picked {
                let (title, state) = match &font.name {
                    Ok(name) if everyone_has(name) => (name.clone(), Some("Already installed")),
                    Ok(name) if i_have(name) => (name.clone(), Some("Already installed for you")),
                    Ok(name) => (name.clone(), None),
                    Err(why) => (font.file(), Some(*why)),
                };
                let subtitle = format!("{} · {}", font.file(), size_text(font.size));
                item_row(ui, icons::TEXT_T, &title, &subtitle, |ui| {
                    let p = pal(ui);
                    match state {
                        Some(text) => badge(ui, text, p.orange),
                        None => badge(ui, "New", p.green),
                    }
                });
            }
            row_with(ui, "Install these fonts", "", |ui| {
                me = ui
                    .add_enabled_ui(!busy && !for_me.is_empty(), |ui| primary_button(ui, "Install for me").clicked())
                    .inner;
                all = ui
                    .add_enabled_ui(!busy && !for_all.is_empty(), |ui| button(ui, "Install for all users").clicked())
                    .inner;
                admin_badge(ui);
                cancel = button(ui, "Cancel").clicked();
            });
        });
        if me {
            self.job.start("Installing fonts…", move || install_for_me(&for_me));
        } else if all {
            self.job.start("Installing fonts for everyone…", move || install_for_all(&for_all));
        }
        if me || all || cancel {
            self.picked.clear();
        }
    }

    fn filters(&mut self, ui: &mut Ui) {
        ui.add_space(4.0);
        search_field(ui, &mut self.query, "Search fonts");
        ui.add_space(4.0);
        ui.horizontal(|ui| {
            segmented(ui, &mut self.scope, &["All", "User-installed", "System"]);
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                segmented(ui, &mut self.kind, &["All types", "TrueType", "OpenType"]);
            });
        });
    }

    fn list(&mut self, ui: &mut Ui) {
        let busy = self.job.busy();
        let protected = self.protected.get(ui);
        let Some(fonts) = self.fonts.get(ui) else { return };

        let query = self.query.trim().to_lowercase();
        let found: Vec<&Font> = fonts
            .iter()
            .filter(|f| f.search.contains(&query))
            .filter(|f| self.scope == 0 || (self.scope == 1) == f.user)
            .filter(|f| match self.kind {
                1 => f.kind == "TrueType",
                2 => f.kind == "OpenType",
                _ => true,
            })
            .collect();
        let searching = !query.is_empty();
        let filtered = searching || self.scope != 0 || self.kind != 0;
        let limit = if searching || self.show_all { MAX_ROWS } else { FIRST_ROWS };
        let title = if filtered {
            format!("{} of {}", found.len(), count_text(fonts.len()))
        } else {
            "All fonts".to_string()
        };

        let mut expand = false;
        let mut toggled: Option<(String, bool)> = None;
        let mut clicked: Option<(Click, Font)> = None;
        section(ui, &title, |ui| {
            if found.is_empty() {
                let text = match (searching, self.scope) {
                    (false, 1) => "You have not installed any fonts of this type",
                    _ => "No fonts match",
                };
                empty_state(ui, icons::TEXT_AA, text);
            }
            for font in found.iter().take(limit) {
                let open = self.open.as_ref().is_some_and(|(name, user)| *name == font.registered && *user == font.user);
                if font_row(ui, font, open) {
                    toggled = Some((font.registered.clone(), font.user));
                }
                if open && let Some(click) = preview_card(ui, font, &mut self.previews, protected, busy) {
                    clicked = Some((click, (*font).clone()));
                }
            }
            if !searching && !self.show_all && found.len() > limit {
                expand = nav_row(ui, icons::LIST_BULLETS, &format!("Show all {}", count_text(found.len())), "");
            }
        });
        if found.len() > MAX_ROWS && (searching || self.show_all) {
            hint(ui, &format!("Showing the first {MAX_ROWS}. Search to find the rest."));
        }

        self.show_all |= expand;
        if toggled.is_some() {
            self.open = if self.open == toggled { None } else { toggled };
        }
        match clicked {
            Some((Click::ShowFile, font)) => {
                sys::spawn("explorer.exe", &["/select,", &font.path.display().to_string()]);
            }
            Some((Click::CopyName, font)) => {
                ui.ctx().copy_text(font.name.clone());
                self.banner.ok(format!("Copied “{}”", font.name));
            }
            Some((Click::Remove, font)) => {
                let who = if font.user { "you" } else { "everyone on this PC" };
                let body = format!(
                    "“{}” ({}) will be uninstalled for {who} and its file deleted. Documents that use it will show another font.",
                    font.title(), font.file
                );
                self.confirm.ask("Remove this font?", &body, "Remove", true, font);
            }
            None => {}
        }
    }
}

impl Module for Page {
    fn ui(&mut self, ui: &mut Ui) {
        // Reload after errors too: some of several fonts may have been installed.
        if self.banner.track(ui, &mut self.job).is_some() {
            self.previews.forget_all(ui.ctx()); // a path may now hold another font
            self.fonts.reload(load_fonts);
            self.protected.reload(load_protected);
        }
        self.overview(ui);
        self.ready_to_install(ui);
        self.filters(ui);
        self.list(ui);

        section(ui, "Related settings", |ui| {
            if nav_row(ui, icons::FOLDER_OPEN, "Fonts folder", "The classic Windows font folder") {
                sys::open("shell:fonts");
            }
            if nav_row(ui, icons::GEAR, "Font settings", "Font details in Windows Settings") {
                sys::open("ms-settings:fonts");
            }
            if nav_row(ui, icons::TEXT_T, "Adjust ClearType text", "Make text on your screen easier to read") {
                sys::open("cttune.exe");
            }
            if nav_row(ui, icons::KEYBOARD, "Character Map", "Find and copy special characters") {
                sys::open("charmap.exe");
            }
        });

        if let Some(font) = self.confirm.show(ui) {
            self.open = None;
            self.job.start("Removing font…", move || {
                if font.user { remove_user_font(&font) } else { remove_system_font(&font) }
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Names read from the files must be the ones Windows itself registered.
    #[test]
    fn registry_names_match_windows() {
        let fonts = load_fonts();
        let mut wrong = Vec::new();
        let mut checked = 0;
        for font in fonts.iter().filter(|f| f.kind != "Classic") {
            let Ok(data) = std::fs::read(&font.path) else { continue };
            checked += 1;
            let ours = registry_name(&data);
            if ours.as_deref() != Some(&font.registered) {
                wrong.push(format!("{} -> {ours:?}", font.registered));
            }
        }
        eprintln!("{checked} checked, {} differ:\n{}", wrong.len(), wrong.join("\n"));
        assert!(checked > 0 && wrong.len() * 4 < checked);
    }

    #[test]
    fn broken_files_are_rejected_without_panicking() {
        let data = std::fs::read(system_dir().join("arial.ttf")).unwrap();
        assert!(registry_name(b"").is_none());
        assert!(registry_name(b"not a font at all").is_none());
        for len in [4, 12, 40, 300] {
            assert!(registry_name(&data[..len]).is_none());
        }
        assert!(load_sample(Path::new("missing.ttf")).is_err());
    }

    /// Every installed font must either preview or fail politely.
    #[test]
    fn samples_load() {
        let fonts = load_fonts();
        let mut failed = Vec::new();
        for font in &fonts {
            match load_sample(&font.path) {
                Err(e) => failed.push(format!("{}: {e}", font.file)),
                Ok(s) => {
                    if font.name == "Leelawadee UI" {
                        assert!(s.has_thai && s.has_latin);
                    }
                    if font.name == "Wingdings" || font.name == "Bahnschrift" {
                        eprintln!("{} latin={} thai={} {:?}", font.name, s.has_latin, s.has_thai, s.text);
                    }
                }
            }
        }
        eprintln!("{} of {} failed:\n{}", failed.len(), fonts.len(), failed.join("\n"));
        assert!(failed.len() * 5 < fonts.len());
    }

    #[test]
    fn core_fonts() {
        let core = |name: &str, user| Font::new(format!("{name} (TrueType)"), "x.ttf", user).is_core();
        assert!(core("Arial", false) && core("Arial Bold Italic", false) && core("Segoe UI Emoji", false));
        assert!(!core("Arial Narrow", false) && !core("Arial", true) && !core("Kanit Regular", false));
    }
}
