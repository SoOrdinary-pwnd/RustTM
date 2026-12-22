//! RustTM's own right-click menus: glass like the dock, with icons and switches.

use egui::{Color32, Painter, Pos2, Rect, Shape, Stroke, Vec2, pos2, vec2};

use super::anim::Spring;
use super::dock_ui::{Icon, app_icon, bright_accent};
use super::glyphs::{self, G};
use super::look::{RED, begin_frame, dim, faint, fg, hairline, ink, island_bg, island_bg_at, line, line_max, regular, round_k, semibold};
use super::shapes::{self, Fill};

const ROW: f32 = 34.0;
const RULE: f32 = 11.0;
const HEAD: f32 = 52.0;
const PAD: f32 = 7.0;
const TEXT_X: f32 = 40.0;
/// Room around the panel for the way it moves in.
pub const EDGE: f32 = 14.0;
const MIN_W: f32 = 208.0;
pub const MAX_W: f32 = 340.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mark {
    None,
    /// On or off.
    Switch(bool),
    /// One of several.
    Tick(bool),
}

#[derive(Clone, Debug, PartialEq)]
pub enum Entry {
    Item { id: usize, icon: Option<G>, text: String, mark: Mark, danger: bool, on: bool },
    Rule,
}

/// What the menu is about: shown at the top.
#[derive(Clone, Debug, PartialEq)]
pub struct Head {
    pub icon: Icon,
    pub title: String,
    pub sub: String,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Menu {
    pub head: Option<Head>,
    pub entries: Vec<Entry>,
}

impl Menu {
    fn push(&mut self, id: usize, icon: Option<G>, text: &str, mark: Mark, danger: bool) {
        self.entries.push(Entry::Item { id, icon, text: text.to_string(), mark, danger, on: true });
    }
    pub fn item(&mut self, id: usize, icon: G, text: &str) {
        self.push(id, Some(icon), text, Mark::None, false);
    }
    pub fn danger(&mut self, id: usize, icon: G, text: &str) {
        self.push(id, Some(icon), text, Mark::None, true);
    }
    pub fn switch(&mut self, id: usize, icon: G, text: &str, on: bool) {
        self.push(id, Some(icon), text, Mark::Switch(on), false);
    }
    pub fn tick(&mut self, id: usize, text: &str, on: bool) {
        self.push(id, None, text, Mark::Tick(on), false);
    }
    /// Only tells something.
    pub fn note(&mut self, text: &str, on: bool) {
        self.entries.push(Entry::Item { id: 0, icon: None, text: text.to_string(), mark: Mark::Tick(on), danger: false, on: false });
    }
    pub fn rule(&mut self) {
        if !matches!(self.entries.last(), None | Some(Entry::Rule)) {
            self.entries.push(Entry::Rule);
        }
    }

    pub fn height(&self) -> f32 {
        let rows: f32 = self.entries.iter().map(|e| if matches!(e, Entry::Rule) { RULE } else { ROW }).sum();
        rows + 2.0 * PAD + if self.head.is_some() { HEAD } else { 0.0 }
    }

    /// The entry an arrow key goes to.
    pub fn step(&self, from: Option<usize>, down: bool) -> Option<usize> {
        let n = self.entries.len();
        let good = |i: &usize| matches!(self.entries[*i], Entry::Item { on: true, .. });
        let at = |k: usize| match (from, down) {
            (Some(f), true) => (f + 1 + k) % n,
            (Some(f), false) => (f + 2 * n - 1 - k) % n,
            (None, true) => k,
            (None, false) => n - 1 - k,
        };
        (0..n).map(at).find(good)
    }

