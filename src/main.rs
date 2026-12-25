//! RustControlPanel — a macOS-style front end for the classic Windows Control Panel.
#![windows_subsystem = "windows"]

mod modules;
mod sys;
mod theme;
mod ui_kit;

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use eframe::egui::{
    self, Align, Align2, Color32, FontId, Frame, Layout, Margin, RichText, ScrollArea, Sense,
    ThemePreference, ViewportCommand, vec2,
};

use modules::{MODULES, Module};
use theme::{Palette, semibold};
use ui_kit::icons;

const APP_NAME: &str = "RustControlPanel";
const SIDEBAR_WIDTH: f32 = 252.0;
const CONTENT_MAX_WIDTH: f32 = 760.0;

/// `--screenshot <file.png> [--page <id>] [--theme light|dark] [--delay <secs>]`
/// renders one frame to a PNG and exits (used for visual checks).
struct Shot {
    path: PathBuf,
    delay: Duration,
    requested: bool,
    done: Arc<AtomicBool>,
}

struct App {
    pages: Vec<Option<Box<dyn Module>>>,
    selected: usize,
    search: String,
    /// 0 = Light, 1 = Dark, 2 = Auto
    theme_idx: usize,
    titlebar_dark: Option<bool>,
    started: Instant,
    shot: Option<Shot>,
}

fn settings_file() -> Option<PathBuf> {
    let dir = PathBuf::from(std::env::var_os("APPDATA")?).join(APP_NAME);
    std::fs::create_dir_all(&dir).ok()?;
    Some(dir.join("theme.txt"))
}

fn theme_pref(idx: usize) -> ThemePreference {
    match idx {
        0 => ThemePreference::Light,
        1 => ThemePreference::Dark,
        _ => ThemePreference::System,
    }
}

impl App {
    fn new(cc: &eframe::CreationContext<'_>) -> Self {
        theme::install_fonts(&cc.egui_ctx);
        theme::install_style(&cc.egui_ctx);

        let args: Vec<String> = std::env::args().collect();
        let arg = |name: &str| {
            args.iter()
                .position(|a| a == name)
                .and_then(|i| args.get(i + 1))
                .cloned()
        };

        let mut theme_idx = settings_file()
            .and_then(|f| std::fs::read_to_string(f).ok())
            .and_then(|s| s.trim().parse::<usize>().ok())
            .filter(|i| *i <= 2)
            .unwrap_or(2);
        match arg("--theme").as_deref() {
            Some("light") => theme_idx = 0,
            Some("dark") => theme_idx = 1,
            _ => {}
        }
        cc.egui_ctx.set_theme(theme_pref(theme_idx));

        let selected = arg("--page")
            .and_then(|id| MODULES.iter().position(|m| m.id == id))
            .unwrap_or(0);

        let shot = arg("--screenshot").map(|p| Shot {
            path: PathBuf::from(p),
            delay: Duration::from_secs_f32(
                arg("--delay").and_then(|d| d.parse().ok()).unwrap_or(4.0),
            ),
            requested: false,
            done: Arc::new(AtomicBool::new(false)),
        });

        Self {
            pages: MODULES.iter().map(|_| None).collect(),
            selected,
            search: String::new(),
            theme_idx,
            titlebar_dark: None,
            started: Instant::now(),
            shot,
        }
    }

    fn set_theme(&mut self, ctx: &egui::Context, idx: usize) {
        self.theme_idx = idx;
        ctx.set_theme(theme_pref(idx));
        if self.shot.is_none() {
            if let Some(f) = settings_file() {
                let _ = std::fs::write(f, idx.to_string());
            }
        }
    }

