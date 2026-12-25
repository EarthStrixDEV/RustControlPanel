<div align="center">

# RustControlPanel

**The classic Windows Control Panel, rebuilt in Rust with a clean macOS-style interface.**

![Rust](https://img.shields.io/badge/Rust-2024_edition-CE412B?logo=rust&logoColor=white)
![Platform](https://img.shields.io/badge/Windows-10_%7C_11-0078D4?logo=windows&logoColor=white)
![UI](https://img.shields.io/badge/UI-egui_0.38-5E5CE6)
![Theme](https://img.shields.io/badge/Theme-Light_%7C_Dark_%7C_Auto-34C759)

<img src="docs/screenshots/mouse-dark.png" alt="Mouse settings in dark mode" width="820">

</div>

---

## Why

The Windows Control Panel still holds settings you can't reach anywhere else, but it is a maze of tiny dialogs from different decades. RustControlPanel puts 16 of its most-used modules behind one sidebar, one search box and one consistent layout — and every page changes the real Windows setting, not a copy of it.

## Highlights

- **One window, 16 modules** — grouped as System, Hardware, Network and Personalization, with instant search.
- **Light, Dark and Auto themes** — the choice is remembered, and the title bar follows it.
- **Real controls** — toggles, sliders and menus write straight to Windows and then read the value back, so what you see is what Windows actually has.
- **Careful by design** — anything destructive or disruptive asks first, and says exactly what will happen.
- **Admin only when needed** — actions that need elevation are marked with an `Admin` badge and raise a UAC prompt only at that moment. Or use *Restart as administrator* once.
- **Never stuck** — slow system queries run in the background; the window stays responsive.
- **Escape hatch on every page** — *Open in Windows* launches the original dialog.
- **Single portable `.exe`** — about 20 MB, no installer, no runtime.

## Screenshots

| File Explorer Options · Light | Power Options · Dark |
|---|---|
| <img src="docs/screenshots/explorer-light.png" alt="File Explorer Options"> | <img src="docs/screenshots/power-dark.png" alt="Power Options"> |

| Fonts · Light | Region · Dark |
|---|---|
| <img src="docs/screenshots/fonts-light.png" alt="Fonts"> | <img src="docs/screenshots/region-dark.png" alt="Region"> |

## Modules

### System

| Module | What you can do |
|---|---|
| **System** | Device and Windows details, copy specs, rename the PC, storage usage, startup apps on/off, user environment variables, lock / sign out / sleep / restart / shut down |
| **Security and Maintenance** | Firewall per network profile, antivirus status and scans, User Account Control level, recent threats, update history |
| **User Accounts** | Add a local account, set a password, switch Standard ↔ Administrator, enable, disable or delete an account |
| **Programs and Features** | Uninstall, change or repair programs, remove Store apps, turn Windows features on or off, export the list to CSV |
| **File History** | Back up now, clean up old versions, plus a copy-only *Quick backup* of your folders to another drive |
| **Recovery** | Create and list restore points, system protection, SFC / DISM / chkdsk, restart to advanced startup or UEFI |

### Hardware

| Module | What you can do |
|---|---|
| **Devices and Printers** | Default printer, test page, queue, pause, rename, remove, add a printer by address, enable or disable devices |
| **Mouse** | Pointer speed and precision, buttons, ClickLock, scrolling, trails, pointer size and scheme, double-click test pad |
| **Sound** | Output volume and mute, microphone level, default playback and recording device, system sound scheme |
| **Power Options** | Create, rename and delete plans, display / sleep / hibernate timers, power button and lid actions, battery health and reports |
| **Windows Mobility Center** | Quick tiles for brightness, volume, power plan, projection mode, presentation mode and lock |

### Network

| Module | What you can do |
|---|---|
| **Network and Sharing Center** | Adapters on/off, IP and DNS settings, saved Wi-Fi networks, sharing options, ping and DNS tests |
| **Internet Options** | Proxy server, bypass list and setup script, home page, TLS versions, browsing history, hosts file |

### Personalization

| Module | What you can do |
|---|---|
| **File Explorer Options** | 34 searchable options, clear history, reset folder views, restore defaults, restart File Explorer |
| **Fonts** | Install for you or for everyone, remove, filter, and preview each font in its own typeface |
| **Region** | Date, time, number and currency formats with live examples, regional format, country, time zone |

## Getting started

### Requirements

- Windows 10 or 11 (64-bit)
- [Rust](https://rustup.rs) 1.88 or newer (2024 edition)

### Build and run

```powershell
git clone https://github.com/EarthStrixDEV/RustControlPanel.git
cd RustControlPanel
cargo run --release
```

The finished program is `target\release\RustControlPanel.exe`. Copy it anywhere — it has no other files.

> **Building in a deep folder with the GNU toolchain?** MinGW's `dlltool` fails once paths pass 260 characters. Point Cargo at a short output folder:
>
> ```powershell
> $env:CARGO_TARGET_DIR = "C:\rcp-target"
> ```

### Command line

| Option | Purpose |
|---|---|
| `--page <id>` | Open on a module: `system`, `security`, `users`, `programs`, `file_history`, `recovery`, `devices`, `mouse`, `sound`, `power`, `mobility`, `network`, `internet`, `explorer`, `fonts`, `region` |
| `--theme light\|dark` | Start in a theme without changing the saved choice |
| `--screenshot <file.png>` | Render the window to a PNG and exit (add `--delay <seconds>` to wait for data) |

## Safety

This app changes real system settings. A few rules it follows:

- **Confirm first.** Deleting, disabling, resetting, restarting, or anything that can drop your connection or blank the screen shows a dialog naming the exact target.
- **Guard rails.** It refuses the changes most likely to lock you out — disabling your keyboard, mouse or system disk, deleting the account you are signed in with, removing core Windows fonts.
- **Honest about limits.** Settings controlled by your organization are shown as locked rather than silently failing. Where Windows offers no supported way to change something, the page links to the Windows dialog instead of faking it.
- **No network calls.** The app never contacts the internet on its own. The only outbound traffic is the ping and DNS tests you start yourself.

Many administrative actions need an administrator account. On a managed work PC, some will be unavailable.

## How it's built

```
src/
├── main.rs        Window, sidebar, search, theme switch, page host
├── theme.rs       Light and dark palettes, fonts, egui style
├── ui_kit.rs      Shared building blocks: cards, rows, toggles, menus, confirm dialog, banner
├── sys.rs         Windows access: registry, hidden PowerShell, elevation, background jobs
└── modules/       One file per Control Panel module
```

- **UI** — [egui](https://github.com/emilk/egui) / eframe, with [Phosphor](https://phosphoricons.com) icons and the system's Segoe UI font. Every page is assembled from the same small kit, which is what keeps 16 modules looking like one app.
- **System access** — the registry through [`winreg`](https://crates.io/crates/winreg), a handful of direct Win32 calls, and PowerShell for everything Windows only exposes through cmdlets.
- **Threading** — a `Loader` for reading and a `Job` for changing, both on background threads, so the UI thread never waits on Windows.

### Adding a module

1. Create `src/modules/<name>.rs` with a `Page` that implements `Module` and a `pub fn new() -> Box<dyn Module>`.
2. Register it in the `MODULES` table in `src/modules/mod.rs` with its title, icon, colour and search keywords.
3. Build the page from `ui_kit` helpers — `section`, `row`, `toggle_row`, `nav_row` and friends.

## Status

Early release. Every page has been built and visually checked in both themes, but most actions have not yet been exercised on a wide range of machines. If something misbehaves, the original dialog is one click away through *Open in Windows* — and an issue report is welcome.

---

<div align="center">
Built with Rust 🦀
</div>
