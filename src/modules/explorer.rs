//! File Explorer Options — every on/off option of the classic Folder Options dialog,
//! backed by the per-user Explorer registry keys, plus clean-up and reset actions.

use std::ffi::c_void;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use eframe::egui::Ui;
use winreg::RegKey;
use winreg::enums::{HKEY_CURRENT_USER, KEY_READ, KEY_SET_VALUE};

use crate::modules::Module;
use crate::sys::{self, Hive, Job};
use crate::ui_kit::*;

const EXPLORER: &str = r"Software\Microsoft\Windows\CurrentVersion\Explorer";
const ADVANCED: &str = r"Software\Microsoft\Windows\CurrentVersion\Explorer\Advanced";
const CABINET: &str = r"Software\Microsoft\Windows\CurrentVersion\Explorer\CabinetState";
const DESKTOP_ICONS: &str =
    r"Software\Microsoft\Windows\CurrentVersion\Explorer\HideDesktopIcons\NewStartPanel";
/// The Libraries folder; pinned to the navigation pane when the value is 1.
const LIBRARIES: &str = r"Software\Classes\CLSID\{031E4825-7B94-4dc3-B131-E946B44C8DD5}";
const SHELL_VIEWS: &str = r"Software\Classes\Local Settings\Software\Microsoft\Windows\Shell";
/// Where Windows describes the options its own dialog offers.
const DIALOG_OPTIONS: &str = r"SOFTWARE\Microsoft\Windows\CurrentVersion\Explorer\Advanced\Folder";

const SUPER_HIDDEN: &str = "ShowSuperHidden";
const PRELAUNCH: &str = "ShouldPrelaunchFileExplorer";

const LAUNCH_THIS_PC: u32 = 1;
const LAUNCH_HOME: u32 = 2;

#[link(name = "user32")]
unsafe extern "system" {
    fn SendNotifyMessageW(hwnd: *mut c_void, msg: u32, wparam: usize, lparam: isize) -> i32;
}

#[link(name = "shell32")]
unsafe extern "system" {
    fn SHChangeNotify(event: i32, flags: u32, item1: *const c_void, item2: *const c_void);
    fn SHAddToRecentDocs(flags: u32, item: *const c_void);
}

/// Ask open Explorer windows to re-read their settings.
fn notify_explorer() {
    const HWND_BROADCAST: usize = 0xffff;
    const WM_SETTINGCHANGE: u32 = 0x1A;
    const SHCNE_ASSOCCHANGED: i32 = 0x0800_0000;
    // SAFETY: both calls take plain values and null pointers, which the APIs allow,
    // and neither waits for the receiving windows.
    unsafe {
        SHChangeNotify(SHCNE_ASSOCCHANGED, 0, std::ptr::null(), std::ptr::null());
        SendNotifyMessageW(HWND_BROADCAST as *mut c_void, WM_SETTINGCHANGE, 0, 0);
    }
}

/// An on/off option stored as a DWORD.
struct Choice {
    path: &'static str,
    name: &'static str,
    on_value: u32,
    off_value: u32,
    /// What a fresh Windows profile uses, also when the value is missing.
    default_on: bool,
    label: &'static str,
    desc: &'static str,
}

const ON_1: (u32, u32) = (1, 0);

const fn choice(
    path: &'static str,
    name: &'static str,
    (on_value, off_value): (u32, u32),
    default_on: bool,
    label: &'static str,
    desc: &'static str,
) -> Choice {
    Choice { path, name, on_value, off_value, default_on, label, desc }
}