    fn sidebar(&mut self, ui: &mut egui::Ui) {
        let p = ui_kit::pal(ui);

        egui::Panel::bottom("theme_switch")
            .frame(Frame::new().inner_margin(Margin { left: 4, right: 4, top: 8, bottom: 2 }))
            .show_separator_line(false)
            .resizable(false)
            .show(ui, |ui| {
                if sys::is_admin() {
                    ui.horizontal(|ui| {
                        ui.add_space(4.0);
                        ui.label(
                            RichText::new(format!("{} Running as administrator", icons::SHIELD_CHECK))
                                .size(12.0)
                                .color(p.green),
                        );
                    });
                } else if ui
                    .add(
                        egui::Button::new(
                            RichText::new(format!("{} Restart as administrator", icons::SHIELD_CHECK))
                                .size(12.0)
                                .color(p.text2),
                        )
                        .frame(false),
                    )
                    .on_hover_text("Some actions need administrator rights. Restarting elevated avoids a prompt for each one.")
                    .clicked()
                    && let Ok(exe) = std::env::current_exe()
                {
                    let ctx = ui.ctx().clone();
                    let exe = exe.display().to_string();
                    std::thread::spawn(move || {
                        let script = format!("Start-Process '{}' -Verb RunAs", sys::psq(&exe));
                        // Only close this window if the elevated copy actually started.
                        if sys::ps_result(&script).is_ok() {
                            ctx.send_viewport_cmd(ViewportCommand::Close);
                        }
                    });
                }
                ui.add_space(4.0);
                let mut idx = self.theme_idx;
                let labels = [
                    &format!("{} Light", icons::SUN) as &str,
                    &format!("{} Dark", icons::MOON),
                    &format!("{} Auto", icons::CIRCLE_HALF),
                ];
                if ui_kit::segmented(ui, &mut idx, &labels) {
                    self.set_theme(ui.ctx(), idx);
                }
            });

        ui.add_space(2.0);
        ui_kit::search_field(ui, &mut self.search, "Search");
        ui.add_space(6.0);

        let query = self.search.trim().to_lowercase();
        ScrollArea::vertical().auto_shrink(false).show(ui, |ui| {
            ui.spacing_mut().item_spacing.y = 1.0;
            let mut last_group = "";
            let mut any = false;
            for (i, m) in MODULES.iter().enumerate() {
                if !query.is_empty()
                    && !m.title.to_lowercase().contains(&query)
                    && !m.keywords.contains(&query)
                    && !m.subtitle.to_lowercase().contains(&query)
                {
                    continue;
                }
                any = true;
                if query.is_empty() && m.group != last_group {
                    ui.add_space(if last_group.is_empty() { 2.0 } else { 12.0 });
                    ui.horizontal(|ui| {
                        ui.add_space(8.0);
                        ui.label(RichText::new(m.group).font(semibold(11.5)).color(p.text3));
                    });
                    ui.add_space(3.0);
                    last_group = m.group;
                }

                let selected = self.selected == i;
                let (rect, resp) =
                    ui.allocate_exact_size(vec2(ui.available_width(), 32.0), Sense::click());
                let t = ui.ctx().animate_bool_responsive(resp.id.with("hover"), resp.hovered());
                if selected {
                    ui.painter().rect_filled(rect, 7.0, p.accent);
                } else if t > 0.0 {
                    let a = (if p.dark { 16.0 } else { 14.0 } * t) as u8;
                    let c = if p.dark { Color32::from_white_alpha(a) } else { Color32::from_black_alpha(a) };
                    ui.painter().rect_filled(rect, 7.0, c);
                }
                let tile = egui::Rect::from_center_size(
                    egui::pos2(rect.left() + 20.0, rect.center().y),
                    vec2(22.0, 22.0),
                );
                ui_kit::paint_icon_tile(ui, tile, m.icon, m.color);
                ui.painter().text(
                    egui::pos2(rect.left() + 40.0, rect.center().y),
                    Align2::LEFT_CENTER,
                    m.title,
                    FontId::proportional(13.5),
                    if selected { Color32::WHITE } else { p.text },
                );
                if resp.on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
                    self.selected = i;
                }
            }
            if !any {
                ui.add_space(24.0);
                ui.vertical_centered(|ui| {
                    ui.label(RichText::new("No results").color(p.text2));
                });
            }
        });
    }

    fn content(&mut self, ui: &mut egui::Ui) {
        let p = ui_kit::pal(ui);
        let m = &MODULES[self.selected];
        let page = self.pages[self.selected].get_or_insert_with(|| (m.make)());

        ScrollArea::vertical()
            .id_salt(m.id)
            .auto_shrink(false)
            .show(ui, |ui| {
                let side = ((ui.available_width() - CONTENT_MAX_WIDTH) / 2.0).max(28.0);
                Frame::new()
                    .inner_margin(Margin { left: side as i8, right: side as i8, top: 22, bottom: 28 })
                    .show(ui, |ui| {
                        ui.horizontal(|ui| {
                            ui_kit::icon_tile(ui, m.icon, m.color, 44.0);
                            ui.add_space(6.0);
                            ui.vertical(|ui| {
                                ui.spacing_mut().item_spacing.y = 0.0;
                                ui.label(RichText::new(m.title).font(semibold(24.0)));
                                ui.label(RichText::new(m.subtitle).size(13.0).color(p.text2));
                            });
                            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                let text = format!("Open in Windows  {}", icons::ARROW_SQUARE_OUT);
                                if ui_kit::button(ui, &text)
                                    .on_hover_text("Open the classic Windows dialog for this item")
                                    .clicked()
                                {
                                    if m.applet.starts_with("Microsoft.") {
                                        sys::control(m.applet);
                                    } else {
                                        sys::open(m.applet);
                                    }
                                }
                            });
                        });
                        ui.add_space(10.0);
                        page.ui(ui);
                    });
            });
    }

    fn handle_screenshot(&mut self, ctx: &egui::Context) {
        let Some(shot) = &mut self.shot else { return };
        ctx.request_repaint();
        if shot.done.load(Ordering::Relaxed) {
            ctx.send_viewport_cmd(ViewportCommand::Close);
        } else if !shot.requested && self.started.elapsed() >= shot.delay {
            shot.requested = true;
            let (path, done) = (shot.path.clone(), shot.done.clone());
            ctx.request_screenshot(move |img| {
                let bytes: Vec<u8> = img.pixels().iter().flat_map(|c| c.to_array()).collect();
                let _ = image::save_buffer(
                    &path,
                    &bytes,
                    img.resolution()[0] as u32,
                    img.resolution()[1] as u32,
                    image::ColorType::Rgba8,
                );
                done.store(true, Ordering::Relaxed);
            });
        }
    }
}

