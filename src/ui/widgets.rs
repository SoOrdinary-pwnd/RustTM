//! Windows 11 (Fluent) style controls that egui doesn't draw that way by itself:
//! a slider with a thin accent rail and a small ringed thumb, and a checkbox that
//! fills with the accent colour when ticked.

use std::ops::RangeInclusive;

use egui::{Align, Color32, Key, Layout, Rect, Response, RichText, Sense, Stroke, StrokeKind, Ui, WidgetInfo, pos2, vec2};

fn accent(ui: &Ui) -> Color32 {
    ui.visuals().hyperlink_color
}

/// Black or white, whichever reads better on `c`.
pub fn on_color(c: Color32) -> Color32 {
    let lum = 0.2126 * c.r() as f32 + 0.7152 * c.g() as f32 + 0.0722 * c.b() as f32;
    if lum > 150.0 { Color32::BLACK } else { Color32::WHITE }
}

/// Fluent slider: 4 px rail filled with the accent colour up to the value, a 14 px thumb
/// (light ring around an accent dot that grows on hover), and the value as plain text.
///
/// `log` spreads the range logarithmically (e.g. 250 ms … 5000 ms). `step` > 0 snaps.
/// The returned response is the slider's: use `changed()`, `dragged()`, `drag_stopped()`.
pub fn slider(
    ui: &mut Ui,
    value: &mut f64,
    range: RangeInclusive<f64>,
    step: f64,
    log: bool,
    fmt: &dyn Fn(f64) -> String,
) -> Response {
    let (lo, hi) = (*range.start(), *range.end());
    let width = ui.spacing().slider_width;
    let h = 24.0;
    let label_w = 64.0;
    ui.allocate_ui_with_layout(vec2(width + 8.0 + label_w, h), Layout::left_to_right(Align::Center), |ui| {
        let (rect, mut resp) = ui.allocate_exact_size(vec2(width, h), Sense::click_and_drag());
        let pad = 9.0;
        let (x0, x1) = (rect.left() + pad, rect.right() - pad);
        let to_t = |v: f64| -> f32 {
            let t = if log && lo > 0.0 {
                (v.max(lo).ln() - lo.ln()) / (hi.ln() - lo.ln())
            } else {
                (v - lo) / (hi - lo).max(f64::EPSILON)
            };
            t.clamp(0.0, 1.0) as f32
        };
        let from_t = |t: f32| -> f64 {
            let t = t.clamp(0.0, 1.0) as f64;
            if log && lo > 0.0 { (lo.ln() + t * (hi.ln() - lo.ln())).exp() } else { lo + t * (hi - lo) }
        };
        let snap = |v: f64| -> f64 {
            let v = if step > 0.0 { (v / step).round() * step } else { v };
            v.clamp(lo, hi)
        };

        let mut new = *value;
        if let Some(p) = resp.interact_pointer_pos() {
            new = snap(from_t((p.x - x0) / (x1 - x0).max(1.0)));
        }
        if resp.has_focus() {
            let (dec, inc) = ui.input(|i| {
                (
                    i.key_pressed(Key::ArrowLeft) || i.key_pressed(Key::ArrowDown),
                    i.key_pressed(Key::ArrowRight) || i.key_pressed(Key::ArrowUp),
                )
            });
            if dec || inc {
                let dir = if inc { 1.0f64 } else { -1.0 };
                new = if log || step <= 0.0 {
                    snap(from_t(to_t(*value) + dir as f32 * 0.05))
                } else {
                    snap(*value + dir * step)
                };
            }
        }
        if (new - *value).abs() > f64::EPSILON * value.abs().max(1.0) {
            *value = new;
            resp.mark_changed();
        }
        let shown = *value;
        resp.widget_info(|| WidgetInfo::slider(ui.is_enabled(), shown, ""));

        if ui.is_rect_visible(rect) {
            let v = ui.visuals();
            let enabled = ui.is_enabled();
            let acc = if enabled { accent(ui) } else { v.weak_text_color() };
            let dark = v.dark_mode;
            let cy = rect.center().y;
            let tx = egui::lerp(x0..=x1, to_t(*value));
            let painter = ui.painter();
            let rail = Rect::from_min_max(pos2(x0, cy - 2.0), pos2(x1, cy + 2.0));
            let rail_bg = if dark { Color32::from_white_alpha(70) } else { Color32::from_black_alpha(70) };
            painter.rect_filled(rail, 2.0, rail_bg);
            painter.rect_filled(Rect::from_min_max(rail.min, pos2(tx, rail.max.y)), 2.0, acc);

            // Thumb: light ring (surface colour + hairline border) around the accent dot.
            let hot = resp.hovered() || resp.dragged() || resp.has_focus();
            let ring = if dark { Color32::from_gray(69) } else { Color32::WHITE };
            let c = pos2(tx, cy);
            painter.circle(c, 9.0, ring, Stroke::new(1.0, if dark { Color32::from_white_alpha(24) } else { Color32::from_black_alpha(30) }));
            let dot = if resp.dragged() {
                4.5
            } else if hot {
                6.5
            } else {
                5.0
            };
            let dot = ui.ctx().animate_value_with_time(resp.id.with("dot"), dot, 0.08);
            painter.circle_filled(c, dot, acc);
            if resp.has_focus() {
                painter.rect_stroke(rect.shrink(1.0), 4.0, Stroke::new(1.0, v.strong_text_color().gamma_multiply(0.6)), StrokeKind::Inside);
            }
        }
        let resp = resp.on_hover_cursor(egui::CursorIcon::PointingHand);
        let text = fmt(*value);
        ui.add_sized(vec2(label_w, h), egui::Label::new(RichText::new(text)).selectable(false));
        resp
    })
    .inner
}