    pub fn id_at(&self, i: usize) -> Option<usize> {
        match self.entries.get(i) {
            Some(Entry::Item { id, on: true, .. }) => Some(*id),
            _ => None,
        }
    }
}

/// How wide the panel has to be for its texts.
fn width(p: &Painter, m: &Menu) -> f32 {
    let mut w = MIN_W;
    for e in &m.entries {
        if let Entry::Item { text, mark, .. } = e {
            let tail = match mark {
                Mark::Switch(_) => 58.0,
                Mark::Tick(_) => 40.0,
                Mark::None => 22.0,
            };
            w = w.max(TEXT_X + PAD + line(p, text, regular(13.5), fg()).size().x + tail);
        }
    }
    if let Some(h) = &m.head {
        w = w.max(PAD + 52.0 + line(p, &h.title, semibold(14.0), fg()).size().x + 20.0);
    }
    w.min(MAX_W).ceil()
}

#[derive(Default)]
pub struct MenuUi {
    here: Spring,
    glow: Vec<Spring>,
    press: Option<usize>,
    /// Chosen with the keyboard (until the pointer moves).
    pub key: Option<usize>,
    pointer: Option<Pos2>,
    last: Option<f64>,
    was_moving: bool,
}

pub struct Out {
    pub panel: Rect,
    pub radius: f32,
    pub opacity: f32,
    pub click: Option<usize>,
    pub animating: bool,
    pub hidden: bool,
}

/// `align`: where the panel is in the (wider) window, 0 = left, 1 = right. `up`: it stands on what it belongs to and rises from there.
pub fn ui(ui: &mut egui::Ui, st: &mut MenuUi, m: &Menu, align: f32, up: bool, shown: bool) -> Out {
    let base = ui.painter().clone();
    let full = ui.max_rect();
    let ppp = base.pixels_per_point();
    let (now, pointer, pressed, released) =
        ui.input(|i| (i.time, i.pointer.hover_pos(), i.pointer.any_pressed(), i.pointer.any_released()));
    let dt = st.last.map_or(1.0 / 60.0, |l| (now - l) as f32);
    let dt = if st.was_moving { dt.clamp(0.0, 0.1) } else { dt.clamp(0.0, 1.0 / 60.0) };
    st.last = Some(now);
    let mut moving = begin_frame();
    st.here.target = f32::from(u8::from(shown));
    moving |= st.here.update(dt, if shown { 0.26 } else { 0.15 }, if shown { 0.80 } else { 1.0 }, 0.004);
    let here = st.here.value;
    let slide = (1.0 - here) * if up { 10.0 } else { -8.0 };
    let h = m.height();
    let w = width(&base, m).min(full.width() - 2.0 * EDGE);
    let x = full.min.x + EDGE + ((full.width() - 2.0 * EDGE - w) * align * ppp).round() / ppp;
    let y = if up { full.max.y - EDGE - h } else { full.min.y + EDGE };
    let panel = Rect::from_min_size(pos2(x, y + slide), vec2(w, h));
    let radius = 15.0 * round_k().min(1.3);
    let mut out = Out { panel, radius, opacity: here.clamp(0.0, 1.0), click: None, animating: false, hidden: !shown && here < 0.01 };

    let mut p = base.clone();
    p.set_opacity(out.opacity);
    let pts = shapes::squircle(panel, radius, ppp);
    let mut bg = shapes::fill_convex(&pts, Fill::Color(island_bg()), ppp);
    for x in &mut bg.vertices {
        if x.color.a() > 0 {
            let t = (x.pos - panel.min) / panel.size().max(vec2(1.0, 1.0));
            x.color = island_bg_at(t.x, t.y, 0.0).to_opaque().gamma_multiply(0.86);
        }
    }
    p.add(Shape::mesh(bg));
    p.add(Shape::mesh(shapes::inner_ring(&pts, 1.0 / ppp, ink(0.20), ppp)));

    let mut y = panel.min.y + PAD;
    if let Some(hd) = &m.head {
        let c = pos2(panel.min.x + PAD + 23.0, y + (HEAD - 8.0) / 2.0);
        let min = pos2(((c.x - 15.0) * ppp).round() / ppp, ((c.y - 15.0) * ppp).round() / ppp);
        app_icon(&p, Rect::from_min_size(min, Vec2::splat(30.0)), hd.icon, false);
        let x = panel.min.x + PAD + 48.0;
        let room = panel.max.x - x - 14.0;
        let t = line_max(&p, &hd.title, semibold(14.0), fg(), room);
        if hd.sub.is_empty() {
            p.galley(pos2(x, c.y - t.size().y / 2.0), t, fg());
        } else {
            let s = line_max(&p, &hd.sub, regular(11.5), faint(), room);
            let top = c.y - (t.size().y + s.size().y) / 2.0;
            let th = t.size().y;
            p.galley(pos2(x, top), t, fg());
            p.galley(pos2(x, top + th), s, fg());
        }
        y += HEAD - 6.0;
        p.hline((panel.min.x + 14.0)..=(panel.max.x - 14.0), (y * ppp).round() / ppp + 0.5 / ppp, Stroke::new(1.0 / ppp, hairline()));
        y += 6.0;
    }

    // The pointer takes over from the keyboard as soon as it moves.
    if pointer != st.pointer {
        st.pointer = pointer;
        st.key = None;
    }
    st.glow.resize_with(m.entries.len(), Spring::default);
    let ready = shown && here > 0.5;
    let mut hover = None;
    for (i, e) in m.entries.iter().enumerate() {
        let Entry::Item { icon, text, mark, danger, on, .. } = e else {
            let yy = ((y + RULE / 2.0) * ppp).round() / ppp + 0.5 / ppp;
            p.hline((panel.min.x + 14.0)..=(panel.max.x - 14.0), yy, Stroke::new(1.0 / ppp, hairline()));
            y += RULE;
            continue;
        };
        let r = Rect::from_min_size(pos2(panel.min.x + PAD, y), vec2(w - 2.0 * PAD, ROW));
        y += ROW;
        let over = *on && ready && pointer.is_some_and(|q| r.contains(q));
        if over {
            hover = Some(i);
        }
        let lit = *on && (st.key == Some(i) || (over && st.key.is_none()));
        let g = &mut st.glow[i];
        g.target = f32::from(u8::from(lit));
        moving |= g.update(dt, if lit { 0.10 } else { 0.20 }, 1.0, 0.01);
        let a = g.value.clamp(0.0, 1.0);
        let down = lit && st.press == Some(i);
        if a > 0.01 {
            let c = if *danger { RED.gamma_multiply(a * if down { 1.0 } else { 0.88 }) } else { ink((0.12 + if down { 0.07 } else { 0.0 }) * a) };
            shapes::squircle_fill(&p, r.shrink2(vec2(0.0, 1.0)), 9.5 * round_k().min(1.2), Fill::Color(c));
        }
        let col = if !*on {
            faint()
        } else if *danger {
            soft_red().lerp_to_gamma(Color32::WHITE, a)
        } else {
            fg()
        };
        let cy = r.center().y;
        let ic = if *danger || !*on { col } else { dim().lerp_to_gamma(fg(), a) };
        if let Some(g) = icon {
            glyphs::draw(&p, pos2(r.min.x + 18.0, cy), if matches!(g, G::Close) { 14.0 } else { 17.0 }, ic, *g);
        }
        let x = if icon.is_some() || m.entries.iter().any(|e| matches!(e, Entry::Item { icon: Some(_), .. })) { panel.min.x + TEXT_X } else { r.min.x + 12.0 };
        let tail = match mark {
            Mark::Switch(_) => 50.0,
            Mark::Tick(_) => 32.0,
            Mark::None => 12.0,
        };
        let t = line_max(&p, text, regular(13.5), col, r.max.x - x - tail);
        p.galley(pos2(x, cy - t.size().y / 2.0), t, col);
        match mark {
            Mark::Switch(v) => switch(&p, pos2(r.max.x - 26.0, cy), *v),
            Mark::Tick(true) => {
                let c = pos2(r.max.x - 18.0, cy);
                let s = Stroke::new(1.8, if *on { bright_accent() } else { faint() });
                p.add(Shape::line(vec![c + vec2(-5.0, 0.3), c + vec2(-1.5, 3.8), c + vec2(5.0, -3.6)], s));
            }
            _ => {}
        }
    }
    if pressed {
        st.press = hover;
    }
    if released {
        let was = st.press.take();
        out.click = hover.filter(|h| was == Some(*h));
    }
    st.was_moving = moving;
    out.animating = moving && !out.hidden;
    out
}

/// Red that can be read on the dark and on the light glass.
fn soft_red() -> Color32 {
    super::look::by_light([255, 105, 97], [200, 30, 24])
}

fn switch(p: &Painter, c: Pos2, on: bool) {
    let r = Rect::from_center_size(c, vec2(30.0, 18.0));
    shapes::capsule(p, r, if on { bright_accent() } else { ink(0.18) });
    let x = if on { r.max.x - 9.0 } else { r.min.x + 9.0 };
    shapes::circle(p, pos2(x, c.y), 6.8, Color32::WHITE);
}

