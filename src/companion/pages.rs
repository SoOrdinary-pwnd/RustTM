//! The open island's tab bar and its pages: search, tasks, clipboard, tools and controls.
//! Painting only (the host fills in [`HubView`] and carries out the [`HubAction`]s).

use std::collections::HashMap;

use egui::{Color32, Painter, Pos2, Rect, Shape, Stroke, pos2, vec2};

use super::anim::{Leaving, Spring, lerp, smoothstep};
use super::glyphs::{self, G};
use super::hub::*;
use super::island::{Btn, Cx, Wake, snap};
use super::look::*;
use super::reminders::{self, Calendar, Date, Draft, Field, TextBox};
use super::shapes::{self, Fill};
use super::state::{Stats, fmt_gb};

#[path = "wifi_ui.rs"]
mod wifi_ui;
#[path = "mixer_ui.rs"]
mod mixer_ui;

/// Tab bar height, and the space between it and the page.
pub const TABS_H: f32 = 44.0;
pub const TABS_GAP: f32 = 10.0;
/// Height of every page except Home (points).
const PAGE_H: f32 = 352.0;
const PAGE_H_NARROW: f32 = 420.0;
const FOOT_H: f32 = 28.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum SliderId {
    Volume,
    Brightness,
    App(u64),
}

/// Motion of one button, each 0..1.
#[derive(Default)]
struct Feel {
    hover: Spring,
    /// Springs back past 0 after a press, which gives the button its little bounce.
    down: Spring,
    on: Spring,
    /// On / off as last shown.
    shown: bool,
}

/// A button's motion this frame.
#[derive(Clone, Copy)]
struct Touch {
    hover: f32,
    down: f32,
    on: f32,
}

impl Touch {
    /// `r` pushed in by up to `depth` (a fraction of its size).
    fn rect(self, r: Rect, depth: f32) -> Rect {
        Rect::from_center_size(r.center(), r.size() * (1.0 - depth * self.down))
    }

    /// Icon size: smaller while pressed. (Not larger under the pointer: at its own size an icon
    /// sits on whole pixels and is sharpest.)
    fn icon(self, size: f32) -> f32 {
        size * (1.0 - 0.14 * self.down)
    }
}

#[derive(Default)]
pub struct PagesUi {
    pub page: Page,
    /// When the page last changed (fades in).
    pub page_at: f64,
    /// Scroll offset of the page's list (points).
    pub scroll: Spring,
    /// Destructive button clicked once, and when.
    pub armed: Option<(HubAction, f64)>,
    pub slider: Option<SliderId>,
    /// Slider value shown until the PC reports it back: (which, value, when).
    pub held: Option<(SliderId, f32, f64)>,
    slider_tracks: Vec<(SliderId, Rect)>,
    /// Rows stay in this order while the pointer is on the list, so nothing moves under it.
    order: Vec<u64>,
    sorted_by: Option<bool>,
    last_selected: usize,
    feel: HashMap<Btn, Feel>,
    /// Labels of buttons that ask first: as usual, and when asking.
    words: HashMap<HubAction, [String; 2]>,
    /// The End button of each row comes and goes.
    ends: HashMap<u64, Spring>,
    pub leaving: Leaving,
    /// Last button clicked, and when: even the quickest click shows a full press.
    tap: Option<(Btn, f64)>,
    /// Switches flip at once; the PC's answer comes a moment later (new state, when).
    flips: HashMap<HubAction, (bool, f64)>,
    glide: HashMap<SliderId, Spring>,
    /// Highlight behind the open tab.
    tab: Option<Spring>,
    /// Part of the Wi-Fi panel last shown.
    wifi: WifiView,
    mixer: bool,
    now: f64,
    dt: f32,
    busy: bool,
}

impl PagesUi {
    pub fn go(&mut self, page: Page, now: f64) {
        if self.page != page {
            self.page = page;
            self.page_at = now;
            self.scroll.snap(0.0);
            self.armed = None;
            self.slider = None;
            self.order.clear();
            self.last_selected = 0;
            self.feel.retain(|b, _| matches!(b, Btn::Hub(HubAction::Page(_))));
            self.glide.clear();
            self.words.clear();
            self.ends.clear();
            self.leaving = Leaving::default();
        }
    }

    /// A button was clicked.
    pub fn tapped(&mut self, b: Btn, now: f64) {
        self.tap = Some((b, now));
        if let Btn::Hub(a) = b
            && matches!(a, HubAction::Wifi | HubAction::WifiAuto(_) | HubAction::Bluetooth | HubAction::MicMute | HubAction::DarkMode | HubAction::KeepAwake)
            && let Some(f) = self.feel.get(&b)
        {
            self.flips.insert(a, (!f.shown, now));
        }
    }

    /// State to show for a switch: what was just clicked, until the PC agrees (or doesn't).
    fn switch(&mut self, a: HubAction, real: bool) -> bool {
        match self.flips.get(&a) {
            Some((v, at)) if *v != real && self.now - at < 3.0 => *v,
            Some(_) => {
                self.flips.remove(&a);
                real
            }
            None => real,
        }
    }

    /// Advance a button's motion.
    fn touch(&mut self, b: Btn, (hov, down): (bool, bool), on: bool) -> Touch {
        let tapped = self.tap.is_some_and(|(t, at)| t == b && self.now - at < 0.09);
        let dt = self.dt;
        let f = self.feel.entry(b).or_insert_with(|| Feel { on: Spring::new(f32::from(u8::from(on))), ..Default::default() });
        f.shown = on;
        f.hover.target = f32::from(u8::from(hov));
        f.on.target = f32::from(u8::from(on));
        let press = down || tapped;
        f.down.target = f32::from(u8::from(press));
        let mut m = f.hover.update(dt, 0.24, 1.0, 0.004);
        // Quick going in, a soft bounce coming back.
        m |= if press { f.down.update(dt, 0.16, 1.0, 0.004) } else { f.down.update(dt, 0.42, 0.58, 0.004) };
        m |= f.on.update(dt, 0.36, 1.0, 0.004);
        self.busy |= m || tapped;
        Touch { hover: f.hover.value, down: f.down.value, on: f.on.value }
    }

    pub fn wheel(&mut self, points: f32) {
        self.scroll.target -= points;
    }

    /// Value of the pressed slider for pointer position `q`.
    pub fn slider_value(&self, id: SliderId, q: Pos2) -> Option<f32> {
        let (_, r) = self.slider_tracks.iter().find(|(i, _)| *i == id)?;
        Some(((q.x - r.min.x) / r.width().max(1.0)).clamp(0.0, 1.0))
    }
}

pub fn page_height(narrow: bool, screen_h: f32, chrome: f32) -> f32 {
    (if narrow { PAGE_H_NARROW } else { PAGE_H }).min(screen_h - chrome - 2.0).max(200.0)
}

fn mid(p: &Painter, x: f32, cy: f32, g: std::sync::Arc<egui::Galley>) {
    let y = cy - g.size().y / 2.0;
    p.galley(pos2(x, y), g, fg());
}

fn centred(p: &Painter, c: Pos2, g: std::sync::Arc<egui::Galley>) {
    mid(p, c.x - g.size().x / 2.0, c.y, g);
}

fn fill(p: &Painter, r: Rect, radius: f32, c: Color32) {
    shapes::squircle_fill(p, r, radius * round_k().min(1.15), Fill::Color(c));
}

/// A button's face: glass that lights up under the pointer, sinks when pressed and fills when
/// it is on, with a fine edge.
fn face(cx: &Cx, r: Rect, radius: f32, t: Touch) {
    let radius = radius * round_k().min(1.15);
    let a = 0.06 + 0.05 * t.hover + 0.07 * t.down.max(0.0) + 0.19 * t.on;
    let pts = shapes::squircle(r, radius, cx.ppp);
    cx.p.add(Shape::mesh(shapes::fill_convex(&pts, Fill::Color(ink(a)), cx.ppp)));
    let edge = 0.05 + 0.07 * t.hover + 0.08 * t.on;
    cx.p.add(Shape::mesh(shapes::inner_ring(&pts, 1.0 / cx.ppp, ink(edge), cx.ppp)));
}