#[rustfmt::skip]
const SECTIONS: &[(&str, &[Choice])] = &[
    ("Files and folders", &[
        choice(ADVANCED, "Hidden", (1, 2), false, "Show hidden files", "Files, folders and drives marked as hidden"),
        choice(ADVANCED, "HideFileExt", (0, 1), false, "Show file extensions", "See the full name, such as report.docx"),
        choice(ADVANCED, "HideDrivesWithNoMedia", ON_1, true, "Hide empty drives", "Card readers and disc drives with nothing in them"),
        choice(ADVANCED, "HideMergeConflicts", ON_1, true, "Hide folder merge conflicts", "Combine folders with the same name without asking"),
        choice(EXPLORER, "ShowDriveLettersFirst", (0, 2), true, "Show drive letters", "For example C: next to the drive name"),
        choice(ADVANCED, "ShowEncryptCompressedColor", ON_1, false, "Colour encrypted and compressed files", "Green for encrypted, blue for compressed"),
        choice(ADVANCED, SUPER_HIDDEN, ON_1, false, "Show protected system files", "Files Windows needs to run. Best left off"),
    ]),
    ("Icons and previews", &[
        choice(ADVANCED, "IconsOnly", ON_1, false, "Always show icons, never thumbnails", "Faster in folders with many pictures"),
        choice(ADVANCED, "ShowTypeOverlay", ON_1, true, "Show file icon on thumbnails", "A small app icon in the corner of each preview"),
        choice(ADVANCED, "ShowPreviewHandlers", ON_1, true, "Show previews in the preview pane", "Turn off if selecting files feels slow"),
        choice(ADVANCED, "ShowInfoTip", ON_1, true, "Show pop-up descriptions", "Details when you point at a file, folder or desktop item"),
        choice(ADVANCED, "FolderContentsInfoTip", ON_1, true, "Show file sizes in folder tips", "The total size when you point at a folder"),
    ]),
    ("Windows and layout", &[
        choice(ADVANCED, "UseCompactMode", ON_1, false, "Compact view", "Less space between items"),
        choice(ADVANCED, "AutoCheckSelect", ON_1, false, "Item check boxes", "Select several items without holding Ctrl"),
        choice(ADVANCED, "ShowStatusBar", ON_1, true, "Show status bar", "Item count and size at the bottom of the window"),
        choice(CABINET, "FullPath", ON_1, false, "Show full path in title bar", "The complete folder location instead of just its name"),
        choice(ADVANCED, "TypeAhead", ON_1, false, "Typing in a folder starts a search", "When off, typing jumps to the matching item"),
        choice(ADVANCED, "PersistBrowsers", ON_1, false, "Reopen folder windows at sign-in", "Bring back the folders that were open when you signed out"),
        choice(ADVANCED, "SeparateProcess", ON_1, false, "Open folders in a separate process", "If one window stops responding, the others keep working"),
        choice(ADVANCED, PRELAUNCH, ON_1, true, "Preload File Explorer", "Keep it ready in the background so it opens faster"),
        choice(ADVANCED, "SharingWizardOn", ON_1, true, "Use Sharing Wizard", "Simple sharing steps instead of advanced permissions"),
    ]),
    ("Navigation pane", &[
        choice(ADVANCED, "NavPaneExpandToCurrentFolder", ON_1, false, "Expand to open folder", "Follow the folder you are looking at"),
        choice(ADVANCED, "NavPaneShowAllFolders", ON_1, false, "Show all folders", "Include Control Panel, Recycle Bin and your profile"),
        choice(LIBRARIES, "System.IsPinnedToNameSpaceTree", ON_1, false, "Show libraries", "Documents, Music, Pictures and Videos libraries"),
        choice(ADVANCED, "NavPaneShowAllCloudStates", ON_1, false, "Always show availability status", "Cloud icons for OneDrive and similar folders"),
    ]),
    ("Home and privacy", &[
        choice(EXPLORER, "ShowRecent", ON_1, true, "Show recently used files", "On the Home page"),
        choice(EXPLORER, "ShowFrequent", ON_1, true, "Show frequently used folders", "On the Home page"),
        choice(EXPLORER, "ShowCloudFilesInQuickAccess", ON_1, true, "Show files from Office.com", "Cloud files from your work or school account"),
        choice(ADVANCED, "ShowSyncProviderNotifications", ON_1, true, "Show sync provider notifications", "Tips and messages from OneDrive and similar services"),
    ]),
    ("Desktop icons", &[
        choice(DESKTOP_ICONS, "{645FF040-5081-101B-9F08-00AA002F954E}", (0, 1), true, "Recycle Bin", ""),
        choice(DESKTOP_ICONS, "{20D04FE0-3AEA-1069-A2D8-08002B30309D}", (0, 1), false, "This PC", ""),
        choice(DESKTOP_ICONS, "{59031a47-3f72-44a7-89c5-5595fe6b30ee}", (0, 1), false, "Your user folder", ""),
        choice(DESKTOP_ICONS, "{F02C1A0D-BE21-4350-88B0-7367FC96EF3C}", (0, 1), false, "Network", ""),
        choice(DESKTOP_ICONS, "{5399E694-6CE5-4D6C-8FCE-1D8870FDCBA0}", (0, 1), false, "Control Panel", ""),
    ]),
];

