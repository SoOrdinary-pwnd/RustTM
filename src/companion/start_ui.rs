//! The picture of RustTM's Start menu: search, pinned apps, recent apps, all apps, and the
//! account with the power buttons. Painting and pointer logic only.

use egui::{Align2, Color32, Painter, Pos2, Rect, Shape, Stroke, TextureId, Vec2, pos2, vec2};

use super::anim::{Spring, lerp, smoothstep};
use super::glyphs::{self, G};
use super::icons;
use super::island::PowerAction;
use super::look::*;
use super::shapes::{self, Fill};

pub const W: f32 = 600.0;
pub const H: f32 = 640.0;
const PAD: f32 = 22.0;
const COLS: usize = 6;
const CELL_H: f32 = 88.0;
const RECENT_H: f32 = 52.0;
const ROW_H: f32 = 44.0;
const HEAD_H: f32 = 34.0;
const FOOT_H: f32 = 62.0;
const BAR_H: f32 = 42.0;

#[derive(Clone, Debug, PartialEq)]
pub struct Tile {
    pub id: u64,
    pub title: String,
    pub sub: String,
    pub tex: Option<TextureId>,
}

pub struct View<'a> {
    pub pins: &'a [Tile],
    pub recent: &'a [Tile],
    /// Every app, or the ones that match the search, best first.
    pub all: &'a [Tile],
    pub query: &'a str,
    pub typing: bool,
    pub selected: usize,
    pub user: &'a str,
    pub picture: Option<TextureId>,
    pub loading: bool,
    pub blurred: bool,
    pub shown: bool,
    pub max_h: f32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Hit {
    App(u64),
    Box,
    All,
    Settings,
    Account,
    /// Show the power buttons.
    Power,
    Do(PowerAction),
}

pub struct Out {
    pub panel: Rect,
    pub radius: f32,
    pub opacity: f32,
    pub click: Option<Hit>,
    /// What is under the pointer (for the right-click menu).
    pub hover: Option<Hit>,
    /// Apps on screen that have no icon yet.
    pub wanted: Vec<u64>,
    pub animating: bool,
    pub hidden: bool,
    pub wake: Option<f64>,
}

#[derive(Default)]
pub struct StartUi {
    here: Spring,
    scroll: Spring,
    /// "All apps" instead of pinned and recent.
    pub all: bool,
    page: Spring,
    power: bool,
    power_a: Spring,
    armed: Option<(PowerAction, f64)>,
    /// How much each power button asks "Sure?".
    asks: [Spring; 4],
    press: Option<Hit>,
    last_selected: usize,
    last_query: usize,
    last: Option<f64>,
    was_moving: bool,
}

impl StartUi {
    pub fn wheel(&mut self, points: f32) {
        self.scroll.target -= points;
    }
}

struct Cx<'a> {
    p: Painter,
    ppp: f32,
    pointer: Option<Pos2>,
    held: bool,
    hover: &'a mut Option<Hit>,
    clip: Rect,
}

impl Cx<'_> {
    fn over(&mut self, h: Hit, r: Rect) -> bool {
        let on = self.pointer.is_some_and(|q| r.contains(q) && self.clip.contains(q));
        if on {
            *self.hover = Some(h);
        }
        on
    }
    fn fill(&self, r: Rect, radius: f32, c: Color32) {
        shapes::squircle_fill(&self.p, r, radius * round_k().min(1.15), Fill::Color(c));
    }
    fn icon(&self, c: Pos2, s: f32, tex: Option<TextureId>) {
        match tex {
            Some(t) => {
                let f = |v: f32| (v * self.ppp).round() / self.ppp;
                let r = Rect::from_min_size(pos2(f(c.x - s / 2.0), f(c.y - s / 2.0)), Vec2::splat(s));
                self.p.image(t, r, Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)), Color32::WHITE);
            }
            None => {
                self.fill(Rect::from_center_size(c, Vec2::splat(s)), s * 0.27, ink(0.10));
                icons::app(&self.p, c, s * 0.45, faint());
            }
        }
    }
}

fn readable_accent() -> Color32 {
    let (a, f) = (accent(), fg());
    let lum = |c: Color32| (c.r() as f32 * 0.3 + c.g() as f32 * 0.59 + c.b() as f32 * 0.11) / 255.0;
    let gap = (lum(a) - lum(f)).abs();
    a.lerp_to_gamma(f, ((gap - 0.35) / gap.max(0.01)).clamp(0.0, 1.0))
}