/// The theme's accent, lightened when it would be hard to see on the dark glass (or darkened
/// on a light island).
fn accent() -> Color32 {
    let c = super::look::accent();
    let lum = |c: Color32| (c.r() as f32 * 0.3 + c.g() as f32 * 0.59 + c.b() as f32 * 0.11) / 255.0;
    let gap = (lum(c) - lum(fg())).abs();
    // The text colour is always readable: move towards it until the accent is, too.
    let need = ((gap - 0.4) / gap.max(0.01)).clamp(0.0, 1.0);
    mix(c, fg(), need)
}

fn mix(a: Color32, b: Color32, t: f32) -> Color32 {
    a.lerp_to_gamma(b, t.clamp(0.0, 1.0))
}

/// Returns whether something is still moving.
pub fn draw_tabs(cx: &mut Cx, r: Rect, st: &mut PagesUi, now: f64, dt: f32) -> bool {
    (st.now, st.dt) = (now, dt);
    let w = r.width() / Page::ALL.len() as f32;
    // The highlight glides to the open tab.
    let at = Page::ALL.iter().position(|p| *p == st.page).unwrap_or(0) as f32;
    let tab = st.tab.get_or_insert_with(|| Spring::new(at));
    tab.target = at;
    st.busy |= tab.update(dt, 0.34, 0.86, 0.002);
    let hl = Rect::from_min_size(pos2(r.min.x + tab.value * w, r.min.y), vec2(w, r.height())).shrink2(vec2(2.0, 0.0));
    fill(cx.p, hl, 13.0, ink(0.12));
    for (i, pg) in Page::ALL.into_iter().enumerate() {
        let cell = Rect::from_min_size(pos2(r.min.x + i as f32 * w, r.min.y), vec2(w, r.height()));
        let b = Btn::Hub(HubAction::Page(pg));
        let hit = cx.button(b, cell.shrink2(vec2(0.5, 0.0)));
        let t = st.touch(b, hit, pg == st.page);
        let glow = 0.06 * t.hover * (1.0 - t.on);
        if glow > 0.002 {
            fill(cx.p, t.rect(cell.shrink2(vec2(2.0, 0.0)), 0.06), 13.0, ink(glow));
        }
        let g = match pg {
            Page::Home => G::Home,
            Page::Search => G::Search,
            Page::Tasks => G::Tasks,
            Page::Clipboard => G::Clipboard,
            Page::Calendar => G::Calendar,
            Page::Tools => G::Tools,
            Page::Controls => G::Sliders,
        };
        let lit = t.on.max(t.hover);
        // Only Home has its name below it.
        let named = pg == Page::Home && w >= 44.0;
        let (y, size) = if named { (cell.min.y + 16.0, 17.0) } else { (cell.center().y, 20.0) };
        let c = pos2(snap(cell.center().x, cx.ppp), snap(y, cx.ppp));
        glyphs::draw(cx.p, c, t.icon(size), mix(dim(), fg(), lit), g);
        if !named {
            continue;
        }
        centred(cx.p, pos2(c.x, cell.max.y - 11.0), line(cx.p, pg.label(), semibold(11.0), if t.on > 0.5 { fg() } else { dim() }));
    }
    std::mem::take(&mut st.busy)
}

pub struct Frame<'a> {
    pub hub: &'a HubView<'a>,
    pub stats: &'a Stats,
    pub narrow: bool,
    pub now: f64,
    pub dt: f32,
    pub h24: bool,
    pub month_first: bool,
}

pub fn draw_page(cx: &mut Cx, r: Rect, f: &Frame, st: &mut PagesUi, wake: &mut Wake, moving: &mut bool) {
    st.slider_tracks.clear();
    (st.now, st.dt) = (f.now, f.dt);
    if let Some((_, at)) = st.armed {
        if f.now - at > 3.0 {
            st.armed = None;
        } else {
            wake.at(3.05 - (f.now - at));
        }
    }
    *moving |= st.scroll.update(f.dt, 0.22, 1.0, 0.2);
    let k = smoothstep(0.0, 0.16, (f.now - st.page_at) as f32);
    if k < 1.0 {
        *moving = true;
    }
    let mut p = cx.p.clone();
    p.set_opacity(cx.p.opacity() * k);
    let mut c = Cx { p: &p, ppp: cx.ppp, pointer: cx.pointer, press: cx.press, hits: &mut *cx.hits };
    match st.page {
        Page::Home => {}
        Page::Search => search(&mut c, r, f, st, wake),
        Page::Tasks => tasks(&mut c, r, f, st, wake),
        Page::Clipboard => clipboard(&mut c, r, f, st),
        Page::Calendar => calendar(&mut c, r, f, st, wake),
        Page::Tools => tools(&mut c, r, f, st, wake),
        Page::Controls => controls(&mut c, r, f, st, wake),
    }
    *moving |= std::mem::take(&mut st.busy);
}

/// Visible rows of a scrolling list; clamps the scroll offset to the content.
fn rows(area: Rect, n: usize, h: f32, st: &mut PagesUi, ppp: f32) -> Vec<(usize, Rect)> {
    let max = (n as f32 * h - area.height()).max(0.0);
    st.scroll.target = st.scroll.target.clamp(0.0, max);
    if st.scroll.value > max {
        st.scroll.snap(max);
    }
    let off = snap(st.scroll.value.max(0.0), ppp);
    let first = (off / h).floor() as usize;
    (first..n)
        .map(|i| (i, Rect::from_min_size(pos2(area.min.x, area.min.y + i as f32 * h - off), vec2(area.width(), h))))
        .take_while(|(_, r)| r.min.y < area.max.y)
        .collect()
}

fn scrollbar(p: &Painter, area: Rect, n: usize, h: f32, st: &PagesUi) {
    let total = n as f32 * h;
    if total > area.height() + 1.0 {
        let len = (area.height() * area.height() / total).max(24.0);
        let y = area.min.y + (area.height() - len) * (st.scroll.value / (total - area.height())).clamp(0.0, 1.0);
        shapes::capsule(p, Rect::from_min_size(pos2(area.max.x + 4.0, y), vec2(3.0, len)), ink(0.22));
    }
}

/// Painter and context limited to `area` (list rows cut off at the edges can't be clicked
/// outside it).
fn clipped(cx: &mut Cx, area: Rect, draw: impl FnOnce(&mut Cx)) {
    let p = cx.p.with_clip_rect(area.intersect(cx.p.clip_rect()));
    let from = cx.hits.len();
    let pointer = cx.pointer.filter(|q| area.contains(*q));
    draw(&mut Cx { p: &p, ppp: cx.ppp, pointer, press: cx.press, hits: &mut *cx.hits });
    for (_, r) in &mut cx.hits[from..] {
        *r = r.intersect(area);
    }
}

fn empty(p: &Painter, area: Rect, title: &str, sub: &str) {
    let c = area.center();
    centred(p, pos2(c.x, c.y - 9.0), line(p, title, semibold(14.5), dim()));
    centred(p, pos2(c.x, c.y + 11.0), line_max(p, sub, regular(13.0), faint(), area.width()));
}

fn text_button(cx: &mut Cx, st: &mut PagesUi, a: HubAction, right: f32, cy: f32, label: &str, danger: bool) -> f32 {
    let words = st.words.entry(a).or_insert_with(|| [label.to_string(), label.to_string()]);
    let word = &mut words[usize::from(danger)];
    if word != label {
        *word = label.to_string();
    }
    let g = line(cx.p, &words[0], semibold(12.5), fg());
    let ask = line(cx.p, &words[1], semibold(12.5), Color32::WHITE);
    let b = Btn::Hub(a);
    let w = if danger { ask.size().x } else { g.size().x } + 20.0;
    let hit = cx.button(b, Rect::from_min_max(pos2(right - w, cy - 12.0), pos2(right, cy + 12.0)));
    let t = st.touch(b, hit, danger);
    // Grows and turns red when it asks, and back.
    let on = t.on;
    let r = Rect::from_min_max(pos2(right - lerp(g.size().x, ask.size().x, on) - 20.0, cy - 12.0), pos2(right, cy + 12.0));
    let body = t.rect(r, 0.09);
    if on < 1.0 {
        face(cx, body, 12.0, Touch { on: 0.0, ..t });
    }
    if on > 0.0 {
        fill(cx.p, body, 12.0, RED.gamma_multiply((0.9 + 0.1 * t.hover) * on));
    }
    for (g, a, dy) in [(g, 1.0 - smoothstep(0.0, 0.55, on), -5.0 * on), (ask, smoothstep(0.4, 1.0, on), 5.0 * (1.0 - on))] {
        if a > 0.004 {
            let mut p = cx.p.with_clip_rect(body.intersect(cx.p.clip_rect()));
            p.multiply_opacity(a);
            centred(&p, r.center() + vec2(0.0, dy), g);
        }
    }
    r.min.x
}

