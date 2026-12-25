//! The 16 Control Panel modules and their sidebar metadata.

use eframe::egui::{Color32, Ui};

use crate::ui_kit::icons;

pub mod devices;
pub mod explorer;
pub mod file_history;
pub mod fonts;
pub mod internet;
pub mod mobility;
pub mod mouse;
pub mod network;
pub mod power;
pub mod programs;
pub mod recovery;
pub mod region;
pub mod security;
pub mod sound;
pub mod system;
pub mod users;

/// A settings page. Created lazily the first time the user opens it.
pub trait Module {
    /// Draw the page body (the shell already draws the title header and scroll area).
    fn ui(&mut self, ui: &mut Ui);
}

pub struct Meta {
    pub id: &'static str,
    pub title: &'static str,
    pub subtitle: &'static str,
    pub group: &'static str,
    pub icon: &'static str,
    pub color: Color32,
    /// Extra words the sidebar search should match.
    pub keywords: &'static str,
    /// Classic applet: a `Microsoft.*` canonical name (control.exe /name) or anything `start` can open.
    pub applet: &'static str,
    pub make: fn() -> Box<dyn Module>,
}

const fn rgb(hex: u32) -> Color32 {
    Color32::from_rgb((hex >> 16) as u8, (hex >> 8) as u8, hex as u8)
}

pub const MODULES: &[Meta] = &[
    Meta {
        id: "system",
        title: "System",
        subtitle: "Device name, processor, memory and Windows edition",
        group: "System",
        icon: icons::DESKTOP,
        color: rgb(0x8E8E93),
        keywords: "about pc computer name cpu ram windows version",
        applet: "Microsoft.System",
        make: system::new,
    },
    Meta {
        id: "security",
        title: "Security and Maintenance",
        subtitle: "Firewall, virus protection and User Account Control",
        group: "System",
        icon: icons::SHIELD_CHECK,
        color: rgb(0x007AFF),
        keywords: "defender antivirus firewall uac action center",
        applet: "Microsoft.ActionCenter",
        make: security::new,
    },
    Meta {
        id: "users",
        title: "User Accounts",
        subtitle: "Your account and other people on this PC",
        group: "System",
        icon: icons::USERS,
        color: rgb(0x5856D6),
        keywords: "password login sign-in account profile",
        applet: "Microsoft.UserAccounts",
        make: users::new,
    },
    Meta {
        id: "programs",
        title: "Programs and Features",
        subtitle: "Installed apps and Windows features",
        group: "System",
        icon: icons::PACKAGE,
        color: rgb(0xAF52DE),
        keywords: "uninstall apps software remove",
        applet: "Microsoft.ProgramsAndFeatures",
        make: programs::new,
    },
    Meta {
        id: "file_history",
        title: "File History",
        subtitle: "Automatic backups of your files",
        group: "System",
        icon: icons::CLOCK_CLOCKWISE,
        color: rgb(0x34C759),
        keywords: "backup restore versions",
        applet: "Microsoft.FileHistory",
        make: file_history::new,
    },
    Meta {
        id: "recovery",
        title: "Recovery",
        subtitle: "System Restore, recovery drive and advanced startup",
        group: "System",
        icon: icons::CLOCK_COUNTER_CLOCKWISE,
        color: rgb(0x30B0C7),
        keywords: "restore point reset repair",
        applet: "Microsoft.Recovery",
        make: recovery::new,
    },
    Meta {
        id: "devices",
        title: "Devices and Printers",
        subtitle: "Printers, scanners and connected devices",
        group: "Hardware",
        icon: icons::PRINTER,
        color: rgb(0x636366),
        keywords: "printer scanner bluetooth usb hardware",
        applet: "Microsoft.DevicesAndPrinters",
        make: devices::new,
    },
    Meta {
        id: "mouse",
        title: "Mouse",
        subtitle: "Pointer speed, buttons and scrolling",
        group: "Hardware",
        icon: icons::MOUSE,
        color: rgb(0x8E8E93),
        keywords: "pointer cursor scroll wheel double-click touchpad",
        applet: "Microsoft.Mouse",
        make: mouse::new,
    },
    Meta {
        id: "sound",
        title: "Sound",
        subtitle: "Playback and recording devices, system sounds",
        group: "Hardware",
        icon: icons::SPEAKER_HIGH,
        color: rgb(0xFF2D55),
        keywords: "audio volume speaker microphone headphones",
        applet: "Microsoft.Sound",
        make: sound::new,
    },
    Meta {
        id: "power",
        title: "Power Options",
        subtitle: "Power plans, sleep and battery",
        group: "Hardware",
        icon: icons::BATTERY_CHARGING,
        color: rgb(0x34C759),
        keywords: "battery sleep hibernate plan energy lid",
        applet: "Microsoft.PowerOptions",
        make: power::new,
    },
    Meta {
        id: "mobility",
        title: "Windows Mobility Center",
        subtitle: "Brightness, battery and presentation settings",
        group: "Hardware",
        icon: icons::LAPTOP,
        color: rgb(0x32ADE6),
        keywords: "brightness laptop display battery presentation",
        applet: "Microsoft.MobilityCenter",
        make: mobility::new,
    },
    Meta {
        id: "network",
        title: "Network and Sharing Center",
        subtitle: "Connections, adapters and sharing",
        group: "Network",
        icon: icons::WIFI_HIGH,
        color: rgb(0x007AFF),
        keywords: "wifi ethernet ip adapter lan internet connection",
        applet: "Microsoft.NetworkAndSharingCenter",
        make: network::new,
    },
    Meta {
        id: "internet",
        title: "Internet Options",
        subtitle: "Proxy, home page and connection settings",
        group: "Network",
        icon: icons::GLOBE,
        color: rgb(0x5AC8FA),
        keywords: "proxy browser home page security zones",
        applet: "Microsoft.InternetOptions",
        make: internet::new,
    },
    Meta {
        id: "explorer",
        title: "File Explorer Options",
        subtitle: "Hidden files, extensions and folder behaviour",
        group: "Personalization",
        icon: icons::FOLDER_OPEN,
        color: rgb(0xFF9F0A),
        keywords: "folder options hidden files extensions view",
        applet: "Microsoft.FolderOptions",
        make: explorer::new,
    },
    Meta {
        id: "fonts",
        title: "Fonts",
        subtitle: "Installed typefaces",
        group: "Personalization",
        icon: icons::TEXT_AA,
        color: rgb(0xFF9500),
        keywords: "typeface ttf otf text",
        applet: "Microsoft.Fonts",
        make: fonts::new,
    },
    Meta {
        id: "region",
        title: "Region",
        subtitle: "Date, time and number formats",
        group: "Personalization",
        icon: icons::GLOBE_HEMISPHERE_WEST,
        color: rgb(0x5E5CE6),
        keywords: "language locale date time currency format country",
        applet: "Microsoft.RegionAndLanguage",
        make: region::new,
    },
];
