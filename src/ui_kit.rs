//! Reusable macOS-style building blocks. Module pages should be built ONLY from
//! these helpers (plus plain `ui.label`, `ui.add_space`, `ui.horizontal`) so that
//! every page looks consistent in light and dark mode.
//!
//! Typical page:
//! ```ignore
//! section(ui, "General", |ui| {
//!     row(ui, "Device name", "DESKTOP-123");
//!     if toggle_row(ui, "Show hidden files", "Files marked hidden", &mut self.hidden) { /* apply */ }
//!     if nav_row(ui, icons::GEAR, "Advanced settings", "Opens the Windows dialog") { sys::control("Microsoft.System"); }
//! });
//! hint(ui, "Changes apply immediately.");
//! ```
//! Rows inside a `section`/`card` get hairline dividers automatically.
#![allow(dead_code)]

use eframe::egui::{
    self, Align, Align2, Color32, CornerRadius, FontId, Frame, Id, Layout, Margin, Response,
    RichText, Sense, Stroke, StrokeKind, TextFormat, Ui, text::LayoutJob, vec2,
};

pub use egui_phosphor::regular as icons;

use crate::theme::{Palette, semibold};

/// Current palette (follows the active light/dark theme).
pub fn pal(ui: &Ui) -> Palette {
    Palette::of(ui.visuals().dark_mode)
}

fn first_row_id() -> Id {
    Id::unique("kit_first_row")
}

fn row_begin(ui: &mut Ui) {
    let first = ui.data(|d| d.get_temp::<bool>(first_row_id())).unwrap_or(true);
    if !first {
        divider(ui);
    }
    ui.data_mut(|d| d.insert_temp(first_row_id(), false));
}

/// Hairline separator (rows add these automatically; rarely needed directly).
pub fn divider(ui: &mut Ui) {
    let p = pal(ui);
    let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), 1.0), Sense::hover());
    ui.painter().hline(rect.x_range(), rect.center().y, Stroke::new(1.0, p.separator));
}

/// Rounded card that groups rows. Use `section` when you want a title above it.
pub fn card(ui: &mut Ui, add: impl FnOnce(&mut Ui)) {
    let p = pal(ui);
    ui.data_mut(|d| d.insert_temp(first_row_id(), true));
    Frame::new()
        .fill(p.card)
        .corner_radius(CornerRadius::same(10))
        .stroke(Stroke::new(1.0, if p.dark { p.separator } else { Color32::from_black_alpha(14) }))
        .inner_margin(Margin::symmetric(14, 3))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.spacing_mut().item_spacing.y = 0.0;
            add(ui);
        });
    ui.data_mut(|d| d.insert_temp(first_row_id(), true));
    ui.add_space(6.0);
}

/// Titled card: small heading above a rounded group of rows.
pub fn section(ui: &mut Ui, title: &str, add: impl FnOnce(&mut Ui)) {
    let p = pal(ui);
    if !title.is_empty() {
        ui.add_space(10.0);
        ui.horizontal(|ui| {
            ui.add_space(4.0);
            ui.label(RichText::new(title).font(semibold(13.0)).color(p.text2));
        });
        ui.add_space(2.0);
    }
    card(ui, add);
}

/// Small explanatory text under a card.
pub fn hint(ui: &mut Ui, text: &str) {
    let p = pal(ui);
    ui.horizontal_wrapped(|ui| {
        ui.add_space(4.0);
        ui.label(RichText::new(text).size(12.0).color(p.text2));
    });
    ui.add_space(4.0);
}

fn label_job(p: &Palette, label: &str, desc: &str) -> LayoutJob {
    let mut job = LayoutJob::default();
    job.append(
        label,
        0.0,
        TextFormat { font_id: FontId::proportional(14.0), color: p.text, ..Default::default() },
    );
    if !desc.is_empty() {
        job.append(
            &format!("\n{desc}"),
            0.0,
            TextFormat { font_id: FontId::proportional(12.0), color: p.text2, ..Default::default() },
        );
    }
    job
}