fn footer(cx: &mut Cx, r: Rect, text: &str, f: &Frame, right: f32) {
    let (t, c) = match f.hub.note {
        Some(n) => (n, accent()),
        None => (text, faint()),
    };
    let w = (right - r.min.x - 10.0).max(20.0);
    mid(cx.p, r.min.x, r.max.y - 11.0, line_max(cx.p, t, regular(12.5), c, w));
}

fn image(p: &Painter, tex: egui::TextureId, r: Rect) {
    p.image(tex, r, Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)), Color32::WHITE);
}

fn icon_or(cx: &Cx, tex: Option<egui::TextureId>, c: Pos2, g: G) {
    let s = super::island::DOCK_ICON;
    match tex {
        Some(t) => {
            let m = pos2(snap(c.x - s / 2.0, cx.ppp), snap(c.y - s / 2.0, cx.ppp));
            image(cx.p, t, Rect::from_min_size(m, vec2(s, s)));
        }
        None => glyphs::draw(cx.p, c, 19.0, dim(), g),
    }
}

// ------------------------------------------------------------------------------------------
// tasks

fn gauge(p: &Painter, r: Rect, name: &str, value: String, pctv: f32, hist: &std::collections::VecDeque<f32>, col: Color32, ppp: f32) {
    fill(p, r, 12.0, ink(0.055));
    let n = hist.len();
    if n > 1 {
        let g = Rect::from_min_max(pos2(r.min.x + 10.0, r.min.y + 30.0), pos2(r.max.x - 10.0, r.max.y - 8.0));
        let len = super::state::HIST_LEN.max(2) as f32 - 1.0;
        let pts: Vec<Pos2> = hist
            .iter()
            .enumerate()
            .map(|(i, v)| pos2(g.max.x - (n - 1 - i) as f32 / len * g.width(), g.max.y - v.clamp(0.0, 100.0) / 100.0 * g.height()))
            .collect();
        p.add(Shape::line(pts, Stroke::new(1.5, col)));
    }
    let _ = (pctv, ppp);
    mid(p, r.min.x + 10.0, r.min.y + 16.0, line(p, name, semibold(12.0), faint()));
    let v = line_max(p, &value, semibold(14.5), fg(), r.width() - 52.0);
    mid(p, r.max.x - 10.0 - v.size().x, r.min.y + 16.0, v);
}

fn tasks(cx: &mut Cx, r: Rect, f: &Frame, st: &mut PagesUi, wake: &mut Wake) {
    let (p, s) = (cx.p, f.stats);
    let gw = (r.width() - 16.0) / 3.0;
    let gb = Rect::from_min_size(r.min, vec2(gw, 62.0));
    gauge(p, gb, "CPU", pct(s.cpu), s.cpu, &s.cpu_hist, cpu(), cx.ppp);
    let g = s.gpu.map(pct).unwrap_or_else(|| "–".into());
    gauge(p, gb.translate(vec2(gw + 8.0, 0.0)), "GPU", g, 0.0, &s.gpu_hist, gpu(), cx.ppp);
    let m = if f.narrow { pct(s.mem_pct) } else { format!("{}/{} GB", fmt_gb(s.mem_used), fmt_gb(s.mem_total)) };
    gauge(p, gb.translate(vec2(2.0 * gw + 16.0, 0.0)), "RAM", m, s.mem_pct, &s.mem_hist, ram(), cx.ppp);

    // ---- column heads (click to sort) ----
    let hy = r.min.y + 62.0 + 17.0;
    let (end_w, mem_w, cpu_w) = (60.0, 74.0, 54.0);
    let mem_r = r.max.x - end_w;
    let cpu_r = mem_r - mem_w;
    mid(p, r.min.x + 4.0, hy, line(p, "App", semibold(12.5), faint()));
    for (label, right, w, by_mem) in [("CPU", cpu_r, cpu_w, false), ("Memory", mem_r, mem_w, true)] {
        let on = f.hub.by_memory == by_mem;
        let hr = Rect::from_min_max(pos2(right - w, hy - 11.0), pos2(right, hy + 11.0));
        let (hov, _) = cx.button(Btn::Hub(HubAction::SortByMemory(by_mem)), hr);
        let g = line(p, &if on { format!("{label} ↓") } else { label.to_string() }, semibold(12.5), if on || hov { fg() } else { faint() });
        mid(p, right - g.size().x, hy, g);
    }

    // ---- rows ----
    const H: f32 = 34.0;
    let area = Rect::from_min_max(pos2(r.min.x, hy + 13.0), pos2(r.max.x, r.max.y - FOOT_H));
    let mut list: Vec<&TaskRow> = f.hub.tasks.iter().collect();
    if cx.pointer.is_some_and(|q| area.contains(q)) && !st.order.is_empty() && f.now - st.page_at > 1.5 && st.sorted_by == Some(f.hub.by_memory) {
        let pos: std::collections::HashMap<u64, usize> = st.order.iter().enumerate().map(|(i, k)| (*k, i)).collect();
        list.sort_by_key(|t| pos.get(&t.id).copied().unwrap_or(usize::MAX));
    } else {
        st.order = list.iter().map(|t| t.id).collect();
        st.sorted_by = Some(f.hub.by_memory);
    }
    if list.is_empty() {
        empty(p, area, "Reading processes…", "");
    }
    let vis = rows(area, list.len(), H, st, cx.ppp);
    let armed = st.armed.map(|a| a.0);
    let mut leaving = std::mem::take(&mut st.leaving);
    st.busy |= leaving.update(f.now, f.dt, list.iter().map(|t| (t.id, t.name.as_str())));
    if let Some(s) = leaving.wake(f.now) {
        wake.at(s);
    }
    st.ends.retain(|id, _| list.iter().any(|t| t.id == *id));
    let off = snap(st.scroll.value.max(0.0), cx.ppp);
    clipped(cx, area, |cx| {
        if let Some((k, name, left)) = leaving.ghost() {
            let mut p = cx.p.clone();
            p.multiply_opacity(0.45 * left);
            let cy = area.min.y + (k as f32 + 0.5 * left) * H - off;
            mid(&p, area.min.x + 34.0 + (1.0 - left) * 40.0, cy, line_max(&p, name, regular(14.0), fg(), 200.0));
        }
        let whole = cx.p;
        for (i, rr) in vis {
            let t = list[i];
            let rr = rr.translate(vec2(0.0, H * leaving.below(i)));
            let mut p = whole.clone();
            p.multiply_opacity(leaving.opacity(t.id));
            let p = &p;
            let cx = &mut Cx { p, ppp: cx.ppp, pointer: cx.pointer, press: cx.press, hits: &mut *cx.hits };
            let over = cx.pointer.is_some_and(|q| rr.contains(q));
            if over {
                fill(p, rr.shrink2(vec2(0.0, 1.0)), 9.0, ink(0.06));
            }
            let cy = rr.center().y;
            icon_or(cx, t.tex, pos2(rr.min.x + 16.0, cy), G::Window);
            let x = rr.min.x + 34.0;
            let name = if t.pids.len() > 1 { format!("{} ({})", t.name, t.pids.len()) } else { t.name.clone() };
            mid(p, x, cy, line_max(p, &name, regular(14.0), fg(), cpu_r - cpu_w - x));
            // Busy rows stand out.
            let heat = |v: f32| if v >= 0.5 { fg() } else { faint() };
            let c = line(p, &format!("{:.1}%", t.cpu), semibold(13.0), heat(t.cpu));
            mid(p, cpu_r - c.size().x, cy, c);
            let m = line(p, &fmt_mem(t.mem), semibold(13.0), heat(t.mem as f32 / 2e8));
            mid(p, mem_r - m.size().x, cy, m);
            let a = HubAction::EndTask(t.id);
            let live = t.can_end && (over || armed == Some(a)) && !leaving.ending(t.id);
            if !live && !st.ends.contains_key(&t.id) {
                continue;
            }
            let s = st.ends.entry(t.id).or_default();
            s.target = f32::from(u8::from(live));
            st.busy |= s.update(f.dt, 0.20, 1.0, 0.01);
            let here = s.value;
            if !live && here == 0.0 {
                st.ends.remove(&t.id);
                continue;
            }
            let mut q = p.clone();
            q.multiply_opacity(here.clamp(0.0, 1.0));
            let mut none = Vec::new();
            let mut c = Cx {
                p: &q,
                ppp: cx.ppp,
                pointer: cx.pointer.filter(|_| live),
                press: cx.press.filter(|_| live),
                hits: if live { &mut *cx.hits } else { &mut none },
            };
            text_button(&mut c, st, a, rr.max.x - 4.0 + 8.0 * (1.0 - here), cy, if armed == Some(a) { "Sure?" } else { "End" }, armed == Some(a));
        }
    });
    st.leaving = leaving;
    scrollbar(p, area, list.len(), H, st);
    let left = text_button(cx, st, HubAction::OpenRustTm, r.max.x, r.max.y - 11.0, "Open RustTM", false);
    footer(cx, r, &format!("{} apps and background processes", list.len()), f, left);
}

