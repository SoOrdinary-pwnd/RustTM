//! Mini monitor: a small always-on-top glass card with CPU, GPU (+°C) and RAM, each with a
//! 60-second sparkline. Drag it anywhere; right-click (or ⋯) for corner presets.

use std::collections::VecDeque;

use egui::epaint::{Mesh, PathShape, PathStroke};
use egui::{Color32, CursorIcon, Id, Painter, Rect, Sense, Shape, Stroke, StrokeKind, Ui, pos2, vec2};

use super::icons;
use super::look::*;
use super::state::{HIST_LEN, Stats, fmt_gb};

pub const W: f32 = 244.0;
pub const H: f32 = 156.0;
/// More, with a line for the network.
pub const NET_H: f32 = 22.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    OpenRustTm,
    Menu,
    Close,
    DragStart,
}

pub struct View<'a> {
    pub stats: &'a Stats,
}

#[derive(Default)]
pub struct MiniUi;

pub fn ui(ui: &mut Ui, _st: &mut MiniUi, v: &View) -> Vec<Action> {
    let mut actions = Vec::new();
    begin_frame();
    let card = ui.max_rect().shrink(0.5);
    let p = ui.painter().clone();
    let radius = 14.0 * round_k();

    let bg = ui.interact(card, Id::unique("mini-bg"), Sense::click_and_drag());
    if bg.drag_started() {
        actions.push(Action::DragStart);
    }
    if bg.secondary_clicked() {
        actions.push(Action::Menu);
    }
    let hovered = ui.input(|i| i.pointer.hover_pos()).is_some_and(|q| card.contains(q));

    p.rect_filled(card, radius, glass(0.84));
    p.rect_stroke(card, radius, Stroke::new(1.0, hairline()), StrokeKind::Inside);

    let x0 = card.min.x + 14.0;
    let x1 = card.max.x - 12.0;

    // header
    let hy = card.min.y + 18.0;
    let open = ui
        .interact(Rect::from_min_max(pos2(x0 - 4.0, hy - 10.0), pos2(x0 + 80.0, hy + 10.0)), Id::unique("mini-open"), Sense::click())
        .on_hover_cursor(CursorIcon::PointingHand);
    // Plain title (click opens RustTM).
    let title = line(&p, "Resources", semibold(11.5), if open.hovered() { fg() } else { dim() });
    p.galley(pos2(x0, hy - title.size().y / 2.0), title, fg());
    if let Some(f) = v.stats.fps.filter(|_| !hovered) {
        let n = line(&p, &format!("{f:.0}"), semibold(13.0), fg());
        let l = line(&p, "FPS", semibold(10.0), faint());
        p.galley(pos2(x1 - l.size().x, hy - l.size().y / 2.0 + 0.5), l.clone(), fg());
        p.galley(pos2(x1 - l.size().x - 4.0 - n.size().x, hy - n.size().y / 2.0), n, fg());
    }
    if open.clicked() {
        actions.push(Action::OpenRustTm);
    }
    if hovered {
        for (i, id) in ["mini-close", "mini-menu"].into_iter().enumerate() {
            let c = pos2(x1 - 9.0 - i as f32 * 24.0, hy);
            let r = ui
                .interact(Rect::from_center_size(c, vec2(22.0, 22.0)), Id::unique(id), Sense::click())
                .on_hover_cursor(CursorIcon::PointingHand);
            if r.hovered() {
                p.circle_filled(c, 11.0, ink(0.12));
            }
            if i == 0 {
                icons::close(&p, c, 8.0, if r.hovered() { fg() } else { dim() });
            } else {
                icons::dots(&p, c, 10.0, if r.hovered() { fg() } else { dim() });
            }
            if r.clicked() {
                actions.push(if i == 0 { Action::Close } else { Action::Menu });
            }
        }
    }

    // rows
    let s = v.stats;
    let gpu_detail = match (s.gpu_temp, s.vram_used, s.vram_total) {
        (Some(t), _, _) => format!("{t}°C"),
        (None, Some(u), Some(t)) if t > 0 => format!("{} / {} GB", fmt_gb(u), fmt_gb(t)),
        _ => String::new(),
    };
    type Row<'a> = (&'a str, Option<f32>, String, &'a VecDeque<f32>, Color32);
    let rows: [Row; 3] = [
        ("CPU", Some(s.cpu), String::new(), &s.cpu_hist, cpu()),
        ("GPU", s.gpu, gpu_detail, &s.gpu_hist, gpu()),
        ("RAM", Some(s.mem_pct), format!("{} / {} GB", fmt_gb(s.mem_used), fmt_gb(s.mem_total)), &s.mem_hist, ram()),
    ];
    let mut y = card.min.y + 34.0;
    for (label, value, detail, hist, color) in rows {
        let lg = line(&p, label, semibold(10.0), faint());
        p.galley(pos2(x0, y), lg.clone(), fg());
        if !detail.is_empty() {
            let dg = line(&p, &detail, regular(10.5), dim());
            p.galley(pos2(x1 - dg.size().x, y - 0.5), dg, fg());
        }
        let vg = line(&p, &value.map(pct).unwrap_or_else(|| "–".into()), semibold(17.0), fg());
        p.galley(pos2(x0, y + 11.0), vg, fg());
        let spark = Rect::from_min_max(pos2(x0 + 52.0, y + 15.0), pos2(x1, y + 33.0));
        sparkline(&p, spark, hist, color);
        y += 38.0;
    }
    if let Some(n) = s.net {
        let cy = card.max.y - 17.0;
        let ping = line(&p, &n.ping.map_or("– ms".into(), |m| format!("{m} ms")), semibold(12.0), fg());
        p.galley(pos2(x1 - ping.size().x, cy - ping.size().y / 2.0), ping, fg());
        // Fixed places: the numbers change every second.
        for (x, up, v) in [(x0, false, n.down), (x0 + 88.0, true, n.up)] {
            arrow(&p, pos2(x + 4.0, cy), up);
            let g = line(&p, &super::traffic::speed(v), regular(12.0), dim());
            p.galley(pos2(x + 13.0, cy - g.size().y / 2.0), g, dim());
        }
    }
    actions
}