fn row_impl<R>(
    ui: &mut Ui,
    icon: Option<(&str, Color32)>,
    label: &str,
    desc: &str,
    right: impl FnOnce(&mut Ui) -> R,
) -> R {
    row_begin(ui);
    let p = pal(ui);
    let h = if desc.is_empty() { 38.0 } else { 50.0 };
    ui.allocate_ui_with_layout(
        vec2(ui.available_width(), h),
        Layout::right_to_left(Align::Center),
        |ui| {
            ui.set_min_height(h);
            ui.spacing_mut().item_spacing = vec2(8.0, 0.0);
            let r = right(ui);
            ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                if let Some((glyph, color)) = icon {
                    ui.label(RichText::new(glyph).size(20.0).color(color));
                    ui.add_space(2.0);
                }
                ui.add(egui::Label::new(label_job(&p, label, desc)).wrap());
            });
            r
        },
    )
    .inner
}

/// Label on the left, read-only value on the right (selectable, secondary colour).
pub fn row(ui: &mut Ui, label: &str, value: &str) {
    let p = pal(ui);
    row_impl(ui, None, label, "", |ui| {
        ui.add(egui::Label::new(RichText::new(value).color(p.text2)).wrap());
    });
}

/// Label (+ optional description) on the left, any widget(s) on the right.
/// The closure's `ui` is laid out right-to-left: add the right-most widget first.
pub fn row_with<R>(ui: &mut Ui, label: &str, desc: &str, right: impl FnOnce(&mut Ui) -> R) -> R {
    row_impl(ui, None, label, desc, right)
}

/// Like `row_with` but with a leading Phosphor icon (e.g. `icons::PRINTER`).
/// Good for list items: printers, programs, users, adapters…
pub fn item_row<R>(
    ui: &mut Ui,
    icon: &str,
    title: &str,
    subtitle: &str,
    right: impl FnOnce(&mut Ui) -> R,
) -> R {
    let p = pal(ui);
    row_impl(ui, Some((icon, p.accent)), title, subtitle, right)
}

/// iOS/macOS style switch. Returns a response with `.clicked()` when toggled.
pub fn toggle(ui: &mut Ui, on: &mut bool) -> Response {
    let p = pal(ui);
    let size = vec2(38.0, 22.0);
    let (rect, mut resp) = ui.allocate_exact_size(size, Sense::click());
    if resp.clicked() {
        *on = !*on;
        resp.mark_changed();
    }
    let t = ui.ctx().animate_bool_responsive(resp.id, *on);
    let off = if p.dark { Color32::from_rgb(0x55, 0x55, 0x5A) } else { Color32::from_rgb(0xD1, 0xD1, 0xD6) };
    let track = lerp_color(off, p.green, t);
    let radius = rect.height() / 2.0;
    ui.painter().rect_filled(rect, radius, track);
    let cx = egui::lerp((rect.left() + radius)..=(rect.right() - radius), t);
    let c = egui::pos2(cx, rect.center().y);
    ui.painter().circle_filled(c + vec2(0.0, 0.5), radius - 1.5, Color32::from_black_alpha(40));
    ui.painter().circle_filled(c, radius - 2.0, Color32::WHITE);
    resp.on_hover_cursor(egui::CursorIcon::PointingHand)
}

/// Row with a switch on the right. Returns true when the user changed the value.
pub fn toggle_row(ui: &mut Ui, label: &str, desc: &str, on: &mut bool) -> bool {
    row_impl(ui, None, label, desc, |ui| toggle(ui, on).changed())
}