impl eframe::App for App {
    fn clear_color(&self, visuals: &egui::Visuals) -> [f32; 4] {
        Palette::of(visuals.dark_mode).bg.to_normalized_gamma_f32()
    }

    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        let p = ui_kit::pal(ui);

        // Keep the native title bar in step with the app theme.
        if self.titlebar_dark != Some(p.dark) {
            self.titlebar_dark = Some(p.dark);
            ctx.send_viewport_cmd(ViewportCommand::SetTheme(if p.dark {
                egui::SystemTheme::Dark
            } else {
                egui::SystemTheme::Light
            }));
        }

        egui::Panel::left("sidebar")
            .exact_size(SIDEBAR_WIDTH)
            .resizable(false)
            .show_separator_line(false)
            .frame(Frame::new().fill(p.sidebar).inner_margin(Margin::same(10)))
            .show(ui, |ui| self.sidebar(ui));

        egui::CentralPanel::default()
            .frame(Frame::new().fill(p.bg))
            .show(ui, |ui| self.content(ui));

        // Hairline between sidebar and content.
        let screen = ctx.content_rect();
        ui.painter().vline(
            SIDEBAR_WIDTH + 20.0,
            screen.y_range(),
            egui::Stroke::new(1.0, p.separator),
        );

        self.handle_screenshot(&ctx);
    }
}

fn main() -> eframe::Result {
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("Control Panel")
            .with_inner_size([1080.0, 850.0])
            .with_min_inner_size([820.0, 520.0]),
        ..Default::default()
    };
    eframe::run_native(APP_NAME, options, Box::new(|cc| Ok(Box::new(App::new(cc)))))
}