fn head(cx: &Cx, x: f32, y: f32, t: &str) {
    let g = line(&cx.p, t, semibold(14.0), fg());
    cx.p.galley(pos2(x, y + (HEAD_H - g.size().y) / 2.0), g, fg());
}

pub fn ui(ui: &mut egui::Ui, st: &mut StartUi, v: &View) -> Out {
    let base = ui.painter().clone();
    let full = ui.max_rect();
    let ppp = base.pixels_per_point();
    let (now, pointer, pressed, released, held) = ui.input(|i| {
        (i.time, i.pointer.hover_pos(), i.pointer.primary_pressed(), i.pointer.primary_released(), i.pointer.primary_down())
    });
    let dt = st.last.map_or(1.0 / 60.0, |l| (now - l) as f32);
    let dt = if st.was_moving { dt.clamp(0.0, 0.1) } else { dt.clamp(0.0, 1.0 / 60.0) };
    st.last = Some(now);
    let mut moving = begin_frame();
    st.here.target = f32::from(u8::from(v.shown));
    moving |= st.here.update(dt, if v.shown { 0.36 } else { 0.22 }, if v.shown { 0.86 } else { 1.0 }, 0.004);
    let here = st.here.value;
    let opacity = here.clamp(0.0, 1.0);

    let height = H.min(v.max_h).min(full.height()) - 4.0;
    let slide = (1.0 - here) * 22.0;
    let panel = Rect::from_min_max(pos2(full.min.x + 2.0, full.max.y - 2.0 - height + slide), pos2(full.max.x - 2.0, full.max.y - 2.0 + slide));
    let radius = 24.0 * round_k();
    let mut p = base.clone();
    p.set_opacity(opacity);
    let pts = shapes::squircle(panel, radius, ppp);
    let mut bg = shapes::fill_convex(&pts, Fill::Color(island_bg()), ppp);
    for x in &mut bg.vertices {
        if x.color.a() > 0 {
            let t = (x.pos - panel.min) / panel.size().max(vec2(1.0, 1.0));
            x.color = island_bg_at(t.x, t.y, 0.0).to_opaque().gamma_multiply(if v.blurred { 0.76 } else { 0.97 });
        }
    }
    p.add(Shape::mesh(bg));
    p.add(Shape::mesh(shapes::inner_ring(&pts, 1.0 / ppp, ink(0.18), ppp)));

    let ready = v.shown && here > 0.6;
    let mut hover = None;
    let mut wanted = Vec::new();
    let mut wake: Option<f64> = None;
    let mut wait = |s: f64| wake = Some(wake.map_or(s, |w: f64| w.min(s)));
    let mut cx = Cx {
        p: p.with_clip_rect(panel.shrink(1.0)),
        ppp,
        pointer: pointer.filter(|q| ready && panel.contains(*q)),
        held,
        hover: &mut hover,
        clip: panel,
    };
    let (l, r) = (panel.min.x + PAD, panel.max.x - PAD);

    // ---- search ----
    let bar = Rect::from_min_max(pos2(l, panel.min.y + 20.0), pos2(r, panel.min.y + 20.0 + BAR_H));
    cx.over(Hit::Box, bar);
    cx.fill(bar, 14.0, ink(0.10));
    if v.typing {
        let pts = shapes::squircle(bar, 14.0 * round_k().min(1.15), ppp);
        cx.p.add(Shape::mesh(shapes::inner_ring(&pts, 1.5, readable_accent().gamma_multiply(0.75), ppp)));
    }
    let cy = bar.center().y;
    glyphs::draw(&cx.p, pos2(bar.min.x + 21.0, cy), 18.0, if v.typing { readable_accent() } else { dim() }, G::Search);
    let x = bar.min.x + 40.0;
    let max_w = bar.max.x - x - 14.0;
    let mut caret = x;
    if v.query.is_empty() {
        let g = line_max(&cx.p, "Search for apps", regular(14.5), faint(), max_w);
        cx.p.galley(pos2(x + 2.0, cy - g.size().y / 2.0), g, fg());
    } else {
        let g = line(&cx.p, v.query, regular(15.5), fg());
        let w = g.size().x;
        let cp = cx.p.with_clip_rect(Rect::from_min_max(pos2(x, bar.min.y), pos2(x + max_w, bar.max.y)).intersect(cx.p.clip_rect()));
        let y = cy - g.size().y / 2.0;
        cp.galley(pos2(x + (max_w - 4.0 - w).min(0.0), y), g, fg());
        caret = x + w.min(max_w - 4.0) + 1.5;
    }
    if v.typing {
        let ph = now.rem_euclid(1.06);
        if ph < 0.53 {
            cx.p.line_segment([pos2(caret, cy - 9.0), pos2(caret, cy + 9.0)], Stroke::new(1.5, readable_accent()));
        }
        wait(if ph < 0.53 { 0.53 - ph } else { 1.06 - ph } + 0.005);
    }

    // ---- content ----
    let searching = !v.query.trim().is_empty();
    let listing = searching || st.all;
    if st.last_query != v.query.len() {
        st.last_query = v.query.len();
        st.scroll.snap(0.0);
    }
    st.page.target = f32::from(u8::from(listing));
    moving |= st.page.update(dt, 0.28, 1.0, 0.01);
    let top = bar.max.y + 10.0;
    // The heading stays; what is below it scrolls.
    let title = if searching { "Best matches" } else if st.all { "All apps" } else { "Pinned" };
    head(&cx, l + 4.0, top, title);
    if !searching {
        let t = if st.all { "Back" } else { "All apps" };
        let g = line(&cx.p, t, semibold(12.5), fg());
        let b = Rect::from_min_max(pos2(r - g.size().x - 24.0, top + 4.0), pos2(r, top + HEAD_H - 4.0));
        let on = cx.over(Hit::All, b);
        cx.fill(b, 9.0, ink(if on { if cx.held { 0.22 } else { 0.17 } } else { 0.10 }));
        cx.p.galley(b.center() - g.size() / 2.0, g, fg());
    }
    let area = Rect::from_min_max(pos2(l - 8.0, top + HEAD_H + 2.0), pos2(r + 8.0, panel.max.y - FOOT_H - 4.0));
    let old = cx.p.clone();
    cx.p = cx.p.with_clip_rect(area.intersect(cx.p.clip_rect()));
    // Switching between the two pages: a quick fade.
    cx.p.set_opacity(opacity * (0.35 + 0.65 * (1.0 - (st.page.target - st.page.value).abs())).clamp(0.0, 1.0));
    cx.clip = area;
    let rows = v.pins.len().div_ceil(COLS).max(1);
    let rec = v.recent.len().div_ceil(2);
    let content = if listing {
        v.all.len() as f32 * ROW_H
    } else {
        rows as f32 * CELL_H + if rec > 0 { 12.0 + HEAD_H + rec as f32 * RECENT_H } else { 0.0 }
    };
    let over = (content - area.height()).max(0.0);
    if listing && st.last_selected != v.selected {
        st.last_selected = v.selected;
        let y = v.selected as f32 * ROW_H;
        if y < st.scroll.target {
            st.scroll.target = y;
        } else if y + ROW_H > st.scroll.target + area.height() {
            st.scroll.target = y + ROW_H - area.height();
        }
    }
    st.scroll.target = st.scroll.target.clamp(0.0, over);
    moving |= st.scroll.update(dt, 0.26, 1.0, 0.2);
    let y0 = area.min.y - st.scroll.value;
    if listing {
        let first = (st.scroll.value / ROW_H).floor().max(0.0) as usize;
        for (i, a) in v.all.iter().enumerate().skip(first).take((area.height() / ROW_H) as usize + 2) {
            let rr = Rect::from_min_size(pos2(area.min.x, y0 + i as f32 * ROW_H), vec2(area.width(), ROW_H));
            let on = cx.over(Hit::App(a.id), rr);
            let sel = searching && i == v.selected;
            if on || sel {
                cx.fill(rr.shrink2(vec2(2.0, 1.5)), 12.0, ink(if sel { 0.14 } else { 0.08 }));
            }
            cx.icon(pos2(rr.min.x + 28.0, rr.center().y), 28.0, a.tex);
            if a.tex.is_none() {
                wanted.push(a.id);
            }
            let g = line_max(&cx.p, &a.title, regular(14.0), fg(), rr.width() - 70.0);
            cx.p.galley(pos2(rr.min.x + 54.0, rr.center().y - g.size().y / 2.0), g, fg());
        }
        if v.all.is_empty() {
            let t = if v.loading { "Reading the list of apps…" } else { "No app by that name. Enter searches files and settings." };
            cx.p.text(area.center(), Align2::CENTER_CENTER, t, regular(13.5), faint());
        }
    } else {
        let cw = area.width() / COLS as f32;
        for (i, a) in v.pins.iter().enumerate() {
            let c = Rect::from_min_size(pos2(area.min.x + (i % COLS) as f32 * cw, y0 + (i / COLS) as f32 * CELL_H), vec2(cw, CELL_H));
            if !c.intersects(area) {
                continue;
            }
            let on = cx.over(Hit::App(a.id), c.shrink(2.0));
            let down = on && cx.held;
            if on {
                cx.fill(c.shrink(if down { 4.0 } else { 3.0 }), 14.0, ink(if down { 0.14 } else { 0.09 }));
            }
            cx.icon(pos2(c.center().x, c.min.y + 33.0), 36.0, a.tex);
            if a.tex.is_none() {
                wanted.push(a.id);
            }
            let g = line_max(&cx.p, &a.title, regular(12.0), fg(), cw - 12.0);
            cx.p.galley(pos2((c.center().x - g.size().x / 2.0).round(), c.min.y + 59.0), g, fg());
        }
        if v.pins.is_empty() {
            let c = pos2(area.center().x, y0 + CELL_H / 2.0);
            cx.p.text(c, Align2::CENTER_CENTER, "Right-click an app under All apps to pin it here", regular(13.0), faint());
        }
        if rec > 0 {
            let y = y0 + rows as f32 * CELL_H + 12.0;
            head(&cx, l + 4.0, y, "Recent");
            let w = area.width() / 2.0;
            for (i, a) in v.recent.iter().enumerate() {
                let c = Rect::from_min_size(pos2(area.min.x + (i % 2) as f32 * w, y + HEAD_H + (i / 2) as f32 * RECENT_H), vec2(w, RECENT_H));
                if !c.intersects(area) {
                    continue;
                }
                if cx.over(Hit::App(a.id), c.shrink(2.0)) {
                    cx.fill(c.shrink(3.0), 13.0, ink(if cx.held { 0.14 } else { 0.09 }));
                }
                cx.icon(pos2(c.min.x + 30.0, c.center().y), 30.0, a.tex);
                if a.tex.is_none() {
                    wanted.push(a.id);
                }
                let t = line_max(&cx.p, &a.title, regular(13.5), fg(), w - 70.0);
                let s = line_max(&cx.p, &a.sub, regular(11.5), faint(), w - 70.0);
                let y = c.center().y - (t.size().y + s.size().y) / 2.0;
                let th = t.size().y;
                cx.p.galley(pos2(c.min.x + 56.0, y), t, fg());
                cx.p.galley(pos2(c.min.x + 56.0, y + th), s, fg());
            }
        } else if v.loading {
            wait(0.5);
        }
    }
    cx.p = old;
    cx.clip = panel;
    if over > 1.0 {
        let k = area.height() / (area.height() + over);
        let y = area.min.y + (area.height() * (1.0 - k)) * (st.scroll.value / over).clamp(0.0, 1.0);
        shapes::capsule(&cx.p, Rect::from_min_size(pos2(panel.max.x - 9.0, y), vec2(3.0, area.height() * k)), ink(0.25));
    }

    // ---- account and power ----
    let fy = panel.max.y - FOOT_H;
    cx.p.hline(l..=r, fy, Stroke::new(1.0, hairline()));
    let my = fy + FOOT_H / 2.0;
    if st.armed.is_some_and(|a| now - a.1 > 3.0) {
        st.armed = None;
    }
    if let Some((_, at)) = st.armed {
        wait(at + 3.01 - now);
    }
    st.power_a.target = f32::from(u8::from(st.power));
    moving |= st.power_a.update(dt, 0.30, 0.9, 0.004);
    let pa = st.power_a.value;
    // The power buttons open to the left of their button.
    let list = [(PowerAction::Lock, "Lock"), (PowerAction::Sleep, "Sleep"), (PowerAction::Restart, "Restart"), (PowerAction::ShutDown, "Shut down")];
    let mut px = r - 44.0;
    if pa > 0.01 {
        let old = cx.p.clone();
        cx.p.set_opacity(opacity * pa.clamp(0.0, 1.0));
        for (i, (a, name)) in list.iter().enumerate().rev() {
            let ask = &mut st.asks[i];
            ask.target = f32::from(u8::from(st.armed.is_some_and(|x| x.0 == *a)));
            moving |= ask.update(dt, 0.32, 0.90, 0.004);
            let ask = ask.value;
            let g = line(&cx.p, name, semibold(12.5), fg());
            let sure = line(&cx.p, "Sure?", semibold(12.5), Color32::WHITE);
            let w = lerp(g.size().x, sure.size().x, ask) + 24.0;
            let b = Rect::from_min_size(pos2(px - w + (1.0 - pa) * 16.0, my - 16.0), vec2(w, 32.0));
            let on = st.power && cx.over(Hit::Do(*a), b);
            cx.fill(b, 11.0, ink(if on { 0.18 } else { 0.10 }));
            if ask > 0.0 {
                cx.fill(b, 11.0, RED.gamma_multiply(ask.min(1.0)));
            }
            for (g, a) in [(g, 1.0 - smoothstep(0.0, 0.55, ask)), (sure, smoothstep(0.4, 1.0, ask))] {
                let mut p = cx.p.with_clip_rect(b.intersect(cx.p.clip_rect()));
                p.multiply_opacity(a);
                p.galley(b.center() - g.size() / 2.0, g, fg());
            }
            px -= w + 6.0;
        }
        cx.p = old;
    }
    let b = Rect::from_center_size(pos2(r - 18.0, my), Vec2::splat(36.0));
    let on = cx.over(Hit::Power, b);
    if on || st.power {
        cx.fill(b, 12.0, ink(if on { 0.15 } else { 0.10 }));
    }
    icons::power(&cx.p, b.center(), 17.0, fg());
    if pa < 0.6 {
        let b = Rect::from_center_size(pos2(r - 60.0, my), Vec2::splat(36.0));
        if cx.over(Hit::Settings, b) {
            cx.fill(b, 12.0, ink(0.15));
        }
        let mut gp = cx.p.clone();
        gp.set_opacity(opacity * (1.0 - pa * 1.6).clamp(0.0, 1.0));
        glyphs::draw(&gp, b.center(), 18.0, fg(), G::Gear);
    }
    let left = if st.power { px } else { r - 90.0 };
    let name = line_max(&cx.p, v.user, semibold(14.0), fg(), (left - l - 60.0).max(20.0));
    let a = Rect::from_min_max(pos2(l - 6.0, my - 23.0), pos2((l + 56.0 + name.size().x + 8.0).min(left), my + 23.0));
    if cx.over(Hit::Account, a) {
        cx.fill(a, 14.0, ink(0.09));
    }
    let c = pos2(l + 19.0, my);
    match v.picture {
        Some(t) => shapes::circle_image(&cx.p, c, 18.0, t),
        None => {
            shapes::circle(&cx.p, c, 18.0, ink(0.16));
            let i: String = v.user.chars().next().map(|c| c.to_uppercase().collect()).unwrap_or_default();
            cx.p.text(c, Align2::CENTER_CENTER, i, semibold(15.0), fg());
        }
    }
    cx.p.galley(pos2(l + 48.0, my - name.size().y / 2.0), name, fg());

    // ---- clicks ----
    let mut click = None;
    if pressed {
        st.press = hover;
    }
    if released {
        let was = st.press.take();
        click = hover.filter(|h| was == Some(*h));
        match click {
            Some(Hit::All) => {
                st.all = !st.all;
                st.scroll.snap(0.0);
                click = None;
            }
            Some(Hit::Power) => {
                st.power = !st.power;
                st.armed = None;
                click = None;
            }
            // These close everything that is open: ask once more.
            Some(Hit::Do(a)) if matches!(a, PowerAction::Restart | PowerAction::ShutDown) && st.armed.is_none_or(|x| x.0 != a) => {
                st.armed = Some((a, now));
                click = None;
            }
            _ => {}
        }
        moving = true;
    }
    let hidden = !v.shown && here < 0.01;
    st.was_moving = moving;
    Out { panel, radius, opacity, click, hover, wanted, animating: moving && !hidden, hidden, wake }
}