// ------------------------------------------------------------------------------------------
// clipboard

fn clipboard(cx: &mut Cx, r: Rect, f: &Frame, st: &mut PagesUi) {
    const H: f32 = 48.0;
    let area = Rect::from_min_max(r.min, pos2(r.max.x, r.max.y - FOOT_H));
    let clips = f.hub.clips;
    if !f.hub.clip_on {
        empty(cx.p, area, "Clipboard history is off", "Turn it on in RustTM's Settings");
        return;
    }
    if clips.is_empty() {
        empty(cx.p, area, "Nothing copied yet", "Text, links, pictures and files you copy show up here");
    }
    let vis = rows(area, clips.len(), H, st, cx.ppp);
    clipped(cx, area, |cx| {
        let p = cx.p;
        for (i, rr) in vis {
            let c = &clips[i];
            let body = rr.shrink2(vec2(0.0, 2.0));
            let (hov, down) = cx.button(Btn::Hub(HubAction::ClipCopy(c.id)), body);
            let over = hov || cx.pointer.is_some_and(|q| rr.contains(q));
            fill(p, body, 11.0, ink(if down { 0.13 } else if over { 0.09 } else { 0.045 }));
            let cy = rr.center().y;
            let box_ = Rect::from_center_size(pos2(rr.min.x + 24.0, cy), vec2(32.0, 32.0));
            let kind = match c.kind {
                ClipKind::Text => "Text",
                ClipKind::Link => "Link",
                ClipKind::Color(_) => "Colour",
                ClipKind::Image => "Picture",
                ClipKind::Files(1) => "File",
                ClipKind::Files(_) => "Files",
            };
            match (c.tex, c.kind) {
                (Some((t, _)), _) => {
                    let m = pos2(snap(box_.min.x, cx.ppp), snap(box_.min.y, cx.ppp));
                    image(p, t, Rect::from_min_size(m, box_.size()));
                }
                (None, ClipKind::Color([a, b, c])) => fill(p, box_.shrink(3.0), 8.0, Color32::from_rgb(a, b, c)),
                (None, k) => {
                    let g = match k {
                        ClipKind::Link => G::Link,
                        ClipKind::Image => G::Image,
                        ClipKind::Files(_) => G::Folder,
                        _ => G::Text,
                    };
                    glyphs::draw(p, box_.center(), 18.0, dim(), g);
                }
            }
            let mut right = rr.max.x - 8.0;
            let mut small = |cx: &mut Cx, a: HubAction, g: G, on: bool| {
                let b = Rect::from_center_size(pos2(right - 13.0, cy), vec2(26.0, 26.0));
                let (h, _) = cx.button(Btn::Hub(a), b);
                if h {
                    shapes::circle(cx.p, b.center(), 13.0, ink(0.14));
                }
                glyphs::draw(cx.p, b.center(), 14.5, if on { accent() } else if h { fg() } else { dim() }, g);
                right -= 28.0;
            };
            if over {
                small(cx, HubAction::ClipDelete(c.id), G::Close, false);
                small(cx, HubAction::ClipPin(c.id), G::Pin, c.pinned);
                small(cx, HubAction::ClipPaste(c.id), G::Paste, false);
            } else if c.pinned {
                glyphs::draw(p, pos2(right - 13.0, cy), 14.5, accent(), G::Pin);
                right -= 28.0;
            }
            let x = rr.min.x + 48.0;
            mid(p, x, cy - 9.0, line_max(p, &c.preview, regular(14.0), fg(), right - x - 6.0));
            let meta = if c.pinned { format!("{kind} · pinned") } else { format!("{kind} · {}", fmt_age(c.age_secs)) };
            mid(p, x, cy + 10.0, line(p, &meta, regular(12.5), faint()));
        }
    });
    scrollbar(cx.p, area, clips.len(), H, st);
    let mut left = r.max.x;
    if clips.iter().any(|c| !c.pinned) {
        let armed = st.armed.is_some_and(|a| a.0 == HubAction::ClipClear);
        left = text_button(cx, st, HubAction::ClipClear, r.max.x, r.max.y - 11.0, if armed { "Clear all?" } else { "Clear" }, armed);
    }
    footer(cx, r, "Click to copy", f, left);
}

// ------------------------------------------------------------------------------------------
// tools

fn tools(cx: &mut Cx, r: Rect, f: &Frame, st: &mut PagesUi, wake: &mut Wake) {
    let p = cx.p;
    let cols = if f.narrow { 3 } else { 4 };
    let n_rows = Tool::ALL.len().div_ceil(cols);
    let gap = 8.0;
    let w = (r.width() - gap * (cols - 1) as f32) / cols as f32;
    let h = 84.0f32.min((r.height() - FOOT_H - 104.0) / n_rows as f32 - gap);
    let armed = st.armed.map(|a| a.0);
    for (i, t) in Tool::ALL.into_iter().enumerate() {
        let a = HubAction::Tool(t);
        let b = Rect::from_min_size(
            pos2(r.min.x + (i % cols) as f32 * (w + gap), r.min.y + (i / cols) as f32 * (h + gap)),
            vec2(w, h),
        );
        let hit = cx.button(Btn::Hub(a), b);
        let hot = armed == Some(a);
        let m = st.touch(Btn::Hub(a), hit, hot);
        let body = m.rect(b, 0.07);
        face(cx, body, 15.0, Touch { on: 0.0, ..m });
        if m.on > 0.003 {
            fill(p, body, 15.0, RED.gamma_multiply(0.85 * m.on));
        }
        let g = match t {
            Tool::Screenshot => G::Camera,
            Tool::Record => G::Record,
            Tool::PickColor => G::Dropper,
            Tool::Unlock => G::Unlock,
            Tool::CleanTemp => G::Broom,
            Tool::EmptyBin => G::Bin,
            Tool::RestartExplorer => G::Refresh,
            Tool::FlushDns => G::Globe,
        };
        let c = b.center();
        glyphs::draw(p, pos2(c.x, c.y - 10.0 * (1.0 - 0.1 * m.down)), m.icon(22.0), mix(fg(), Color32::WHITE, m.on), g);
        let label = if hot { "Click again" } else { t.label() };
        centred(p, pos2(c.x, c.y + 18.0), line_max(p, label, semibold(12.5), mix(mix(dim(), fg(), m.hover), Color32::WHITE, m.on), w - 8.0));
    }

    // ---- countdown ----
    let y = r.min.y + n_rows as f32 * (h + gap) + 8.0;
    let card = Rect::from_min_max(pos2(r.min.x, y), pos2(r.max.x, y + 76.0));
    fill(p, card, 15.0, ink(0.045));
    if let Some(left) = f.hub.timer {
        wake.at(0.25);
        mid(p, card.min.x + 14.0, card.min.y + 18.0, line(p, "Timer", semibold(12.5), faint()));
        mid(p, card.min.x + 14.0, card.min.y + 48.0, line(p, &fmt_left(left), display(28.0), fg()));
        text_button(cx, st, HubAction::Timer(0), card.max.x - 14.0, card.center().y, "Cancel", false);
    } else {
        mid(p, card.min.x + 14.0, card.min.y + 18.0, line(p, "Start a timer (minutes)", semibold(12.5), faint()));
        let opts = [1u32, 5, 10, 15, 25, 45, 60];
        let cw = (card.width() - 28.0 - 6.0 * 6.0) / 7.0;
        for (i, m) in opts.into_iter().enumerate() {
            let b = Rect::from_min_size(pos2(card.min.x + 14.0 + i as f32 * (cw + 6.0), card.min.y + 34.0), vec2(cw, 30.0));
            let hit = cx.button(Btn::Hub(HubAction::Timer(m)), b);
            let t = st.touch(Btn::Hub(HubAction::Timer(m)), hit, false);
            face(cx, t.rect(b, 0.1), 15.0, t);
            centred(p, b.center(), line(p, &m.to_string(), semibold(14.0), fg()));
        }
    }
    footer(cx, r, "", f, r.max.x);
}