/// Clickable row with icon and chevron — use it to open a Windows dialog or sub-page.
/// Returns true when clicked.
pub fn nav_row(ui: &mut Ui, icon: &str, label: &str, desc: &str) -> bool {
    row_begin(ui);
    let p = pal(ui);
    let h = if desc.is_empty() { 40.0 } else { 52.0 };
    let (rect, resp) = ui.allocate_exact_size(vec2(ui.available_width(), h), Sense::click());
    let painter = ui.painter().with_clip_rect(rect.expand2(vec2(14.0, 0.0)));
    if resp.hovered() {
        painter.rect_filled(
            rect.expand2(vec2(8.0, -2.0)),
            7.0,
            if p.dark { Color32::from_white_alpha(10) } else { Color32::from_black_alpha(10) },
        );
    }
    let cy = rect.center().y;
    painter.text(
        egui::pos2(rect.left() + 11.0, cy),
        Align2::CENTER_CENTER,
        icon,
        FontId::proportional(20.0),
        p.accent,
    );
    let tx = rect.left() + 32.0;
    if desc.is_empty() {
        painter.text(egui::pos2(tx, cy), Align2::LEFT_CENTER, label, FontId::proportional(14.0), p.text);
    } else {
        painter.text(egui::pos2(tx, cy - 8.0), Align2::LEFT_CENTER, label, FontId::proportional(14.0), p.text);
        painter.text(egui::pos2(tx, cy + 10.0), Align2::LEFT_CENTER, desc, FontId::proportional(12.0), p.text2);
    }
    painter.text(
        egui::pos2(rect.right() - 6.0, cy),
        Align2::CENTER_CENTER,
        icons::CARET_RIGHT,
        FontId::proportional(14.0),
        p.text3,
    );
    resp.on_hover_cursor(egui::CursorIcon::PointingHand).clicked()
}

/// Neutral push button.
pub fn button(ui: &mut Ui, text: &str) -> Response {
    ui.add(egui::Button::new(RichText::new(text).size(13.0)).corner_radius(7))
}

/// Accent-coloured (blue) button for the main action.
pub fn primary_button(ui: &mut Ui, text: &str) -> Response {
    let p = pal(ui);
    ui.add(
        egui::Button::new(RichText::new(text).size(13.0).color(Color32::WHITE))
            .fill(p.accent)
            .corner_radius(7),
    )
}

/// Small tinted pill, e.g. `badge(ui, "Active", pal(ui).green)`.
pub fn badge(ui: &mut Ui, text: &str, color: Color32) {
    let galley = ui.painter().layout_no_wrap(text.to_string(), FontId::proportional(12.0), color);
    let (rect, _) = ui.allocate_exact_size(galley.size() + vec2(16.0, 6.0), Sense::hover());
    ui.painter().rect_filled(rect, rect.height() / 2.0, color.gamma_multiply(0.18));
    ui.painter().galley(rect.center() - galley.size() / 2.0, galley, color);
}

/// Rounded search box with a magnifier. Returns the text edit response (`.changed()`).
pub fn search_field(ui: &mut Ui, text: &mut String, hint: &str) -> Response {
    let p = pal(ui);
    Frame::new()
        .fill(p.control)
        .corner_radius(CornerRadius::same(8))
        .inner_margin(Margin::symmetric(8, 5))
        .show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 6.0;
                ui.label(RichText::new(icons::MAGNIFYING_GLASS).size(15.0).color(p.text2));
                ui.add(
                    egui::TextEdit::singleline(text)
                        .hint_text(RichText::new(hint).color(p.text3))
                        .frame(Frame::NONE)
                        .desired_width(f32::INFINITY),
                )
            })
            .inner
        })
        .inner
}

/// macOS segmented control. Returns true when the selection changed.
pub fn segmented(ui: &mut Ui, selected: &mut usize, labels: &[&str]) -> bool {
    let p = pal(ui);
    let galleys: Vec<_> = labels
        .iter()
        .map(|l| ui.painter().layout_no_wrap((*l).to_string(), FontId::proportional(13.0), p.text))
        .collect();
    let widths: Vec<f32> = galleys.iter().map(|g| g.size().x + 22.0).collect();
    let total = widths.iter().sum::<f32>() + 2.0 * (labels.len().saturating_sub(1)) as f32 + 4.0;
    // One allocation painted by hand, so the order is the same in any parent layout.
    let (outer, resp) = ui.allocate_exact_size(vec2(total, 28.0), Sense::hover());
    ui.painter().rect_filled(outer, 8.0, p.control);
    let mut changed = false;
    let mut x = outer.left() + 2.0;
    for (i, galley) in galleys.into_iter().enumerate() {
        let rect = egui::Rect::from_min_size(egui::pos2(x, outer.top() + 2.0), vec2(widths[i], 24.0));
        x += widths[i] + 2.0;
        let active = *selected == i;
        if active {
            let fill = if p.dark { Color32::from_rgb(0x63, 0x63, 0x68) } else { Color32::WHITE };
            ui.painter().rect_filled(rect, 6.0, fill);
            ui.painter().rect_stroke(
                rect,
                6.0,
                Stroke::new(1.0, Color32::from_black_alpha(18)),
                StrokeKind::Outside,
            );
        }
        ui.painter().galley(rect.center() - galley.size() / 2.0, galley, p.text);
        let r = ui.interact(rect, resp.id.with(i), Sense::click());
        if r.clicked() && !active {
            *selected = i;
            changed = true;
        }
    }
    changed
}