impl Choice {
    fn read(&self) -> bool {
        match sys::reg_u32(Hive::User, self.path, self.name) {
            None => self.default_on,
            // Unknown values behave like the default (drive letters have several "on" values).
            Some(v) if self.default_on => v != self.off_value,
            Some(v) => v == self.on_value,
        }
    }

    fn write(&self, on: bool) -> bool {
        write_u32(self.path, self.name, if on { self.on_value } else { self.off_value })
    }

    /// Newer options only exist on recent Windows builds.
    fn available(&self) -> bool {
        self.name != PRELAUNCH
            || sys::reg_u32(Hive::Machine, &format!(r"{DIALOG_OPTIONS}\{PRELAUNCH}"), "CheckedValue").is_some()
    }

    fn matches(&self, section: &str, query: &str) -> bool {
        [self.label, self.desc, section].iter().any(|t| t.to_lowercase().contains(query))
    }
}

/// Like `sys::reg_set_u32`, but also creates the key: some do not exist until first used.
fn write_u32(path: &str, name: &str, value: u32) -> bool {
    RegKey::predef(HKEY_CURRENT_USER)
        .create_subkey_with_flags(path, KEY_SET_VALUE)
        .and_then(|(key, _)| key.set_value(name, &value))
        .is_ok()
}

struct Switch {
    choice: &'static Choice,
    on: bool,
}

fn read_sections() -> Vec<(&'static str, Vec<Switch>)> {
    SECTIONS
        .iter()
        .map(|(title, choices)| {
            let switches = choices
                .iter()
                .filter(|c| c.available())
                .map(|choice| Switch { choice, on: choice.read() })
                .collect();
            (*title, switches)
        })
        .collect()
}

fn read_launch_to() -> u32 {
    sys::reg_u32(Hive::User, ADVANCED, "LaunchTo").unwrap_or(LAUNCH_HOME)
}

// ---------------------------------------------------------------- actions

enum Action {
    ShowSystemFiles,
    ClearHistory,
    ResetViews,
    RestoreDefaults,
    RestartExplorer,
}

fn recent_folder() -> Option<PathBuf> {
    let recent = PathBuf::from(std::env::var_os("APPDATA")?).join(r"Microsoft\Windows\Recent");
    recent.is_dir().then_some(recent)
}

/// Delete the files directly inside `dir` (never sub-folders). Returns how many are still there.
fn delete_files_in(dir: &Path) -> usize {
    let Ok(entries) = std::fs::read_dir(dir) else { return 0 };
    entries
        .flatten()
        // `file_type` does not follow links, so nothing outside the folder is touched.
        .filter(|e| e.file_type().is_ok_and(|t| t.is_file()))
        .filter(|e| !e.file_name().eq_ignore_ascii_case("desktop.ini"))
        .filter(|e| std::fs::remove_file(e.path()).is_err())
        .count()
}