// ------------------------------------------------------------------------------------------
// controls

#[allow(clippy::too_many_arguments)]
fn slider(cx: &mut Cx, r: Rect, id: SliderId, value: f32, g: G, icon_act: Option<HubAction>, f: &Frame, st: &mut PagesUi, wake: &mut Wake) {
    let p = cx.p;
    let v = match st.held {
        Some((i, v, at)) if i == id && (st.slider == Some(id) || f.now - at < 1.5) => {
            wake.at(1.5);
            v
        }
        _ => value,
    };
    let cy = r.center().y;
    let ic = pos2(r.min.x + 14.0, cy);
    let mut icon = 18.0;
    if let Some(a) = icon_act {
        let hit = cx.button(Btn::Hub(a), Rect::from_center_size(ic, vec2(30.0, 30.0)));
        let t = st.touch(Btn::Hub(a), hit, false);
        icon = t.icon(icon);
        shapes::circle(p, ic, 15.0 * (1.0 - 0.1 * t.down), ink(0.11 * t.hover + 0.08 * t.down.max(0.0)));
    }
    glyphs::draw(p, ic, icon, fg(), g);

    let track = Rect::from_min_max(pos2(r.min.x + 40.0, cy - 4.0), pos2(r.max.x - 46.0, cy + 4.0));
    let (hov, _) = cx.button(Btn::Slider(id), track.expand2(vec2(10.0, 12.0)));
    st.slider_tracks.push((id, track));
    let held = st.slider == Some(id);
    let t = st.touch(Btn::Slider(id), (hov || held, held), false);
    // The knob glides to a clicked spot and to changes made elsewhere; it sticks to the
    // pointer while dragged.
    let glide = st.glide.entry(id).or_insert_with(|| Spring::new(v));
    glide.target = v;
    st.busy |= glide.update(st.dt, if held { 0.1 } else { 0.32 }, 1.0, 0.0005);
    let v = glide.value.clamp(0.0, 1.0);

    // The groove swells a little when in use.
    let h = 6.0 + 1.5 * t.hover + 1.0 * t.down.max(0.0);
    let groove = Rect::from_center_size(track.center(), vec2(track.width(), h));
    shapes::capsule(p, groove, ink(0.13));
    let x = groove.min.x + groove.width() * v;
    if x - groove.min.x > 1.0 {
        let c = if g == G::Muted { ink(0.32) } else { mix(accent(), Color32::WHITE, 0.12 * t.hover) };
        shapes::capsule(p, Rect::from_min_max(groove.min, pos2(x.max(groove.min.x + h), groove.max.y)), c);
    }
    // Knob: soft shadow, white disc, accent centre that grows under the pointer.
    let k = pos2(x, cy);
    let rad = 8.5 + 0.8 * t.hover + 0.9 * t.down;
    for (grow, a) in [(3.0, 0.05), (2.0, 0.08), (1.0, 0.12)] {
        shapes::circle(p, k + vec2(0.0, 0.8), rad + grow, Color32::from_black_alpha((a * 255.0) as u8));
    }
    shapes::circle(p, k, rad, Color32::WHITE);
    let core = if g == G::Muted { Color32::from_gray(150) } else { accent() };
    shapes::circle(p, k, rad * (0.42 + 0.14 * t.hover - 0.12 * t.down), core);
    let tx = line(p, &pct(v * 100.0), semibold(13.5), mix(dim(), fg(), t.hover));
    mid(p, r.max.x - tx.size().x, cy, tx);
}