/// `slider` for an f32.
pub fn slider_f32(ui: &mut Ui, value: &mut f32, range: RangeInclusive<f32>, step: f32, fmt: &dyn Fn(f32) -> String) -> Response {
    let mut v = *value as f64;
    let r = slider(ui, &mut v, (*range.start() as f64)..=(*range.end() as f64), step as f64, false, &|x| fmt(x as f32));
    *value = v as f32;
    r
}

/// Fluent checkbox: 18 px rounded box; ticked = accent fill with a contrasting check mark.
pub fn checkbox(ui: &mut Ui, on: &mut bool, text: &str) -> Response {
    let font = egui::TextStyle::Body.resolve(ui.style());
    let galley = ui.painter().layout_no_wrap(text.to_owned(), font, ui.visuals().text_color());
    let box_side = 18.0;
    let gap = if text.is_empty() { 0.0 } else { 8.0 };
    let size = vec2(box_side + gap + galley.size().x, box_side.max(galley.size().y).max(ui.spacing().interact_size.y));
    let (rect, mut resp) = ui.allocate_exact_size(size, Sense::click());
    if resp.clicked() {
        *on = !*on;
        resp.mark_changed();
    }
    let checked = *on;
    resp.widget_info(|| WidgetInfo::selected(egui::Role::CheckBox, ui.is_enabled(), checked, text));
    if ui.is_rect_visible(rect) {
        let v = ui.visuals();
        let acc = if ui.is_enabled() { accent(ui) } else { v.weak_text_color() };
        let b = Rect::from_center_size(pos2(rect.left() + box_side / 2.0, rect.center().y), vec2(box_side, box_side));
        let painter = ui.painter();
        if checked {
            let fill = if resp.hovered() { acc.gamma_multiply(0.9) } else { acc };
            painter.rect_filled(b, 4.0, fill);
            let mark = on_color(acc);
            let pts = vec![pos2(b.left() + 4.5, b.center().y + 0.5), pos2(b.left() + 7.5, b.bottom() - 5.0), pos2(b.right() - 4.0, b.top() + 5.0)];
            painter.add(egui::Shape::line(pts, Stroke::new(1.6, mark)));
        } else {
            let fill = if resp.hovered() { v.widgets.hovered.weak_bg_fill } else { v.widgets.inactive.weak_bg_fill };
            let border = if v.dark_mode { Color32::from_white_alpha(140) } else { Color32::from_black_alpha(130) };
            painter.rect(b.shrink(0.5), 4.0, fill, Stroke::new(1.0, border), StrokeKind::Inside);
        }
        if !text.is_empty() {
            let pos = pos2(b.right() + gap, rect.center().y - galley.size().y / 2.0);
            let color = if ui.is_enabled() { v.text_color() } else { v.weak_text_color() };
            painter.galley(pos, galley, color);
        }
    }
    resp.on_hover_cursor(egui::CursorIcon::PointingHand)
}
