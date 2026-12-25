//! macOS-inspired colour palette and egui style setup.

use eframe::egui::{self, Color32, CornerRadius, FontFamily, FontId, Stroke, TextStyle, Theme};

#[derive(Clone, Copy)]
pub struct Palette {
    pub dark: bool,
    /// Content area background.
    pub bg: Color32,
    /// Sidebar background.
    pub sidebar: Color32,
    /// Card (grouped section) background.
    pub card: Color32,
    /// Hairline separators and card borders.
    pub separator: Color32,
    /// Primary text.
    pub text: Color32,
    /// Secondary / descriptive text.
    pub text2: Color32,
    /// Tertiary text (placeholders, chevrons).
    pub text3: Color32,
    /// Accent (macOS blue).
    pub accent: Color32,
    /// Neutral control fill (buttons, search field, toggle-off track).
    pub control: Color32,
    pub control_hover: Color32,
    pub green: Color32,
    pub red: Color32,
    pub orange: Color32,
}

impl Palette {
    pub const LIGHT: Self = Self {
        dark: false,
        bg: Color32::from_rgb(0xF2, 0xF2, 0xF7),
        sidebar: Color32::from_rgb(0xE8, 0xE8, 0xED),
        card: Color32::from_rgb(0xFF, 0xFF, 0xFF),
        separator: Color32::from_rgb(0xDD, 0xDD, 0xE2),
        text: Color32::from_rgb(0x1D, 0x1D, 0x1F),
        text2: Color32::from_rgb(0x6E, 0x6E, 0x73),
        text3: Color32::from_rgb(0xA1, 0xA1, 0xA6),
        accent: Color32::from_rgb(0x00, 0x7A, 0xFF),
        control: Color32::from_rgb(0xE3, 0xE3, 0xE8),
        control_hover: Color32::from_rgb(0xD6, 0xD6, 0xDC),
        green: Color32::from_rgb(0x34, 0xC7, 0x59),
        red: Color32::from_rgb(0xFF, 0x3B, 0x30),
        orange: Color32::from_rgb(0xFF, 0x95, 0x00),
    };

    pub const DARK: Self = Self {
        dark: true,
        bg: Color32::from_rgb(0x1C, 0x1C, 0x1E),
        sidebar: Color32::from_rgb(0x26, 0x26, 0x29),
        card: Color32::from_rgb(0x2C, 0x2C, 0x2E),
        separator: Color32::from_rgb(0x3D, 0x3D, 0x41),
        text: Color32::from_rgb(0xF5, 0xF5, 0xF7),
        text2: Color32::from_rgb(0xA1, 0xA1, 0xA6),
        text3: Color32::from_rgb(0x6E, 0x6E, 0x73),
        accent: Color32::from_rgb(0x0A, 0x84, 0xFF),
        control: Color32::from_rgb(0x3A, 0x3A, 0x3D),
        control_hover: Color32::from_rgb(0x48, 0x48, 0x4C),
        green: Color32::from_rgb(0x30, 0xD1, 0x58),
        red: Color32::from_rgb(0xFF, 0x45, 0x3A),
        orange: Color32::from_rgb(0xFF, 0x9F, 0x0A),
    };

    pub fn of(dark: bool) -> Self {
        if dark { Self::DARK } else { Self::LIGHT }
    }
}