/// Remove every value (not sub-keys) of a per-user key. A missing key counts as empty.
fn clear_values(path: &str) -> Result<(), String> {
    let key = match RegKey::predef(HKEY_CURRENT_USER).open_subkey_with_flags(path, KEY_READ | KEY_SET_VALUE) {
        Ok(key) => key,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(e.to_string()),
    };
    let names: Vec<String> = key.enum_values().flatten().map(|(name, _)| name).collect();
    names.iter().try_for_each(|name| key.delete_value(name)).map_err(|e| e.to_string())
}

fn clear_history() -> Result<String, String> {
    const SHARD_PIDL: u32 = 1;
    // SAFETY: a null item is the documented way to clear the recent documents list.
    unsafe { SHAddToRecentDocs(SHARD_PIDL, std::ptr::null()) };

    let recent = recent_folder().ok_or("The recent items folder was not found")?;
    let left = delete_files_in(&recent)
        + delete_files_in(&recent.join("AutomaticDestinations"))
        + delete_files_in(&recent.join("CustomDestinations"));
    clear_values(&format!(r"{EXPLORER}\TypedPaths"))?;
    clear_values(&format!(r"{EXPLORER}\RunMRU"))?;
    notify_explorer();
    Ok(match left {
        0 => "File Explorer history cleared".into(),
        1 => "History cleared. 1 item is in use and was kept".into(),
        n => format!("History cleared. {n} items are in use and were kept"),
    })
}

fn reset_views() -> Result<String, String> {
    let shell = match RegKey::predef(HKEY_CURRENT_USER).open_subkey_with_flags(SHELL_VIEWS, winreg::enums::KEY_ALL_ACCESS) {
        Ok(key) => key,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok("There were no saved folder views".into()),
        Err(e) => return Err(e.to_string()),
    };
    for name in ["Bags", "BagMRU"] {
        match shell.delete_subkey_all(name) {
            Err(e) if e.kind() != ErrorKind::NotFound => {
                return Err(format!("Could not reset every folder view: {e}"));
            }
            _ => {}
        }
    }
    notify_explorer();
    Ok("Folder views reset. Restart File Explorer to see it everywhere".into())
}

fn restore_defaults() -> Result<String, String> {
    let mut failed = usize::from(!write_u32(ADVANCED, "LaunchTo", LAUNCH_HOME));
    for choice in SECTIONS.iter().flat_map(|(_, choices)| *choices).filter(|c| c.available()) {
        failed += usize::from(!choice.write(choice.default_on));
    }
    notify_explorer();
    if failed == 0 {
        Ok("All options are back to the Windows defaults".into())
    } else {
        Err(format!("Windows did not allow {failed} of the options to be changed"))
    }
}

fn restart_explorer() -> Result<String, String> {
    // Windows normally brings the shell back by itself; starting it again while it runs
    // would only open an extra folder window.
    sys::ps_result(
        "$s=(Get-Process -Id $PID).SessionId;\
         Get-Process explorer -ErrorAction SilentlyContinue | Where-Object SessionId -eq $s | Stop-Process -Force;\
         Start-Sleep -Milliseconds 2500;\
         if(-not(Get-Process explorer -ErrorAction SilentlyContinue | Where-Object SessionId -eq $s)){Start-Process explorer.exe}",
    )
    .map(|_| "File Explorer restarted".into())
}

// ---------------------------------------------------------------- page

pub struct Page {
    launch_to: u32,
    sections: Vec<(&'static str, Vec<Switch>)>,
    query: String,
    banner: Banner,
    job: Job,
    confirm: Confirm<Action>,
}

pub fn new() -> Box<dyn Module> {
    Box::new(Page {
        launch_to: read_launch_to(),
        sections: read_sections(),
        query: String::new(),
        banner: Banner::default(),
        job: Job::default(),
        confirm: Confirm::default(),
    })
}

impl Page {
    fn reload(&mut self) {
        self.launch_to = read_launch_to();
        self.sections = read_sections();
    }