/// Row with a slider on the right. Returns the slider response
/// (`.changed()` while dragging, `.drag_stopped()` when released).
pub fn slider_row(
    ui: &mut Ui,
    label: &str,
    desc: &str,
    value: &mut f32,
    range: std::ops::RangeInclusive<f32>,
) -> Response {
    row_impl(ui, None, label, desc, |ui| {
        ui.spacing_mut().slider_width = 180.0;
        ui.add(egui::Slider::new(value, range).show_value(false).trailing_fill(true))
    })
}

/// Spinner + text, for content that is still loading.
pub fn loading(ui: &mut Ui, text: &str) {
    let p = pal(ui);
    row_begin(ui);
    ui.horizontal(|ui| {
        ui.set_min_height(38.0);
        ui.spinner();
        ui.label(RichText::new(text).color(p.text2));
    });
}

/// Centered placeholder for empty lists.
pub fn empty_state(ui: &mut Ui, icon: &str, text: &str) {
    let p = pal(ui);
    row_begin(ui);
    ui.vertical_centered(|ui| {
        ui.add_space(14.0);
        ui.label(RichText::new(icon).size(30.0).color(p.text3));
        ui.add_space(4.0);
        ui.label(RichText::new(text).color(p.text2));
        ui.add_space(14.0);
    });
}

/// Rounded-square coloured icon tile (like macOS Settings icons).
pub fn icon_tile(ui: &mut Ui, glyph: &str, color: Color32, size: f32) -> Response {
    let (rect, resp) = ui.allocate_exact_size(vec2(size, size), Sense::hover());
    paint_icon_tile(ui, rect, glyph, color);
    resp
}

pub fn paint_icon_tile(ui: &Ui, rect: egui::Rect, glyph: &str, color: Color32) {
    let r = rect.height() * 0.24;
    ui.painter().rect_filled(rect, r, color);
    // subtle top highlight for a little depth
    let top = egui::Rect::from_min_max(rect.min, egui::pos2(rect.right(), rect.center().y));
    ui.painter().rect_filled(
        top,
        CornerRadius { nw: r as u8, ne: r as u8, sw: 0, se: 0 },
        Color32::from_white_alpha(22),
    );
    ui.painter().text(
        rect.center(),
        Align2::CENTER_CENTER,
        glyph,
        FontId::proportional(rect.height() * 0.66),
        Color32::WHITE,
    );
}

pub fn lerp_color(a: Color32, b: Color32, t: f32) -> Color32 {
    let l = |x: u8, y: u8| (x as f32 + (y as f32 - x as f32) * t).round() as u8;
    Color32::from_rgb(l(a.r(), b.r()), l(a.g(), b.g()), l(a.b(), b.b()))
}

// ---------------------------------------------------------------- actions & input

/// Red button for destructive actions (always pair with a `Confirm`).
pub fn danger_button(ui: &mut Ui, text: &str) -> Response {
    let p = pal(ui);
    ui.add(
        egui::Button::new(RichText::new(text).size(13.0).color(p.red))
            .fill(p.red.gamma_multiply(0.14))
            .corner_radius(7),
    )
}

/// Single-line text box with the kit look. `width` in points.
pub fn text_field(ui: &mut Ui, text: &mut String, hint: &str, width: f32) -> Response {
    let p = pal(ui);
    ui.add(
        egui::TextEdit::singleline(text)
            .hint_text(RichText::new(hint).color(p.text3))
            .background_color(p.control)
            .margin(Margin::symmetric(8, 4))
            .desired_width(width),
    )
}