fn controls(cx: &mut Cx, r: Rect, f: &Frame, st: &mut PagesUi, wake: &mut Wake) {
    let view = f.hub.wifi_form.view;
    if st.wifi != view {
        // Another part of the panel: fades in from its top.
        st.wifi = view;
        st.page_at = f.now;
        st.scroll.snap(0.0);
        st.armed = None;
        wake.at(0.0);
    }
    if st.mixer != f.hub.mixer {
        st.mixer = f.hub.mixer;
        st.page_at = f.now;
        st.scroll.snap(0.0);
        wake.at(0.0);
    }
    if f.hub.mixer {
        return mixer_ui::panel(cx, r, f, st, wake);
    }
    if view != WifiView::Closed {
        return wifi_ui::panel(cx, r, f, st, wake);
    }
    let p = cx.p;
    let c = f.hub.controls;
    let mut y = r.min.y;
    let has_b = c.brightness.is_some();
    let card = Rect::from_min_size(pos2(r.min.x, y), vec2(r.width(), if has_b { 122.0 } else { 82.0 }));
    fill(p, card, 15.0, ink(0.045));
    let row = |i: f32| Rect::from_min_size(pos2(card.min.x + 12.0, card.min.y + 4.0 + i * 38.0), vec2(card.width() - 26.0, 38.0));
    if let Some(v) = c.volume {
        slider(cx, row(0.0), SliderId::Volume, v, if c.muted { G::Muted } else { G::Speaker }, Some(HubAction::Mute), f, st, wake);
    } else {
        mid(p, row(0.0).min.x + 6.0, row(0.0).center().y, line(p, "No sound output found", regular(14.0), dim()));
    }
    // Output device: click for the next one.
    let o = row(1.0);
    if c.volume.is_some() {
        text_button(cx, st, HubAction::MixOpen, o.max.x + 4.0, o.center().y - 3.0, "Apps", false);
    }
    if !c.output.is_empty() {
        let b = Rect::from_min_max(pos2(o.min.x + 36.0, o.min.y + 1.0), pos2(o.max.x - 54.0, o.max.y - 7.0));
        let many = c.outputs > 1;
        let hit = if many { cx.button(Btn::Hub(HubAction::NextOutput), b) } else { (false, false) };
        let hov = hit.0;
        let t = st.touch(Btn::Hub(HubAction::NextOutput), hit, false);
        fill(p, t.rect(b, 0.03), 11.0, ink(0.09 * t.hover + 0.06 * t.down.max(0.0)));
        let hint = if many { "Switch" } else { "" };
        let hg = line(p, hint, semibold(12.5), if hov { fg() } else { faint() });
        let hw = hg.size().x;
        mid(p, b.max.x - 8.0 - hw, b.center().y, hg);
        mid(p, b.min.x + 4.0, b.center().y, line_max(p, &c.output, regular(13.5), dim(), b.width() - hw - 24.0));
    }
    if let Some(v) = c.brightness {
        slider(cx, row(2.0), SliderId::Brightness, v, G::Sun, None, f, st, wake);
    }
    y = card.max.y + 10.0;

    let onoff = |v: Option<bool>| match v {
        Some(true) => "On".to_string(),
        Some(false) => "Off".to_string(),
        None => "Not available".to_string(),
    };
    let mut sw = |a, v: Option<bool>| v.map(|v| st.switch(a, v));
    let wifi = sw(HubAction::Wifi, c.wifi);
    let bluetooth = sw(HubAction::Bluetooth, c.bluetooth);
    let mic = sw(HubAction::MicMute, c.mic_muted.map(|m| !m));
    let dark = sw(HubAction::DarkMode, Some(c.dark));
    let awake = sw(HubAction::KeepAwake, Some(f.hub.awake));
    let cable = c.net.link == Link::Cable;
    let tiles: [(HubAction, G, &str, String, bool, bool); 6] = [
        if wifi.is_none() && cable {
            // No Wi-Fi in this PC: its place goes to the cable.
            let state = if c.net.online { "Connected" } else { "No internet" };
            (HubAction::Ethernet, G::Ethernet, "Ethernet", state.into(), c.net.online, true)
        } else {
            (
                HubAction::Wifi,
                G::Wifi,
                "Wi-Fi",
                if wifi == Some(true) && !c.wifi_name.is_empty() { c.wifi_name.clone() } else { onoff(wifi) },
                wifi == Some(true),
                wifi.is_some(),
            )
        },
        (HubAction::Bluetooth, G::Bluetooth, "Bluetooth", onoff(bluetooth), bluetooth == Some(true), bluetooth.is_some()),
        (
            HubAction::MicMute,
            if mic == Some(false) { G::MicOff } else { G::Mic },
            "Microphone",
            match mic {
                Some(false) => "Muted".into(),
                Some(true) => "On".into(),
                None => "Not found".into(),
            },
            mic == Some(true),
            mic.is_some(),
        ),
        (HubAction::DarkMode, G::Moon, "Dark mode", onoff(dark), dark == Some(true), true),
        (HubAction::KeepAwake, G::Cup, "Keep awake", onoff(awake), awake == Some(true), true),
        (
            HubAction::PowerMode,
            G::Bolt,
            "Power plan",
            if c.power_mode.is_empty() { "…".into() } else { c.power_mode.clone() },
            c.power_mode.contains("erformance"),
            !c.power_mode.is_empty(),
        ),
    ];
    let cols = if f.narrow { 2 } else { 3 };
    let gap = 8.0;
    let w = (r.width() - gap * (cols - 1) as f32) / cols as f32;
    let nr = tiles.len().div_ceil(cols) as f32;
    let h = ((r.max.y - FOOT_H - y) / nr - gap).clamp(48.0, 82.0);
    for (i, (a, g, name, state, on, avail)) in tiles.into_iter().enumerate() {
        let b = Rect::from_min_size(pos2(r.min.x + (i % cols) as f32 * (w + gap), y + (i / cols) as f32 * (h + gap)), vec2(w, h));
        // Wi-Fi has two parts: the disc switches it, the rest opens its networks.
        let split = a == HubAction::Wifi && avail;
        let (disc_r, rest) = b.split_left_right_at_x(b.min.x + 45.0);
        let act = if split { HubAction::WifiOpen } else { a };
        let hit = if avail { cx.button(Btn::Hub(act), if split { rest } else { b }) } else { (false, false) };
        let t = st.touch(Btn::Hub(act), hit, on);
        let disc = if split {
            let hit = cx.button(Btn::Hub(a), disc_r);
            st.touch(Btn::Hub(a), hit, on)
        } else {
            t
        };
        let body = t.rect(b, 0.055);
        face(cx, body, 15.0, t);
        // Icon in a disc that fills when the switch is on.
        let ic = pos2(body.min.x + 24.0, b.center().y);
        shapes::circle(p, ic, 14.0 * (1.0 - 0.08 * disc.down) + if split { 1.5 * disc.hover } else { 0.0 }, mix(ink(0.07), accent(), disc.on));
        if split {
            glyphs::draw(p, pos2(b.max.x - 13.0, b.center().y), 13.0, mix(faint(), fg(), t.hover), G::Right);
        }
        let lit = accent();
        let dark_on_accent = lit.r() as u32 * 3 + lit.g() as u32 * 6 + lit.b() as u32 > 1500;
        let on_col = if dark_on_accent { Color32::from_gray(20) } else { Color32::WHITE };
        glyphs::draw(p, ic, disc.icon(16.0), if avail { mix(fg(), on_col, disc.on) } else { faint() }, g);
        let x = b.min.x + 46.0;
        let room = b.max.x - x - if split { 22.0 } else { 6.0 };
        mid(p, x, b.center().y - 9.0, line_max(p, name, semibold(13.5), if avail { fg() } else { faint() }, room));
        mid(p, x, b.center().y + 9.5, line_max(p, &state, regular(12.5), dim(), room));
    }
    footer(cx, r, if cable && wifi.is_some() { c.net.text() } else { "" }, f, r.max.x);
}

// ------------------------------------------------------------------------------------------
// search

fn search(cx: &mut Cx, r: Rect, f: &Frame, st: &mut PagesUi, wake: &mut Wake) {
    let p = cx.p;
    let h = f.hub;
    let bar = Rect::from_min_size(r.min, vec2(r.width(), 42.0));
    fill(p, bar, 14.0, ink(0.09));
    if h.typing {
        let pts = shapes::squircle(bar, 14.0 * round_k().min(1.15), cx.ppp);
        p.add(Shape::mesh(shapes::inner_ring(&pts, 1.5, accent_a(0.7), cx.ppp)));
    }
    // A click on the box takes the keyboard back.
    cx.button(Btn::Hub(HubAction::Page(Page::Search)), bar);
    let cy = bar.center().y;
    glyphs::draw(p, pos2(bar.min.x + 22.0, cy), 18.0, if h.typing { accent() } else { dim() }, G::Search);
    let x = bar.min.x + 42.0;
    let max_w = bar.max.x - x - 16.0;
    let caret;
    if h.query.is_empty() {
        mid(p, x + 2.0, cy, line_max(p, "Apps, files, settings, or a sum like 15% of 240", regular(14.5), faint(), max_w));
        caret = x;
    } else {
        // The end of a long query stays visible.
        let g = line(p, h.query, regular(16.0), fg());
        let w = g.size().x;
        let cp = p.with_clip_rect(Rect::from_min_max(pos2(x, bar.min.y), pos2(x + max_w, bar.max.y)).intersect(p.clip_rect()));
        mid(&cp, x + (max_w - 4.0 - w).min(0.0), cy, g);
        caret = x + w.min(max_w - 4.0) + 1.5;
    }
    if h.typing {
        let ph = f.now.rem_euclid(1.06);
        if ph < 0.53 {
            p.line_segment([pos2(caret, cy - 9.0), pos2(caret, cy + 9.0)], Stroke::new(1.5, accent()));
        }
        wake.at(if ph < 0.53 { 0.53 - ph } else { 1.06 - ph } + 0.005);
    }

    const H: f32 = 42.0;
    let area = Rect::from_min_max(pos2(r.min.x, bar.max.y + 8.0), pos2(r.max.x, r.max.y - FOOT_H));
    let n = h.found.len();
    if n == 0 {
        if h.query.trim().is_empty() {
            empty(p, area, "Start typing", "Everything is searched on this PC, nothing is sent online");
        } else if h.indexing {
            empty(p, area, "Reading your files…", "Results appear as they are found");
        }
    }
    if st.last_selected != h.selected {
        st.last_selected = h.selected;
        let top = h.selected as f32 * H;
        if top < st.scroll.target {
            st.scroll.target = top;
        } else if top + H > st.scroll.target + area.height() {
            st.scroll.target = top + H - area.height();
        }
    }
    let vis = rows(area, n, H, st, cx.ppp);
    clipped(cx, area, |cx| {
        let p = cx.p;
        for (i, rr) in vis {
            let it = &h.found[i];
            let (hov, _) = cx.button(Btn::Hub(HubAction::SearchOpen(i)), rr);
            let sel = i == h.selected;
            if sel || hov {
                fill(p, rr.shrink2(vec2(0.0, 1.0)), 11.0, if sel { accent_a(0.16) } else { ink(0.06) });
            }
            let cy = rr.center().y;
            let g = match it.kind {
                FoundKind::App | FoundKind::Window => G::Window,
                FoundKind::Setting => G::Gear,
                FoundKind::Folder => G::Folder,
                FoundKind::File => G::Doc,
                FoundKind::Calc => G::Equals,
                FoundKind::Web => G::Globe,
            };
            icon_or(cx, it.tex, pos2(rr.min.x + 21.0, cy), g);
            let tag = match it.kind {
                FoundKind::App => "App",
                FoundKind::Window => "Open window",
                FoundKind::Setting => "Setting",
                FoundKind::Folder => "Folder",
                FoundKind::File => "",
                FoundKind::Calc => "Copy",
                FoundKind::Web => "Web",
            };
            let tg = line(p, tag, regular(12.5), faint());
            let right = rr.max.x - 12.0 - tg.size().x;
            mid(p, right, cy, tg);
            let x = rr.min.x + 42.0;
            let w = right - x - 10.0;
            if it.sub.is_empty() {
                mid(p, x, cy, line_max(p, &it.title, semibold(14.5), fg(), w));
            } else {
                mid(p, x, cy - 9.0, line_max(p, &it.title, semibold(14.5), fg(), w));
                mid(p, x, cy + 10.0, line_max(p, &it.sub, regular(12.5), faint(), w));
            }
        }
    });
    scrollbar(p, area, n, H, st);
    let tip = if h.indexing { "Reading your files…" } else { "Enter opens · Ctrl+Shift+Enter as administrator · Right-click for more" };
    footer(cx, r, tip, f, r.max.x);
}