    /// Report a direct registry write and show what Windows now has.
    fn written(&mut self, saved: bool) {
        if saved {
            notify_explorer();
        } else {
            self.banner.err("Windows did not allow that change, so nothing was saved.");
        }
        self.reload();
    }

    fn general(&mut self, ui: &mut Ui) {
        let mut chosen = None;
        section(ui, "General", |ui| {
            // Windows also knows other targets (e.g. Downloads); then neither segment is lit.
            let (mut selected, desc) = match self.launch_to {
                LAUNCH_HOME => (0, "The first page of a new window"),
                LAUNCH_THIS_PC => (1, "The first page of a new window"),
                _ => (usize::MAX, "Currently set to another folder"),
            };
            if row_with(ui, "Open File Explorer to", desc, |ui| segmented(ui, &mut selected, &["Home", "This PC"])) {
                chosen = Some(if selected == 0 { LAUNCH_HOME } else { LAUNCH_THIS_PC });
            }
            if nav_row(ui, icons::CURSOR_CLICK, "Single-click or double-click", "Choose how items open in the Windows dialog") {
                sys::spawn("control.exe", &["folders"]);
            }
        });
        if let Some(value) = chosen {
            let saved = write_u32(ADVANCED, "LaunchTo", value);
            self.written(saved);
        }
    }