/// Like `text_field` but masks the characters.
pub fn password_field(ui: &mut Ui, text: &mut String, hint: &str, width: f32) -> Response {
    let p = pal(ui);
    ui.add(
        egui::TextEdit::singleline(text)
            .password(true)
            .hint_text(RichText::new(hint).color(p.text3))
            .background_color(p.control)
            .margin(Margin::symmetric(8, 4))
            .desired_width(width),
    )
}

/// Row with a text box on the right. Use `.lost_focus()` / a separate Apply button to commit.
pub fn text_row(ui: &mut Ui, label: &str, desc: &str, text: &mut String, hint: &str) -> Response {
    row_impl(ui, None, label, desc, |ui| text_field(ui, text, hint, 220.0))
}

/// Pop-up menu (combo box). `id` must be unique on the page. Returns true when changed.
pub fn dropdown(ui: &mut Ui, id: &str, selected: &mut usize, options: &[&str]) -> bool {
    let before = *selected;
    egui::ComboBox::from_id_salt(id)
        .selected_text(options.get(*selected).copied().unwrap_or("—").to_string())
        .show_ui(ui, |ui| {
            for (i, o) in options.iter().enumerate() {
                ui.selectable_value(selected, i, *o);
            }
        });
    *selected != before
}

/// Row with a pop-up menu on the right. Returns true when the selection changed.
pub fn dropdown_row(
    ui: &mut Ui,
    label: &str,
    desc: &str,
    selected: &mut usize,
    options: &[&str],
) -> bool {
    row_impl(ui, None, label, desc, |ui| dropdown(ui, label, selected, options))
}

/// "Are you sure?" dialog carrying a payload that describes the pending action.
///
/// ```ignore
/// // field:  confirm: Confirm<String>,
/// if danger_button(ui, "Remove").clicked() {
///     self.confirm.ask("Remove printer?", "“HP LaserJet” will be removed from this PC.", "Remove", true, name.clone());
/// }
/// // once per frame, anywhere in ui():
/// if let Some(name) = self.confirm.show(ui) { /* start the Job */ }
/// ```
pub struct Confirm<T> {
    pending: Option<ConfirmState<T>>,
}

struct ConfirmState<T> {
    title: String,
    body: String,
    ok: String,
    danger: bool,
    payload: T,
}

impl<T> Default for Confirm<T> {
    fn default() -> Self {
        Self { pending: None }
    }
}

impl<T> Confirm<T> {
    /// Open the dialog. `ok` is the confirm button text; `danger` makes it red.
    pub fn ask(&mut self, title: &str, body: &str, ok: &str, danger: bool, payload: T) {
        self.pending = Some(ConfirmState {
            title: title.into(),
            body: body.into(),
            ok: ok.into(),
            danger,
            payload,
        });
    }

    pub fn is_open(&self) -> bool {
        self.pending.is_some()
    }

    /// Draw the dialog if open. Returns the payload when the user confirms.
    pub fn show(&mut self, ui: &mut Ui) -> Option<T> {
        let state = self.pending.as_ref()?;
        let p = pal(ui);
        let mut decision: Option<bool> = None;
        let modal = egui::Modal::new(Id::unique("kit_confirm"))
            .frame(
                Frame::new()
                    .fill(p.card)
                    .corner_radius(CornerRadius::same(14))
                    .stroke(Stroke::new(1.0, p.separator))
                    .inner_margin(Margin::same(20)),
            )
            .show(ui.ctx(), |ui| {
                ui.set_width(340.0);
                ui.vertical_centered(|ui| {
                    let (glyph, color) = if state.danger {
                        (icons::WARNING, p.red)
                    } else {
                        (icons::QUESTION, p.accent)
                    };
                    ui.label(RichText::new(glyph).size(34.0).color(color));
                    ui.add_space(4.0);
                    ui.label(RichText::new(&state.title).font(semibold(16.0)));
                    ui.add_space(2.0);
                    ui.label(RichText::new(&state.body).size(13.0).color(p.text2));
                });
                ui.add_space(14.0);
                ui.columns(2, |cols| {
                    cols[0].vertical_centered_justified(|ui| {
                        if button(ui, "Cancel").clicked() {
                            decision = Some(false);
                        }
                    });
                    cols[1].vertical_centered_justified(|ui| {
                        let r = if state.danger {
                            ui.add(
                                egui::Button::new(
                                    RichText::new(&state.ok).size(13.0).color(Color32::WHITE),
                                )
                                .fill(p.red)
                                .corner_radius(7),
                            )
                        } else {
                            primary_button(ui, &state.ok)
                        };
                        if r.clicked() {
                            decision = Some(true);
                        }
                    });
                });
            });
        if modal.should_close() && decision.is_none() {
            decision = Some(false);
        }
        match decision {
            Some(true) => self.pending.take().map(|s| s.payload),
            Some(false) => {
                self.pending = None;
                None
            }
            None => None,
        }
    }
}