// ------------------------------------------------------------------------------------------
// calendar & reminders

/// Round icon button.
fn round(cx: &mut Cx, st: &mut PagesUi, a: HubAction, c: Pos2, rad: f32, g: G) {
    let hit = cx.button(Btn::Hub(a), Rect::from_center_size(c, vec2(rad * 2.0, rad * 2.0)));
    let t = st.touch(Btn::Hub(a), hit, false);
    shapes::circle(cx.p, c, rad * (1.0 - 0.1 * t.down), ink(0.07 + 0.08 * t.hover + 0.08 * t.down.max(0.0)));
    glyphs::draw(cx.p, c, t.icon(rad * 1.15), fg(), g);
}

fn calendar(cx: &mut Cx, r: Rect, f: &Frame, st: &mut PagesUi, wake: &mut Wake) {
    let Some(cal) = f.hub.calendar else { return };
    if let Some(d) = &cal.draft {
        reminder_form(cx, r, f, d, st, wake);
        return;
    }
    let p = cx.p;
    // Wide: month on the left, the day on the right. Narrow: one above the other.
    let grid_w = if f.narrow { r.width() } else { 232.0 };
    let grid_h = if f.narrow { 214.0 } else { r.height() - 4.0 };
    let grid = Rect::from_min_size(r.min, vec2(grid_w, grid_h));
    let side = if f.narrow {
        Rect::from_min_max(pos2(r.min.x, grid.max.y + 8.0), r.max)
    } else {
        Rect::from_min_max(pos2(grid.max.x + 16.0, r.min.y), r.max)
    };
    month(cx, grid, cal, st);

    // ---- the chosen day ----
    let head = format!("{}, {}", reminders::WEEKDAYS[cal.day.weekday() as usize], cal.day.text(f.month_first));
    mid(p, side.min.x, side.min.y + 14.0, line_max(p, &head, semibold(14.5), fg(), side.width() - 34.0));
    round(cx, st, HubAction::CalNew, pos2(side.max.x - 14.0, side.min.y + 14.0), 14.0, G::Plus);
    let area = Rect::from_min_max(pos2(side.min.x, side.min.y + 36.0), pos2(side.max.x, side.max.y - FOOT_H));
    let list: Vec<_> = cal.on(cal.day).collect();
    if list.is_empty() {
        let c = area.center();
        centred(p, pos2(c.x, c.y - 10.0), line(p, "No reminders", semibold(14.5), dim()));
        centred(p, pos2(c.x, c.y + 10.0), line_max(p, "Press + to add one", regular(13.0), faint(), area.width()));
    }
    const H: f32 = 56.0;
    let vis = rows(area, list.len(), H, st, cx.ppp);
    let now_day = cal.today;
    clipped(cx, area, |cx| {
        for (i, rr) in vis {
            let it = list[i];
            let b = Btn::Hub(HubAction::CalEdit(it.id));
            let body = rr.shrink2(vec2(0.0, 2.5));
            let hit = cx.button(b, body);
            let t = st.touch(b, hit, false);
            let face_r = t.rect(body, 0.03);
            face(cx, face_r, 12.0, t);
            let past = it.fired || it.date < now_day;
            shapes::capsule(cx.p, Rect::from_min_size(pos2(face_r.min.x + 8.0, body.min.y + 10.0), vec2(3.0, body.height() - 20.0)), if past { ink(0.3) } else { accent() });
            let x = body.min.x + 18.0;
            let tg = line(cx.p, &reminders::time_text(it.time, f.h24), semibold(12.5), dim());
            let tw = tg.size().x;
            mid(cx.p, body.max.x - 10.0 - tw, body.center().y - 9.0, tg);
            mid(cx.p, x, body.center().y - 9.0, line_max(cx.p, &it.title, semibold(14.0), if past { dim() } else { fg() }, body.max.x - tw - 18.0 - x));
            let note = it.note.split_whitespace().take(30).collect::<Vec<_>>().join(" ");
            let note = if note.is_empty() { "No note".to_string() } else { note };
            mid(cx.p, x, body.center().y + 10.0, line_max(cx.p, &note, regular(12.5), faint(), body.max.x - 10.0 - x));
        }
    });
    scrollbar(p, area, list.len(), H, st);
    footer(cx, side, "", f, side.max.x);
}

fn month(cx: &mut Cx, r: Rect, cal: &Calendar, st: &mut PagesUi) {
    let p = cx.p;
    let (y, m) = (cal.day.y, cal.day.m.clamp(1, 12));
    let title = format!("{} {y}", reminders::MONTHS[m as usize - 1]);
    mid(p, r.min.x + 4.0, r.min.y + 14.0, line(p, &title, semibold(14.5), fg()));
    round(cx, st, HubAction::CalMonth(1), pos2(r.max.x - 13.0, r.min.y + 14.0), 13.0, G::Right);
    round(cx, st, HubAction::CalMonth(-1), pos2(r.max.x - 43.0, r.min.y + 14.0), 13.0, G::Left);
    let first = Date { y, m, d: 1 }.weekday() as usize;
    let n = reminders::days_in(y, m) as usize;
    let cw = r.width() / 7.0;
    let top = r.min.y + 34.0;
    for (i, d) in reminders::WEEKDAYS.iter().enumerate() {
        centred(p, pos2(r.min.x + (i as f32 + 0.5) * cw, top + 8.0), line(p, &d[..2], semibold(11.5), faint()));
    }
    let away = (cal.today.y, cal.today.m) != (y, m);
    let foot = if away { 30.0 } else { 0.0 };
    let ch = ((r.max.y - top - 20.0 - foot) / 6.0).min(40.0);
    for d in 1..=n {
        let k = first + d - 1;
        let c = pos2(r.min.x + ((k % 7) as f32 + 0.5) * cw, top + 20.0 + ((k / 7) as f32 + 0.5) * ch);
        let date = Date { y, m, d: d as u8 };
        let b = Btn::Hub(HubAction::CalDay(d as u8));
        let hit = cx.button(b, Rect::from_center_size(c, vec2(cw, ch)));
        let t = st.touch(b, hit, date == cal.day);
        let rad = (ch.min(cw) / 2.0 - 1.0) * (1.0 - 0.1 * t.down);
        let today = date == cal.today;
        shapes::circle(p, c, rad, ink(0.09 * t.hover + 0.2 * t.on));
        if today {
            p.circle_stroke(c, rad - 0.75, Stroke::new(1.5, accent()));
        }
        centred(p, c, line(p, &d.to_string(), semibold(13.5), if today || t.on > 0.5 { fg() } else { mix(dim(), fg(), t.hover) }));
        if cal.on(date).next().is_some() {
            shapes::circle(p, pos2(c.x, c.y + rad - 5.0), 1.8, accent());
        }
    }
    if away {
        text_button(cx, st, HubAction::CalToday, r.min.x + 62.0, r.max.y - 13.0, "Today", false);
    }
}