    fn options(&mut self, ui: &mut Ui, query: &str) {
        let mut changed: Option<(&'static Choice, bool)> = None;
        let mut any = false;
        for (title, switches) in &mut self.sections {
            let mut shown =
                switches.iter_mut().filter(|s| query.is_empty() || s.choice.matches(title, query)).peekable();
            if shown.peek().is_none() {
                continue;
            }
            any = true;
            section(ui, title, |ui| {
                for switch in shown {
                    if toggle_row(ui, switch.choice.label, switch.choice.desc, &mut switch.on) {
                        changed = Some((switch.choice, switch.on));
                    }
                }
            });
        }
        if !any {
            ui.add_space(8.0);
            card(ui, |ui| empty_state(ui, icons::MAGNIFYING_GLASS, "No options match your search"));
        }

        match changed {
            Some((choice, true)) if choice.name == SUPER_HIDDEN => {
                self.reload(); // stays off until confirmed
                self.confirm.ask(
                    "Show protected system files?",
                    "Windows needs these files to start and run. Deleting or editing one by mistake can stop this PC from working.",
                    "Show files",
                    true,
                    Action::ShowSystemFiles,
                );
            }
            Some((choice, on)) => {
                let saved = choice.write(on);
                self.written(saved);
            }
            None => {}
        }
    }

    fn maintenance(&mut self, ui: &mut Ui) {
        let busy = self.job.busy();
        section(ui, "Clean up and reset", |ui| {
            let mut action_row = |icon: &str, label: &str, desc: &str, text: &str| {
                item_row(ui, icon, label, desc, |ui| {
                    ui.add_enabled_ui(!busy, |ui| danger_button(ui, text).clicked()).inner
                })
            };
            if action_row(
                icons::CLOCK_COUNTER_CLOCKWISE,
                "File Explorer history",
                "Recent files, jump lists, typed addresses and Run commands",
                "Clear…",
            ) {
                self.confirm.ask(
                    "Clear File Explorer history?",
                    "Your recent files, address bar history and Run history will be erased. Items you pinned to jump lists \
                     and to Home are forgotten too. The files themselves are not deleted.",
                    "Clear history",
                    true,
                    Action::ClearHistory,
                );
            }
            if action_row(
                icons::LAYOUT,
                "Folder views",
                "The layout, sorting and columns remembered for each folder",
                "Reset…",
            ) {
                self.confirm.ask(
                    "Reset all folder views?",
                    "Every folder goes back to its standard layout, sorting and columns. This cannot be undone.",
                    "Reset views",
                    true,
                    Action::ResetViews,
                );
            }
            if action_row(
                icons::ARROW_COUNTER_CLOCKWISE,
                "Options on this page",
                "Put every option back to how Windows ships it",
                "Restore defaults…",
            ) {
                self.confirm.ask(
                    "Restore the default options?",
                    "Every option on this page, including the desktop icons, goes back to the Windows default. \
                     Your current choices are replaced.",
                    "Restore defaults",
                    true,
                    Action::RestoreDefaults,
                );
            }
            if action_row(
                icons::ARROWS_CLOCKWISE,
                "Restart File Explorer",
                "Helps when a change does not show up",
                "Restart…",
            ) {
                self.confirm.ask(
                    "Restart File Explorer?",
                    "All open folder windows will close, and the taskbar and desktop disappear for a few seconds. \
                     File copies in progress will stop. Your other apps stay open.",
                    "Restart",
                    true,
                    Action::RestartExplorer,
                );
            }
        });
    }

    fn run(&mut self, action: Action) {
        match action {
            Action::ShowSystemFiles => {
                let saved = write_u32(ADVANCED, SUPER_HIDDEN, 1);
                self.written(saved);
            }
            Action::ClearHistory => {
                self.job.start("Clearing history…", clear_history);
            }
            Action::ResetViews => {
                self.job.start("Resetting folder views…", reset_views);
            }
            Action::RestoreDefaults => {
                self.job.start("Restoring defaults…", restore_defaults);
            }
            Action::RestartExplorer => {
                self.job.start("Restarting File Explorer…", restart_explorer);
            }
        }
    }
}

impl Module for Page {
    fn ui(&mut self, ui: &mut Ui) {
        if self.banner.track(ui, &mut self.job).is_some() {
            self.reload();
        }
        search_field(ui, &mut self.query, "Search options");
        let query = self.query.trim().to_lowercase();

        if query.is_empty() {
            self.general(ui);
        }
        self.options(ui, &query);
        hint(ui, "Changes apply immediately. Some only show in newly opened windows.");
        if query.is_empty() {
            self.maintenance(ui);
        }

        section(ui, "Related settings", |ui| {
            if nav_row(ui, icons::FOLDER_OPEN, "Folder Options", "The Windows dialog, including search options") {
                sys::spawn("control.exe", &["folders"]);
            }
            if nav_row(ui, icons::APP_WINDOW, "Default apps", "Choose which app opens each file type") {
                sys::open("ms-settings:defaultapps");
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

    /// Our on/off values and defaults must agree with the ones Windows' own dialog uses.
    #[test]
    fn choices_match_windows_definitions() {
        let mut checked = 0;
        for sub in sys::reg_subkeys(Hive::Machine, DIALOG_OPTIONS) {
            let path = format!(r"{DIALOG_OPTIONS}\{sub}");
            let num = |name: &str| sys::reg_u32(Hive::Machine, &path, name);
            let Some(name) = sys::reg_string(Hive::Machine, &path, "ValueName") else { continue };
            let (Some(checked_value), Some(unchecked)) = (num("CheckedValue"), num("UncheckedValue")) else { continue };
            let Some(c) = SECTIONS.iter().flat_map(|(_, c)| *c).find(|c| c.name == name) else { continue };
            assert_eq!(Some(c.path.to_string()), sys::reg_string(Hive::Machine, &path, "RegPath"), "{name}");
            let mut ours = [c.on_value, c.off_value];
            let mut theirs = [checked_value, unchecked];
            ours.sort();
            theirs.sort();
            assert_eq!(ours, theirs, "{name}");
            let default = if c.default_on { c.on_value } else { c.off_value };
            assert_eq!(Some(default), num("DefaultValue"), "{name}");
            checked += 1;
        }
        assert!(checked >= 15, "only {checked} options compared");
    }
}