/// Result/progress strip shown at the top of a page.
///
/// ```ignore
/// // fields:  banner: Banner, job: sys::Job
/// // first thing in ui():
/// if let Some(result) = self.banner.track(ui, &mut self.job) {
///     if result.is_ok() { /* reload data */ }
/// }
/// ```
#[derive(Default)]
pub struct Banner {
    msg: Option<(bool, String, std::time::Instant)>,
}

impl Banner {
    pub fn ok(&mut self, text: impl Into<String>) {
        self.msg = Some((true, text.into(), std::time::Instant::now()));
    }

    pub fn err(&mut self, text: impl Into<String>) {
        self.msg = Some((false, text.into(), std::time::Instant::now()));
    }

    /// Show a spinner while `job` runs, then its result (success fades after a few seconds).
    /// Returns the job's result once, on the frame it finishes.
    pub fn track(&mut self, ui: &mut Ui, job: &mut crate::sys::Job) -> Option<Result<String, String>> {
        let finished = job.poll(ui.ctx());
        if let Some(r) = &finished {
            match r {
                Ok(m) => self.ok(if m.is_empty() { "Done" } else { m.as_str() }),
                Err(e) => self.err(e.as_str()),
            }
        }
        let p = pal(ui);
        if job.busy() {
            strip(ui, p.accent, |ui| {
                ui.spinner();
                ui.label(RichText::new(job.label()).color(p.text));
            });
        } else {
            self.show(ui);
        }
        finished
    }

    /// Draw the current message (if any). `track` already calls this.
    pub fn show(&mut self, ui: &mut Ui) {
        let p = pal(ui);
        let Some((ok, text, at)) = &self.msg else { return };
        let ttl = if *ok { 5.0 } else { 12.0 };
        if at.elapsed().as_secs_f32() > ttl {
            self.msg = None;
            return;
        }
        ui.ctx().request_repaint_after(std::time::Duration::from_millis(500));
        let (color, glyph) = if *ok { (p.green, icons::CHECK_CIRCLE) } else { (p.red, icons::WARNING_CIRCLE) };
        let mut dismiss = false;
        strip(ui, color, |ui| {
            ui.label(RichText::new(glyph).size(18.0).color(color));
            ui.add(egui::Label::new(RichText::new(text).color(p.text)).wrap());
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if ui
                    .add(egui::Button::new(RichText::new(icons::X).size(13.0).color(p.text2)).frame(false))
                    .clicked()
                {
                    dismiss = true;
                }
            });
        });
        if dismiss {
            self.msg = None;
        }
    }
}

fn strip(ui: &mut Ui, color: Color32, add: impl FnOnce(&mut Ui)) {
    Frame::new()
        .fill(color.gamma_multiply(0.14))
        .corner_radius(CornerRadius::same(10))
        .inner_margin(Margin::symmetric(12, 8))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal(|ui| add(ui));
        });
    ui.add_space(6.0);
}

/// Small "needs administrator" marker to put next to actions that will show a UAC prompt.
/// Draws nothing when the app is already elevated.
pub fn admin_badge(ui: &mut Ui) {
    if !crate::sys::is_admin() {
        let p = pal(ui);
        badge(ui, &format!("{} Admin", icons::SHIELD_CHECK), p.orange);
    }
}