/// Load Segoe UI (Variable) as the UI font and register the Phosphor icon font.
pub fn install_fonts(ctx: &egui::Context) {
    let mut fonts = egui::FontDefinitions::default();
    egui_phosphor::add_to_fonts(&mut fonts, egui_phosphor::Variant::Regular);

    let windir = std::env::var("WINDIR").unwrap_or_else(|_| "C:\\Windows".into());
    let mut insert_at = 0;
    // Latin UI font first, then Thai-capable fallback.
    for (name, file) in [("ui", "segoeui.ttf"), ("ui-thai", "LeelawUI.ttf")] {
        if let Ok(bytes) = std::fs::read(format!("{windir}\\Fonts\\{file}")) {
            fonts
                .font_data
                .insert(name.into(), std::sync::Arc::new(egui::FontData::from_owned(bytes)));
            fonts
                .families
                .entry(FontFamily::Proportional)
                .or_default()
                .insert(insert_at, name.into());
            insert_at += 1;
        }
    }
    if let Ok(bytes) = std::fs::read(format!("{windir}\\Fonts\\seguisb.ttf")) {
        fonts
            .font_data
            .insert("ui-semibold".into(), std::sync::Arc::new(egui::FontData::from_owned(bytes)));
    }
    // "semibold" family: semibold face if present, then everything Proportional has.
    let mut semibold: Vec<String> = fonts
        .families
        .get(&FontFamily::Proportional)
        .cloned()
        .unwrap_or_default();
    if fonts.font_data.contains_key("ui-semibold") {
        semibold.insert(0, "ui-semibold".into());
    }
    fonts
        .families
        .insert(FontFamily::Name("semibold".into()), semibold);
    ctx.set_fonts(fonts);
}

pub fn semibold(size: f32) -> FontId {
    FontId::new(size, FontFamily::Name("semibold".into()))
}

/// Apply the palette to both egui themes.
pub fn install_style(ctx: &egui::Context) {
    for theme in [Theme::Light, Theme::Dark] {
        let p = Palette::of(theme == Theme::Dark);
        ctx.style_mut_of(theme, |style| {
            style.text_styles = [
                (TextStyle::Heading, semibold(26.0)),
                (TextStyle::Body, FontId::proportional(14.0)),
                (TextStyle::Button, FontId::proportional(14.0)),
                (TextStyle::Small, FontId::proportional(12.0)),
                (TextStyle::Monospace, FontId::monospace(13.0)),
            ]
            .into();
            style.spacing.item_spacing = egui::vec2(8.0, 6.0);
            style.spacing.button_padding = egui::vec2(12.0, 5.0);
            style.spacing.interact_size.y = 26.0;
            style.spacing.scroll.bar_width = 8.0;
            style.spacing.scroll.floating = true;

            let v = &mut style.visuals;
            v.dark_mode = p.dark;
            v.panel_fill = p.bg;
            v.window_fill = p.card;
            v.extreme_bg_color = p.control;
            v.faint_bg_color = p.control;
            v.override_text_color = Some(p.text);
            v.hyperlink_color = p.accent;
            v.selection.bg_fill = p.accent.gamma_multiply(0.35);
            v.selection.stroke = Stroke::new(1.0, p.accent);
            v.window_corner_radius = CornerRadius::same(12);
            v.menu_corner_radius = CornerRadius::same(10);
            v.window_stroke = Stroke::new(1.0, p.separator);

            let r = CornerRadius::same(7);
            let w = &mut v.widgets;
            w.noninteractive.bg_fill = p.card;
            w.noninteractive.weak_bg_fill = p.card;
            w.noninteractive.bg_stroke = Stroke::new(1.0, p.separator);
            w.noninteractive.fg_stroke = Stroke::new(1.0, p.text);
            w.noninteractive.corner_radius = r;

            w.inactive.bg_fill = p.control;
            w.inactive.weak_bg_fill = p.control;
            w.inactive.bg_stroke = Stroke::NONE;
            w.inactive.fg_stroke = Stroke::new(1.0, p.text);
            w.inactive.corner_radius = r;

            w.hovered.bg_fill = p.control_hover;
            w.hovered.weak_bg_fill = p.control_hover;
            w.hovered.bg_stroke = Stroke::NONE;
            w.hovered.fg_stroke = Stroke::new(1.0, p.text);
            w.hovered.corner_radius = r;
            w.hovered.expansion = 0.0;

            w.active.bg_fill = p.control_hover;
            w.active.weak_bg_fill = p.control_hover;
            w.active.bg_stroke = Stroke::NONE;
            w.active.fg_stroke = Stroke::new(1.0, p.text);
            w.active.corner_radius = r;
            w.active.expansion = 0.0;

            w.open = w.hovered;
        });
    }
}