fn arrow(p: &Painter, c: egui::Pos2, up: bool) {
    let d = if up { -1.0 } else { 1.0 };
    let s = Stroke::new(1.4, if up { gpu() } else { cpu() });
    p.line_segment([pos2(c.x, c.y - 4.0 * d), pos2(c.x, c.y + 4.0 * d)], s);
    p.line_segment([pos2(c.x - 3.0, c.y + d), pos2(c.x, c.y + 4.0 * d)], s);
    p.line_segment([pos2(c.x + 3.0, c.y + d), pos2(c.x, c.y + 4.0 * d)], s);
}

/// Filled area + line, newest sample on the right, 0..100 scale.
fn sparkline(p: &Painter, r: Rect, hist: &VecDeque<f32>, color: Color32) {
    // baseline
    p.line_segment([pos2(r.min.x, r.max.y), pos2(r.max.x, r.max.y)], Stroke::new(1.0, ink(0.07)));
    if hist.len() < 2 {
        return;
    }
    let step = r.width() / (HIST_LEN - 1) as f32;
    let start = HIST_LEN - hist.len();
    let pts: Vec<_> = hist
        .iter()
        .enumerate()
        .map(|(i, v)| pos2(r.min.x + (start + i) as f32 * step, r.max.y - (v.clamp(0.0, 100.0) / 100.0) * r.height()))
        .collect();
    // gradient fill under the curve (vertical strips, so no convexity needed)
    let top = color.gamma_multiply(0.32);
    let bot = color.gamma_multiply(0.0);
    let mut mesh = Mesh::default();
    for q in &pts {
        mesh.colored_vertex(*q, top);
        mesh.colored_vertex(pos2(q.x, r.max.y), bot);
    }
    for k in 0..(pts.len() as u32 - 1) {
        let (a, b, c, d) = (2 * k, 2 * k + 1, 2 * k + 2, 2 * k + 3);
        mesh.add_triangle(a, b, c);
        mesh.add_triangle(c, b, d);
    }
    p.add(Shape::mesh(mesh));
    p.add(Shape::Path(PathShape {
        points: pts,
        closed: false,
        fill: Color32::TRANSPARENT,
        stroke: PathStroke::new(1.4, color),
    }));
}