/// Rows of `text` no wider than `w`: byte ranges, without the space or line break they end at.
fn wrap(p: &Painter, text: &str, font: &egui::FontId, w: f32) -> Vec<(usize, usize)> {
    let width = |s: &str| line(p, s, font.clone(), fg()).size().x;
    let mut out = Vec::new();
    let mut at = 0;
    for para in text.split('\n') {
        let end = at + para.len();
        let mut from = at;
        let mut fits = at;
        for (i, _) in para.match_indices(' ').chain([(para.len(), "")]) {
            let i = at + i;
            if width(&text[from..i]) <= w {
                fits = i;
                continue;
            }
            if fits > from {
                out.push((from, fits));
                from = fits + 1;
            }
            // A single word wider than the row: break it anywhere.
            while from < i && width(&text[from..i]) > w {
                let mut cut = from;
                for (k, c) in text[from..i].char_indices() {
                    if k > 0 && width(&text[from..from + k + c.len_utf8()]) > w {
                        break;
                    }
                    cut = from + k + c.len_utf8();
                }
                out.push((from, cut));
                from = cut;
            }
            fits = i.max(from);
        }
        out.push((from.min(end), end));
        at = end + 1;
    }
    out
}

/// A text box with its caret. A click on it comes back as `act`.
#[allow(clippy::too_many_arguments)]
fn text_box(cx: &mut Cx, r: Rect, b: &TextBox, hint: &str, act: HubAction, active: bool, f: &Frame, st: &mut PagesUi, wake: &mut Wake, multi: bool) {
    let a = Btn::Hub(act);
    let hit = cx.button(a, r);
    let t = st.touch(a, hit, active);
    let rad = 12.0 * round_k().min(1.15);
    fill(cx.p, r, 12.0, ink(0.07 + 0.03 * t.hover));
    if t.on > 0.01 {
        let pts = shapes::squircle(r, rad, cx.ppp);
        cx.p.add(Shape::mesh(shapes::inner_ring(&pts, 1.5, accent_a(0.8 * t.on), cx.ppp)));
    }
    let font = if multi { regular(14.0) } else { semibold(14.5) };
    let inner = r.shrink2(vec2(12.0, if multi { 9.0 } else { 4.0 }));
    let p = cx.p.with_clip_rect(r.shrink(2.0).intersect(cx.p.clip_rect()));
    const LH: f32 = 20.0;
    let ranges = if multi { wrap(&p, &b.text, &font, inner.width() - 2.0) } else { vec![(0, b.text.len())] };
    let row = ranges.iter().rposition(|(s, _)| b.caret >= *s).unwrap_or(0);
    let shown = if multi { ((inner.height() / LH).floor() as usize).max(1) } else { 1 };
    let first = (row + 1).saturating_sub(shown);
    let y_of = |i: usize| if multi { inner.min.y + ((i - first) as f32 + 0.5) * LH } else { inner.center().y };
    if b.text.is_empty() {
        mid(&p, inner.min.x, y_of(0), line_max(&p, hint, regular(14.0), faint(), inner.width()));
    }
    for (i, (s, e)) in ranges.iter().enumerate().skip(first).take(shown) {
        let txt = &b.text[*s..*e];
        let g = line(&p, txt, font.clone(), fg());
        let rtl = super::island::is_rtl_text(txt);
        let caret = (i == row).then(|| line(&p, &b.text[*s..b.caret.clamp(*s, *e)], font.clone(), fg()).size().x);
        // One-line boxes slide so the caret stays in view.
        let slide = if multi { 0.0 } else { caret.map_or(0.0, |c| (c - inner.width() + 2.0).max(0.0)) };
        let x = if rtl { inner.max.x - g.size().x + slide } else { inner.min.x - slide };
        let w = g.size().x;
        mid(&p, x, y_of(i), g);
        if let Some(c) = caret.filter(|_| active && f.hub.typing) {
            let ph = f.now.rem_euclid(1.06);
            if ph < 0.53 {
                let cx_ = if rtl { x + w - c } else { x + c } + 0.5;
                p.line_segment([pos2(cx_, y_of(i) - 8.5), pos2(cx_, y_of(i) + 8.5)], Stroke::new(1.5, accent()));
            }
            wake.at(if ph < 0.53 { 0.53 - ph } else { 1.06 - ph } + 0.005);
        }
    }
}

fn reminder_form(cx: &mut Cx, r: Rect, f: &Frame, d: &Draft, st: &mut PagesUi, wake: &mut Wake) {
    let p = cx.p;
    let head = format!("{} · {}", if d.id.is_some() { "Edit reminder" } else { "New reminder" }, d.date.text(f.month_first));
    mid(p, r.min.x + 2.0, r.min.y + 13.0, line_max(p, &head, semibold(14.5), fg(), r.width() - 90.0));
    let count = |have: usize, max: usize| line(p, &format!("{have}/{max}"), regular(12.0), if have >= max { RED } else { faint() });

    // ---- title ----
    let tb = Rect::from_min_size(pos2(r.min.x, r.min.y + 32.0), vec2(r.width(), 38.0));
    text_box(cx, tb, &d.title, "What should I remind you about?", HubAction::CalField(Field::Title), d.field == Field::Title, f, st, wake, false);
    let c = count(d.title.count(), reminders::MAX_TITLE);
    mid(p, r.max.x - c.size().x, r.min.y + 13.0, c);

    // ---- time: hours and minutes ----
    let ty = tb.max.y + 26.0;
    mid(p, r.min.x + 2.0, ty, line(p, "Time", semibold(13.0), dim()));
    let tg = line(p, &reminders::time_text(d.time, f.h24), display(20.0), fg());
    let right = r.max.x;
    let step = |cx: &mut Cx, st: &mut PagesUi, x: f32, label: &str, by: i16| {
        let g = line(cx.p, label, semibold(12.0), dim());
        let w = g.size().x;
        round(cx, st, HubAction::CalTime(by), pos2(x - 13.0, ty), 13.0, G::Plus);
        mid(cx.p, x - 32.0 - w, ty, g);
        round(cx, st, HubAction::CalTime(-by), pos2(x - 51.0 - w, ty), 13.0, G::Minus);
        x - 64.0 - w
    };
    let x = step(cx, st, right, "min", 5);
    step(cx, st, x - 12.0, "hour", 60);
    mid(p, r.min.x + 40.0, ty, tg);

    // ---- note ----
    let ny = ty + 22.0;
    let nb = Rect::from_min_max(pos2(r.min.x, ny), pos2(r.max.x, r.max.y - 58.0));
    text_box(cx, nb, &d.note, "Notes (optional)", HubAction::CalField(Field::Note), d.field == Field::Note, f, st, wake, true);
    let c = count(d.note.count(), reminders::MAX_NOTE);
    mid(p, r.max.x - c.size().x, nb.max.y + 11.0, c);

    // ---- buttons ----
    let by = r.max.y - 13.0;
    let x = text_button(cx, st, HubAction::CalSave, r.max.x, by, "Save", false);
    let x = text_button(cx, st, HubAction::CalCancel, x - 8.0, by, "Cancel", false);
    if let Some(id) = d.id {
        let a = HubAction::CalDelete(id);
        let armed = st.armed.is_some_and(|x| x.0 == a);
        text_button(cx, st, a, x - 8.0, by, if armed { "Sure?" } else { "Delete" }, armed);
    }
    let note = Frame { hub: f.hub, stats: f.stats, ..*f };
    footer(cx, Rect::from_min_max(r.min, pos2(r.max.x, r.max.y)), "", &note, x - 90.0);
}
