//! The dock's picture: the glass bar with its icons, and the list that opens above it
//! (background apps, or the windows of one app). Painting and pointer logic only; `dock.rs`
//! supplies the data and carries out the clicks.

use std::sync::Arc;

use egui::{Align2, Color32, Galley, Painter, Pos2, Rect, Shape, Stroke, TextureId, Vec2, pos2, vec2};

use super::anim::{Leaving, Spring, lerp, smoothstep};
use super::glyphs::{self, G};
use super::hub::{Link, Net};
use super::icons;
use super::look::*;
use super::shapes::{self, Fill};
use super::state::Clock;

/// Space between the bar and the edge of the screen (points).
pub const GAP: f32 = 8.0;
const PAD_X: f32 = 9.0;
const PAD_TOP: f32 = 8.0;
/// Room under the icons for the dots.
const PAD_BOTTOM: f32 = 11.0;
const SPACE: f32 = 8.0;
/// How much an icon grows under the pointer.
pub const GROW: f32 = 0.34;
const TIP_H: f32 = 28.0;
const SMALLEST: f32 = 24.0;

pub fn bar_h(size: f32) -> f32 {
    size + PAD_TOP + PAD_BOTTOM
}

/// Height of the dock's window: the bar, icons at their largest, a hop and the name above.
pub fn window_h(size: f32) -> f32 {
    (GAP + bar_h(size) + size * (GROW + 0.12) + TIP_H + 12.0).ceil()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Icon {
    /// At rest size, and large enough for the magnified icon.
    Image(TextureId, TextureId),
    RustTm,
    Claude,
    Web,
    /// Windows asks for administrator permission.
    Shield,
    Generic,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Item {
    /// Stays the same for as long as the icon is in the dock.
    pub key: u64,
    pub name: String,
    pub icon: Icon,
    pub windows: usize,
    pub active: bool,
    /// Wants attention.
    pub urgent: bool,
    /// Clicked, and its window isn't there yet.
    pub launching: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Hit {
    Start,
    Search,
    /// By key.
    App(u64),
    Background,
    /// The keyboard language.
    Lang,
    Status,
    Clock,
    Desktop,
    /// The plus: put something into the dock.
    Add,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Battery {
    pub percent: u8,
    pub charging: bool,
}

pub struct View<'a> {
    pub items: &'a [Item],
    pub clock: Clock,
    pub h24: bool,
    pub month_first: bool,
    pub start: bool,
    pub search: bool,
    pub background: bool,
    pub status: bool,
    pub time: bool,
    pub date: bool,
    pub desktop: bool,
    pub add: bool,
    /// Something is being dragged over the dock: it would land before this app.
    pub drop: Option<usize>,
    pub battery: Option<Battery>,
    pub net: Net,
    /// Keyboard language: as short as it gets, and its name.
    pub lang: Option<(&'a str, &'a str)>,
    /// The volume was just changed with the wheel: percent, muted.
    pub volume: Option<(u8, bool)>,
    /// Apps with windows show previews instead of their name.
    pub previews: bool,
    /// Icon size asked for (points).
    pub size: f32,
    pub magnify: bool,
    /// Real blurred glass behind the window: the bar can be more see-through.
    pub blurred: bool,
    /// False = slid away below the edge.
    pub shown: bool,
    /// Which button's list is open.
    pub open: Option<Hit>,
}

pub struct Out {
    /// The glass (window points), and its corner radius.
    pub bar: Rect,
    pub radius: f32,
    pub hits: Vec<(Hit, Rect)>,
    pub click: Option<Hit>,
    /// What the pointer is on.
    pub hover: Option<Hit>,
    pub animating: bool,
    /// Fully slid away.
    pub hidden: bool,
    /// The pointer is on the dock.
    pub over: bool,
    /// Seconds until the picture changes by itself.
    pub wake: Option<f64>,
}

impl Default for Out {
    fn default() -> Self {
        Self { bar: Rect::NOTHING, radius: 0.0, hits: Vec::new(), click: None, hover: None, animating: false, hidden: false, over: false, wake: None }
    }
}

#[derive(Clone, Default)]
struct Feel {
    hover: Spring,
    down: Spring,
    /// 0 = not in the dock (yet / any more).
    here: Spring,
    dot: Spring,
    /// When it started hopping.
    hop: Option<f64>,
    urgent: bool,
}

struct Shown {
    item: Item,
    feel: Feel,
    leaving: bool,
}

#[derive(Default)]
pub struct DockUi {
    list: Vec<Shown>,
    /// Buttons that aren't apps: start, search, background, status, clock, desktop, plus,
    /// language.
    fixed: [Feel; 8],
    /// Room for what is being dragged, and before which app.
    gap: Spring,
    gap_at: usize,
    mag: Spring,
    /// Last pointer position on the bar (keeps the wave's place while it dies down).
    px: f32,
    rise: Spring,
    press: Option<Hit>,
    tip: Option<(Hit, f64)>,
    tip_a: Spring,
    /// A menu is open: no name above the icon, it would cover the menu.
    pub quiet: bool,
    last: Option<f64>,
    was_moving: bool,
    ready: bool,
}

#[derive(Clone)]
enum Kind {
    Fixed(Hit, usize),
    App(usize),
    Sep,
    Gap,
}

struct Slot {
    kind: Kind,
    /// Width at rest, including the space after it.
    w: f32,
    /// Follows the magnifying wave.
    grows: bool,
}

fn feel(f: &mut Feel, hover: bool, down: bool, dt: f32) -> bool {
    f.hover.target = f32::from(u8::from(hover));
    f.down.target = f32::from(u8::from(down));
    let mut m = f.hover.update(dt, 0.22, 1.0, 0.004);
    m |= if down { f.down.update(dt, 0.14, 1.0, 0.004) } else { f.down.update(dt, 0.42, 0.55, 0.004) };
    m
}

/// Bring the shown icons in line with `items`: new ones grow in, closed ones shrink away.
fn merge(list: &mut Vec<Shown>, items: &[Item], animate: bool) {
    let mut old: Vec<Shown> = std::mem::take(list);
    // Leaving icons keep their place: remember who stood before each.
    let mut ghosts: Vec<(Option<u64>, Shown)> = Vec::new();
    let mut before = None;
    let mut i = 0;
    while i < old.len() {
        let key = old[i].item.key;
        if items.iter().any(|n| n.key == key) {
            i += 1;
        } else {
            let mut s = old.remove(i);
            s.leaving = true;
            s.item.launching = false;
            if s.feel.here.value > 0.02 {
                ghosts.push((before, s));
            }
        }
        before = Some(key);
    }
    for n in items {
        let feel = match old.iter().position(|s| s.item.key == n.key) {
            Some(i) => old.swap_remove(i).feel,
            None => Feel { here: Spring::new(if animate { 0.0 } else { 1.0 }), ..Default::default() },
        };
        list.push(Shown { item: n.clone(), feel, leaving: false });
    }
    for (b, s) in ghosts {
        let at = b.and_then(|k| list.iter().position(|x| x.item.key == k)).map_or(0, |i| i + 1);
        list.insert(at, s);
    }
}

fn clock_text(p: &Painter, v: &View) -> Option<(Vec<Arc<Galley>>, f32)> {
    let mut g = Vec::new();
    if v.time {
        let t = v.clock.time_text(false, v.h24);
        g.push(line(p, &if v.h24 { t } else { format!("{t} {}", v.clock.ampm()) }, semibold(13.5), fg()));
    }
    if v.date {
        let small = v.time;
        g.push(line(p, &v.clock.date().text(v.month_first), regular(if small { 11.5 } else { 13.5 }), if small { dim() } else { fg() }));
    }
    let w = g.iter().map(|g| g.size().x).fold(0.0, f32::max);
    (!g.is_empty()).then_some((g, w))
}

/// Icon size that lets everything fit into `width`, and how many icons fit at that size.
fn fit(want: f32, icons: usize, rest: f32, width: f32) -> (f32, usize) {
    let room = width - 2.0 * GAP - 2.0 * PAD_X - rest;
    let n = icons.max(1) as f32;
    let size = (room / n - SPACE).min(want).max(SMALLEST).floor();
    (size, ((room / (size + SPACE)).floor().max(1.0)) as usize)
}

pub fn ui(ui: &mut egui::Ui, st: &mut DockUi, v: &View) -> Out {
    let mut out = Out::default();
    let p = ui.painter().clone();
    let full = ui.max_rect();
    let ppp = p.pixels_per_point();
    let (now, pointer, pressed, released, held) = ui.input(|i| {
        (i.time, i.pointer.hover_pos(), i.pointer.primary_pressed(), i.pointer.primary_released(), i.pointer.primary_down())
    });
    let dt = st.last.map_or(1.0 / 60.0, |l| (now - l) as f32);
    let dt = if st.was_moving { dt.clamp(0.0, 0.1) } else { dt.clamp(0.0, 1.0 / 60.0) };
    st.last = Some(now);
    let mut moving = begin_frame();

    // ---- what is in the dock ----
    merge(&mut st.list, v.items, st.ready);
    match v.drop {
        Some(n) => st.gap_at = n,
        // It landed: the new icon takes over the room that was made for it.
        None if st.gap.value > 0.3 => {
            if let Some(s) = st.list.iter_mut().find(|s| !s.leaving && s.feel.here.value < 0.05) {
                s.feel.here.snap(st.gap.value);
                st.gap.snap(0.0);
            }
        }
        None => {}
    }
    st.gap.target = f32::from(u8::from(v.drop.is_some()));
    moving |= st.gap.update(dt, 0.30, 0.86, 0.004);
    let gap = st.gap.value.max(0.0);
    let clock = clock_text(&p, v);
    let batt = v.battery.filter(|_| v.status).map(|b| (b, line(&p, &format!("{}%", b.percent), regular(12.0), dim())));
    let status_w = 60.0 + batt.as_ref().map_or(0.0, |(_, g)| g.size().x + 40.0);
    // Arabic letters are small for their size.
    let lang = v.lang.map(|l| line(&p, l.0, semibold(if l.0.is_ascii() { 12.5 } else { 16.0 }), fg()));
    let lang_w = lang.as_ref().map_or(0.0, |g| (g.size().x + 14.0).max(30.0));
    let tail: f32 = [(v.background, 32.0), (lang.is_some(), lang_w), (v.status, status_w), (v.desktop, 18.0)].iter().filter(|x| x.0).map(|x| x.1).sum::<f32>()
        + clock.as_ref().map_or(0.0, |c| c.1 + 18.0);
    let seps = usize::from(v.start || v.search) + usize::from(tail > 0.0);
    let heads = usize::from(v.start) + usize::from(v.search);
    let sep_w = 17.0;
    let (size, fits) = fit(v.size, heads + usize::from(v.add) + usize::from(v.drop.is_some()) + st.list.iter().filter(|s| !s.leaving).count(), tail + seps as f32 * sep_w, full.width());
    let mut slots: Vec<Slot> = Vec::new();
    let tile = size + SPACE;
    for (on, hit, i) in [(v.start, Hit::Start, 0), (v.search, Hit::Search, 1)] {
        if on {
            slots.push(Slot { kind: Kind::Fixed(hit, i), w: tile, grows: true });
        }
    }
    if heads > 0 && (!st.list.is_empty() || v.add || gap > 0.0) {
        slots.push(Slot { kind: Kind::Sep, w: sep_w, grows: false });
    }
    let mut nth = 0;
    let mut room = gap > 0.01;
    for (i, s) in st.list.iter_mut().enumerate() {
        if room && !s.leaving && nth == st.gap_at {
            slots.push(Slot { kind: Kind::Gap, w: tile * gap, grows: false });
            room = false;
        }
        nth += usize::from(!s.leaving);
        s.feel.here.target = if s.leaving || i + heads + usize::from(v.add) >= fits { 0.0 } else { 1.0 };
        moving |= s.feel.here.update(dt, 0.36, 0.86, 0.004);
        slots.push(Slot { kind: Kind::App(i), w: tile * s.feel.here.value.max(0.0), grows: true });
    }
    if room {
        slots.push(Slot { kind: Kind::Gap, w: tile * gap, grows: false });
    }
    if v.add {
        slots.push(Slot { kind: Kind::Fixed(Hit::Add, 6), w: tile, grows: true });
    }
    if tail > 0.0 {
        if !slots.is_empty() {
            slots.push(Slot { kind: Kind::Sep, w: sep_w, grows: false });
        }
        if v.background {
            slots.push(Slot { kind: Kind::Fixed(Hit::Background, 2), w: 32.0, grows: false });
        }
        if lang.is_some() {
            slots.push(Slot { kind: Kind::Fixed(Hit::Lang, 7), w: lang_w, grows: false });
        }
        if v.status {
            slots.push(Slot { kind: Kind::Fixed(Hit::Status, 3), w: status_w, grows: false });
        }
        if let Some((_, w)) = &clock {
            slots.push(Slot { kind: Kind::Fixed(Hit::Clock, 4), w: w + 18.0, grows: false });
        }
        if v.desktop {
            slots.push(Slot { kind: Kind::Fixed(Hit::Desktop, 5), w: 18.0, grows: false });
        }
    }

    // ---- sliding in and out ----
    if !st.ready {
        st.rise.snap(0.0);
        st.ready = true;
    }
    st.rise.target = f32::from(u8::from(v.shown));
    moving |= st.rise.update(dt, if v.shown { 0.42 } else { 0.34 }, if v.shown { 0.82 } else { 1.0 }, 0.002);
    out.hidden = !v.shown && st.rise.value <= 0.003;
    let h = bar_h(size);
    let bottom = full.max.y - GAP + (1.0 - st.rise.value) * (h + GAP + 2.0);

    // ---- the wave under the pointer ----
    let base_w: f32 = slots.iter().map(|s| s.w).sum();
    let base_x = full.center().x - base_w / 2.0;
    let zone = Rect::from_min_max(pos2(base_x - PAD_X, bottom - h), pos2(base_x + base_w + PAD_X, full.max.y + 1.0));
    // While magnified, the icons reach above the bar and the bar is wider.
    // A bar that already fills the screen has less room to swell.
    let amp = GROW.min(((full.width() - base_w) / 2.0 - PAD_X - 3.0).max(0.0) / (2.7 * tile)) * st.mag.value;
    let reach = zone.expand2(vec2(size * amp * 1.6, 0.0));
    let up = size * amp;
    let on_bar = pointer.filter(|q| v.shown && Rect::from_min_max(pos2(reach.min.x, reach.min.y - up), reach.max).contains(*q));
    out.over = on_bar.is_some();
    if let Some(q) = on_bar {
        st.px = q.x;
    }
    st.mag.target = f32::from(u8::from(v.magnify && on_bar.is_some()));
    moving |= st.mag.update(dt, 0.24, 1.0, 0.003);
    let grow = |c: f32| {
        let d = ((c - st.px) / (2.6 * tile)).abs().min(1.0);
        1.0 + amp * (std::f32::consts::FRAC_PI_2 * d).cos().powi(2)
    };
    // Left edges at rest and magnified. The point under the pointer stays where it is, so the
    // wave never runs away from it.
    let mut spans = Vec::with_capacity(slots.len());
    let (mut a, mut b, mut under) = (base_x, 0.0, None);
    for s in &slots {
        let k = if s.grows { grow(a + s.w / 2.0) } else { 1.0 };
        let w = s.w * k;
        if st.px >= a && st.px < a + s.w {
            under = Some(b + (st.px - a) * k);
        }
        spans.push((b, w, k));
        a += s.w;
        b += w;
    }
    let extra = b - base_w;
    let shift = match under {
        Some(u) => st.px - u,
        None => base_x - if st.px >= a { extra } else { 0.0 },
    };
    let shift = if extra < 0.01 { base_x } else { shift };
    let bar = Rect::from_min_max(pos2(shift - PAD_X, bottom - h), pos2(shift + b + PAD_X - 1.0, bottom));
    let radius = (h * 0.32 * round_k()).min(h / 2.0);
    (out.bar, out.radius) = (bar, radius);

    // The gap below the bar belongs to it (as good as invisible, but it takes the pointer):
    // buttons can be hit by throwing the mouse at the edge of the screen.
    let below = Rect::from_min_max(pos2(bar.min.x, bar.max.y - radius), pos2(bar.max.x, full.max.y));
    if st.rise.value > 0.5 {
        p.rect_filled(below, 0.0, Color32::from_black_alpha(1));
    }

    // ---- glass ----
    let pts = shapes::squircle(bar, radius, ppp);
    let mut bg = shapes::fill_convex(&pts, Fill::Color(island_bg()), ppp);
    let alpha = if v.blurred { 0.56 } else { 0.90 };
    for x in &mut bg.vertices {
        if x.color.a() > 0 {
            let t = (x.pos - bar.min) / bar.size().max(vec2(1.0, 1.0));
            let c = island_bg_at(t.x, t.y, 0.0).to_opaque();
            // Light falls on the glass from above.
            let sheen = 0.10 * (1.0 - smoothstep(0.0, 0.75, t.y));
            x.color = c.lerp_to_gamma(Color32::WHITE, sheen).gamma_multiply(alpha);
        }
    }
    p.add(Shape::mesh(bg));
    p.add(Shape::mesh(shapes::inner_ring(&pts, 1.0 / ppp, ink(0.20), ppp)));

    // ---- icons ----
    let icon_y = bottom - PAD_BOTTOM;
    let mid_y = bottom - h / 2.0;
    let pos = on_bar;
    let mut hover = None;
    let mut boxes: Vec<(usize, Rect)> = Vec::new();
    for (i, s) in slots.iter().enumerate() {
        let (x, w, k) = spans[i];
        if s.w < 1.0 {
            continue;
        }
        let r = match s.kind {
            Kind::Sep => continue,
            Kind::Gap => {
                let side = size * gap.min(1.0) * 0.96;
                let r = Rect::from_center_size(pos2(shift + x + (w - SPACE) / 2.0, icon_y - size / 2.0), Vec2::splat(side));
                let mut p = p.clone();
                p.set_opacity(gap.min(1.0));
                glass_tile(&p, r, 0.16);
                glyphs::draw(&p, r.center(), r.width() * 0.42, dim(), G::Plus);
                continue;
            }
            _ if s.grows => {
                let side = size * k * (s.w / tile).clamp(0.0, 1.05);
                let c = shift + x + (w - SPACE * k * s.w / tile) / 2.0 + if s.w >= tile * 0.99 { 0.0 } else { w * 0.02 };
                Rect::from_min_max(pos2(c - side / 2.0, icon_y - side), pos2(c + side / 2.0, icon_y))
            }
            _ => Rect::from_min_max(pos2(shift + x, bar.min.y + 6.0), pos2(shift + x + w - 2.0, bar.max.y - 6.0)),
        };
        let hit = match s.kind {
            Kind::Fixed(h, _) => h,
            Kind::App(n) if st.list[n].leaving => continue,
            Kind::App(n) => Hit::App(st.list[n].item.key),
            Kind::Sep | Kind::Gap => continue,
        };
        // The whole height of the bar counts, down to the edge of the screen.
        let area = Rect::from_min_max(pos2(shift + x - 1.0, r.min.y.min(bar.min.y)), pos2(shift + x + w - 1.0, full.max.y + 1.0));
        if pos.is_some_and(|q| area.contains(q)) {
            hover = Some((hit, r));
        }
        out.hits.push((hit, r));
        boxes.push((i, r));
    }
    out.hover = hover.map(|h| h.0);
    if pressed {
        st.press = hover.map(|h| h.0);
    }
    if released {
        let was = st.press.take();
        out.click = hover.map(|h| h.0).filter(|h| was == Some(*h));
    } else if !held {
        st.press = None;
    }

    for (i, s) in slots.iter().enumerate() {
        if matches!(s.kind, Kind::Sep) {
            let x = shift + spans[i].0 + (sep_w - SPACE) / 2.0 - 0.5;
            let c = (size * 0.58).min(h - 20.0);
            p.line_segment([pos2(x, mid_y - c / 2.0), pos2(x, mid_y + c / 2.0)], Stroke::new(1.0, ink(0.20)));
        }
    }
    for (i, r) in boxes {
        match slots[i].kind {
            Kind::Fixed(hit, n) => {
                let hov = hover.is_some_and(|h| h.0 == hit);
                let f = &mut st.fixed[n];
                moving |= feel(f, hov, st.press == Some(hit) && hov, dt);
                let (ho, down) = (f.hover.value, f.down.value);
                let open = v.open == Some(hit);
                if slots[i].grows {
                    let r = Rect::from_center_size(r.center(), r.size() * (1.0 - 0.10 * down));
                    // The plus stays in the background: only its outline until it is pointed at.
                    let r = if hit == Hit::Add { r.shrink(r.width() * 0.09) } else { r };
                    let base = if hit == Hit::Add { 0.05 } else { 0.10 };
                    glass_tile(&p, r, base + 0.05 * ho + 0.06 * down.max(0.0) + if open { 0.08 } else { 0.0 });
                    if hit == Hit::Start {
                        start_mark(&p, r.center(), r.width() * 0.46);
                    } else if hit == Hit::Add {
                        glyphs::draw(&p, r.center(), r.width() * 0.46, if ho > 0.5 || open { fg() } else { dim() }, G::Plus);
                    } else {
                        glyphs::draw(&p, r.center(), r.width() * 0.50, fg(), G::Search);
                    }
                } else if hit == Hit::Desktop {
                    let c = r.center();
                    let hgt = r.height() * lerp(0.42, 0.6, ho);
                    shapes::capsule(&p, Rect::from_center_size(c, vec2(3.0 + ho, hgt)), ink(0.28 + 0.4 * ho));
                } else {
                    let glow = 0.09 * ho + 0.07 * down.max(0.0) + if open { 0.13 } else { 0.0 };
                    if glow > 0.003 {
                        shapes::squircle_fill(&p, r.shrink(1.5 * down.max(0.0)), 10.0 * round_k().min(1.15), Fill::Color(ink(glow)));
                    }
                    let c = r.center();
                    match hit {
                        Hit::Background => glyphs::draw(&p, pos2(c.x, c.y - 1.5 * ho), 17.0 * (1.0 - 0.12 * down), fg(), G::Up),
                        Hit::Lang => {
                            if let Some(g) = &lang {
                                p.galley(pos2((c.x - g.size().x / 2.0).round(), (c.y - g.size().y / 2.0).round()), g.clone(), fg());
                            }
                        }
                        Hit::Status => {
                            let k = 17.0 * (1.0 - 0.12 * down);
                            network(&p, pos2(r.min.x + 17.0, c.y), k, v.net);
                            glyphs::draw(&p, pos2(r.min.x + 43.0, c.y), k, fg(), G::Sliders);
                            if let Some((b, g)) = &batt {
                                battery(&p, pos2(r.min.x + 72.0, c.y), *b);
                                p.galley(pos2(r.min.x + 90.0, c.y - g.size().y / 2.0), g.clone(), dim());
                            }
                        }
                        _ => {
                            if let Some((gs, _)) = &clock {
                                let total: f32 = gs.iter().map(|g| g.size().y).sum::<f32>() - if gs.len() > 1 { 2.0 } else { 0.0 };
                                let mut y = c.y - total / 2.0;
                                for g in gs {
                                    p.galley(pos2((c.x - g.size().x / 2.0).round(), y.round()), g.clone(), fg());
                                    y += g.size().y - 2.0;
                                }
                            }
                        }
                    }
                }
            }
            Kind::App(n) => {
                let sh = &mut st.list[n];
                let hit = Hit::App(sh.item.key);
                let hov = hover.is_some_and(|h| h.0 == hit);
                let f = &mut sh.feel;
                moving |= feel(f, hov, st.press == Some(hit) && hov, dt);
                // Hops while it starts, and a few times when it wants attention.
                if sh.item.launching || (sh.item.urgent && !f.urgent) {
                    f.hop.get_or_insert(now);
                }
                f.urgent = sh.item.urgent;
                const HOP: f64 = 0.62;
                let mut lift = 0.0;
                if let Some(t0) = f.hop {
                    let t = (now - t0) / HOP;
                    let hops = if sh.item.launching { f64::MAX } else { t0_hops(sh.item.urgent) };
                    // Always lands before it stops.
                    if t >= hops || (!sh.item.launching && !sh.item.urgent && t.fract() < 0.06 && t > 0.5) {
                        f.hop = None;
                    } else {
                        let u = t.fract() as f32;
                        lift = 4.0 * u * (1.0 - u) * size * 0.26;
                        moving = true;
                    }
                }
                let k = 1.0 - 0.12 * f.down.value + 0.02 * f.hover.value;
                let side = r.width() * k;
                let c = pos2(r.center().x, r.max.y - r.height() / 2.0 - lift);
                let ir = if (side - size).abs() < 0.3 && lift == 0.0 {
                    // At rest: on whole pixels, so it stays crisp.
                    let min = pos2(((c.x - size / 2.0) * ppp).round() / ppp, ((c.y - size / 2.0) * ppp).round() / ppp);
                    Rect::from_min_size(min, Vec2::splat(size))
                } else {
                    Rect::from_center_size(c, Vec2::splat(side))
                };
                if sh.item.active {
                    shapes::squircle_fill(&p, r.expand(3.5).intersect(bar.shrink(3.0)), 11.0 * round_k().min(1.15), Fill::Color(ink(0.10)));
                }
                let mut ip = p.clone();
                ip.set_opacity(f.here.value.clamp(0.0, 1.0));
                app_icon(&ip, ir, sh.item.icon, side > size * 1.03);
                // Dots: a bar for the active app, one dot (two for several windows) for the rest.
                f.dot.target = if sh.item.windows == 0 { 0.0 } else if sh.item.active { 1.0 } else { 0.5 };
                moving |= f.dot.update(dt, 0.30, 0.9, 0.004);
                let d = f.dot.value;
                if d > 0.02 {
                    let y = bottom - 5.5;
                    let x = r.center().x;
                    let col = if sh.item.urgent { Color32::from_rgb(255, 159, 10) } else if sh.item.active { bright_accent() } else { ink(0.75) };
                    let w = if d <= 0.5 { 4.0 * d * 2.0 } else { lerp(4.0, 15.0, (d - 0.5) * 2.0) };
                    let hgt = 4.0 * (d * 2.0).min(1.0) - 0.6 * ((d - 0.5) * 2.0).clamp(0.0, 1.0);
                    if sh.item.windows > 1 && d <= 0.52 {
                        for o in [-3.5, 3.5] {
                            shapes::circle(&p, pos2(x + o, y), w / 2.0, col);
                        }
                    } else {
                        shapes::capsule(&p, Rect::from_center_size(pos2(x, y), vec2(w, hgt)), col);
                    }
                }
            }
            Kind::Sep | Kind::Gap => {}
        }
    }

    // ---- name above the icon ----
    match (hover, &mut st.tip) {
        (Some((h, _)), Some(t)) if t.0 == h => {}
        (Some((h, _)), t) => *t = Some((h, if st.tip_a.value > 0.2 { now - 1.0 } else { now })),
        (None, t) => {
            if st.tip_a.value < 0.02 {
                *t = None;
            }
        }
    }
    if st.quiet {
        st.tip = None;
        st.tip_a.snap(0.0);
    }
    // The answer to turning the wheel doesn't wait.
    let turned = v.volume.filter(|_| hover.is_some_and(|h| h.0 == Hit::Status));
    let due = st.tip.map_or(f64::INFINITY, |t| if turned.is_some() { now } else { t.1 + 0.32 });
    let pictured = v.previews && hover.is_some_and(|h| matches!(h.0, Hit::App(k) if st.list.iter().any(|s| s.item.key == k && s.item.windows > 0)));
    let want = hover.is_some() && v.drop.is_none() && now >= due && v.open.is_none() && !held && !pictured;
    st.tip_a.target = f32::from(u8::from(want));
    moving |= st.tip_a.update(dt, if want { 0.2 } else { 0.14 }, 1.0, 0.01);
    if let Some((hit, _)) = st.tip
        && st.tip_a.value > 0.01
        && let Some((_, r)) = out.hits.iter().find(|h| h.0 == hit)
    {
        let status = match v.net.text() {
            _ if turned.is_some() => match turned.unwrap_or_default() {
                (n, true) => format!("Volume {n}%  ·  Muted"),
                (n, false) => format!("Volume {n}%"),
            },
            "" => "Quick controls".to_string(),
            t => format!("{t}  ·  Quick controls"),
        };
        let name = match hit {
            Hit::Start => "Start",
            Hit::Search => "Search",
            Hit::Background => "Background apps",
            Hit::Status => status.as_str(),
            Hit::Lang => v.lang.map_or("", |l| l.1),
            Hit::Clock => "Calendar",
            Hit::Desktop => "Show desktop",
            Hit::Add => "Add apps and files",
            Hit::App(k) => st.list.iter().find(|s| s.item.key == k).map_or("", |s| s.item.name.as_str()),
        };
        tip(&p, full, *r, bar.min.y, name, st.tip_a.value, ppp);
    }
    if hover.is_some() && now < due && due.is_finite() {
        out.wake = Some(due - now);
    }
    if clock.is_some() {
        let c = v.clock.until_change(false) + 0.01;
        out.wake = Some(out.wake.map_or(c, |w| w.min(c)));
    }

    st.list.retain(|s| !(s.leaving && s.feel.here.value < 0.02));
    st.was_moving = moving;
    out.animating = moving && !out.hidden;
    out
}

fn t0_hops(urgent: bool) -> f64 {
    if urgent { 3.0 } else { f64::MAX }
}

fn glass_tile(p: &Painter, r: Rect, a: f32) {
    let ppp = p.pixels_per_point();
    let pts = shapes::squircle(r, r.width() * 0.27 * round_k(), ppp);
    p.add(Shape::mesh(shapes::fill_convex(&pts, Fill::Color(ink(a)), ppp)));
    p.add(Shape::mesh(shapes::inner_ring(&pts, 1.0 / ppp, ink(a * 0.9), ppp)));
}

/// Four panes, a neutral mark for the Start menu.
fn start_mark(p: &Painter, c: Pos2, s: f32) {
    let (g, w) = (s * 0.055, s * 0.445);
    for (x, y) in [(-1.0, -1.0), (1.0, -1.0), (-1.0, 1.0), (1.0, 1.0)] {
        let r = Rect::from_center_size(pos2(c.x + x * (g + w / 2.0), c.y + y * (g + w / 2.0)), Vec2::splat(w));
        shapes::squircle_fill(p, r, w * 0.22, Fill::Color(bright_accent()));
    }
}

/// The accent, moved towards the text colour as far as needed to be seen on the glass.
pub fn bright_accent() -> Color32 {
    let (a, f) = (accent(), fg());
    let lum = |c: Color32| (c.r() as f32 * 0.3 + c.g() as f32 * 0.59 + c.b() as f32 * 0.11) / 255.0;
    let gap = (lum(a) - lum(f)).abs();
    a.lerp_to_gamma(f, ((gap - 0.35) / gap.max(0.01)).clamp(0.0, 1.0))
}

pub fn app_icon(p: &Painter, r: Rect, icon: Icon, big: bool) {
    match icon {
        Icon::Image(small, large) => {
            let uv = Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0));
            p.image(if big { large } else { small }, r, uv, Color32::WHITE);
        }
        Icon::RustTm => icons::rusttm_logo(p, r.shrink(r.width() * 0.04)),
        _ => {
            glass_tile(p, r, 0.14);
            let c = r.center();
            match icon {
                Icon::Claude => icons::claude_logo(p, c, r.width() * 0.30, icons::CLAUDE),
                Icon::Web => icons::globe(p, c, r.width() * 0.5, fg()),
                Icon::Shield => icons::shield(p, c, r.width() * 0.66),
                _ => icons::app(p, c, r.width() * 0.5, fg()),
            }
        }
    }
}

/// What the PC is connected with, like the icon in Windows' taskbar. An orange dot: no internet.
fn network(p: &Painter, c: Pos2, size: f32, n: Net) {
    match n.link {
        Link::Unknown => return,
        Link::Cable => glyphs::draw(p, c, size, fg(), G::Ethernet),
        Link::Wifi(level) => glyphs::wifi(p, c, size, level, fg(), ink(0.28)),
        Link::Other => glyphs::draw(p, c, size, fg(), G::Globe),
        Link::Nothing => glyphs::draw(p, c, size, dim(), G::Globe),
    }
    if !n.online {
        shapes::circle(p, pos2(c.x + size * 0.40, c.y + size * 0.36), size * 0.17, Color32::from_rgb(255, 159, 10));
    }
}

fn battery(p: &Painter, c: Pos2, b: Battery) {
    let r = Rect::from_center_size(c, vec2(24.0, 12.0));
    let ppp = p.pixels_per_point();
    let pts = shapes::squircle(r, 4.0, ppp);
    p.add(Shape::mesh(shapes::inner_ring(&pts, 1.2, ink(0.55), ppp)));
    shapes::capsule(p, Rect::from_center_size(pos2(r.max.x + 2.0, c.y), vec2(2.0, 5.0)), ink(0.55));
    let col = if b.charging {
        Color32::from_rgb(48, 209, 88)
    } else if b.percent <= 20 {
        RED
    } else {
        fg()
    };
    let inner = r.shrink(2.4);
    let w = (inner.width() * b.percent.min(100) as f32 / 100.0).max(2.0);
    shapes::squircle_fill(p, Rect::from_min_size(inner.min, vec2(w, inner.height())), 2.0, Fill::Color(col));
}

fn tip(p: &Painter, full: Rect, r: Rect, bar_top: f32, name: &str, a: f32, ppp: f32) {
    if name.is_empty() {
        return;
    }
    let g = line_max(p, name, regular(13.0), fg(), 320.0);
    let w = g.size().x + 22.0;
    let x = (r.center().x - w / 2.0).clamp(full.min.x + 4.0, (full.max.x - w - 4.0).max(full.min.x + 4.0));
    let y = r.min.y.min(bar_top) - 8.0 - TIP_H + (1.0 - a) * 5.0;
    let t = Rect::from_min_size(pos2((x * ppp).round() / ppp, (y * ppp).round() / ppp), vec2(w, TIP_H));
    let mut p = p.clone();
    p.set_opacity(a.clamp(0.0, 1.0));
    let pts = shapes::squircle(t, 10.0 * round_k().min(1.2), ppp);
    p.add(Shape::mesh(shapes::fill_convex(&pts, Fill::Color(raised()), ppp)));
    p.add(Shape::mesh(shapes::inner_ring(&pts, 1.0 / ppp, ink(0.14), ppp)));
    p.galley(pos2(t.min.x + 11.0, t.center().y - g.size().y / 2.0), g, fg());
}

// ---------------- the list above the dock ----------------

pub const LIST_W: f32 = 348.0;
pub const LIST_H: f32 = 468.0;
const ROW: f32 = 46.0;

#[derive(Clone, Debug, PartialEq)]
pub struct Row {
    pub id: u64,
    pub title: String,
    pub sub: String,
    pub tex: Option<TextureId>,
    /// Has a button that ends (or closes) it.
    pub can_end: bool,
    /// Is the window in front.
    pub current: bool,
}

pub struct ListView<'a> {
    /// Background apps have a search box; a window list has the app's name.
    pub heading: Option<&'a str>,
    pub rows: &'a [Row],
    pub query: &'a str,
    pub typing: bool,
    pub selected: usize,
    pub loading: bool,
    /// In the empty search box, and when there is nothing to list.
    pub hint: &'a str,
    pub empty: &'a str,
    /// Text of the button at the bottom, if any.
    pub foot: Option<&'a str>,
    /// Ends need a second click (background apps); closing a window doesn't.
    pub confirm: bool,
    pub blurred: bool,
    pub shown: bool,
    /// Tallest the list may be on this screen.
    pub max_h: f32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ListHit {
    Open(u64),
    End(u64),
    Box,
    Foot,
}

pub struct ListOut {
    pub panel: Rect,
    pub radius: f32,
    pub opacity: f32,
    pub click: Option<ListHit>,
    pub animating: bool,
    pub hidden: bool,
    pub wake: Option<f64>,
    /// The rows on screen: from, how many.
    pub seen: (usize, usize),
}

impl Default for ListOut {
    fn default() -> Self {
        Self { panel: Rect::NOTHING, radius: 0.0, opacity: 0.0, click: None, animating: false, hidden: false, wake: None, seen: (0, 12) }
    }
}

#[derive(Default)]
pub struct ListUi {
    here: Spring,
    height: Option<Spring>,
    scroll: Spring,
    press: Option<ListHit>,
    armed: Option<(u64, f64)>,
    /// Each row's button: how much it is there, and how much it asks "End?".
    ends: std::collections::HashMap<u64, (Spring, Spring)>,
    leaving: Leaving,
    last_selected: usize,
    last: Option<f64>,
    was_moving: bool,
}

impl ListUi {
    pub fn wheel(&mut self, points: f32) {
        self.scroll.target -= points;
    }
}

pub fn list(ui: &mut egui::Ui, st: &mut ListUi, v: &ListView) -> ListOut {
    let mut out = ListOut::default();
    let base = ui.painter().clone();
    let full = ui.max_rect();
    let ppp = base.pixels_per_point();
    let (now, pointer, pressed, released) =
        ui.input(|i| (i.time, i.pointer.hover_pos(), i.pointer.primary_pressed(), i.pointer.primary_released()));
    let dt = st.last.map_or(1.0 / 60.0, |l| (now - l) as f32);
    let dt = if st.was_moving { dt.clamp(0.0, 0.1) } else { dt.clamp(0.0, 1.0 / 60.0) };
    st.last = Some(now);
    let mut moving = begin_frame();
    st.here.target = f32::from(u8::from(v.shown));
    moving |= st.here.update(dt, if v.shown { 0.34 } else { 0.22 }, if v.shown { 0.84 } else { 1.0 }, 0.004);
    let here = st.here.value;
    out.hidden = !v.shown && here < 0.01;
    out.opacity = here.clamp(0.0, 1.0);

    let head = if v.heading.is_some() { 40.0 } else { 58.0 };
    let foot = if v.foot.is_some() { 40.0 } else { 8.0 };
    let want = head + foot + (v.rows.len().max(if v.heading.is_some() { 1 } else { 2 }) as f32 * ROW);
    let want = want.min(v.max_h.min(full.height() - 4.0));
    let hs = st.height.get_or_insert_with(|| Spring::new(want));
    hs.target = want;
    moving |= hs.update(dt, 0.34, 0.92, 0.2);
    let height = hs.value.max(head + foot + 8.0);
    let slide = (1.0 - here) * 14.0;
    let panel = Rect::from_min_max(pos2(full.min.x + 2.0, full.max.y - 2.0 - height + slide), pos2(full.max.x - 2.0, full.max.y - 2.0 + slide));
    let radius = 20.0 * round_k();
    (out.panel, out.radius) = (panel, radius);

    let mut p = base.clone();
    p.set_opacity(out.opacity);
    let pts = shapes::squircle(panel, radius, ppp);
    let mut bg = shapes::fill_convex(&pts, Fill::Color(island_bg()), ppp);
    let alpha = if v.blurred { 0.74 } else { 0.97 };
    for x in &mut bg.vertices {
        if x.color.a() > 0 {
            let t = (x.pos - panel.min) / panel.size().max(vec2(1.0, 1.0));
            x.color = island_bg_at(t.x, t.y, 0.0).to_opaque().gamma_multiply(alpha);
        }
    }
    p.add(Shape::mesh(bg));
    p.add(Shape::mesh(shapes::inner_ring(&pts, 1.0 / ppp, ink(0.18), ppp)));
    let p = p.with_clip_rect(panel.shrink(1.0));
    let ready = v.shown && here > 0.6;
    let pointer = pointer.filter(|q| ready && panel.contains(*q));
    let mut hover: Option<ListHit> = None;

    // ---- search box, or whose windows these are ----
    if let Some(t) = v.heading {
        let g = line_max(&p, t, semibold(14.0), fg(), panel.width() - 40.0);
        p.galley(pos2(panel.min.x + 18.0, panel.min.y + 23.0 - g.size().y / 2.0), g, fg());
    } else {
        let bar = Rect::from_min_size(panel.min + vec2(10.0, 10.0), vec2(panel.width() - 20.0, 40.0));
        shapes::squircle_fill(&p, bar, 13.0 * round_k().min(1.15), Fill::Color(ink(0.10)));
        if v.typing {
            let pts = shapes::squircle(bar, 13.0 * round_k().min(1.15), ppp);
            p.add(Shape::mesh(shapes::inner_ring(&pts, 1.5, bright_accent().gamma_multiply(0.75), ppp)));
        }
        if pointer.is_some_and(|q| bar.contains(q)) {
            hover = Some(ListHit::Box);
        }
        let cy = bar.center().y;
        glyphs::draw(&p, pos2(bar.min.x + 20.0, cy), 17.0, if v.typing { bright_accent() } else { dim() }, G::Search);
        let x = bar.min.x + 38.0;
        let max_w = bar.max.x - x - 14.0;
        let mut caret = x;
        if v.query.is_empty() {
            let g = line_max(&p, v.hint, regular(14.0), faint(), max_w);
            p.galley(pos2(x + 2.0, cy - g.size().y / 2.0), g, fg());
        } else {
            let g = line(&p, v.query, regular(15.0), fg());
            let w = g.size().x;
            let cp = p.with_clip_rect(Rect::from_min_max(pos2(x, bar.min.y), pos2(x + max_w, bar.max.y)).intersect(p.clip_rect()));
            let y = cy - g.size().y / 2.0;
            cp.galley(pos2(x + (max_w - 4.0 - w).min(0.0), y), g, fg());
            caret = x + w.min(max_w - 4.0) + 1.5;
        }
        if v.typing {
            let ph = now.rem_euclid(1.06);
            if ph < 0.53 {
                p.line_segment([pos2(caret, cy - 8.5), pos2(caret, cy + 8.5)], Stroke::new(1.5, bright_accent()));
            }
            out.wake = Some(if ph < 0.53 { 0.53 - ph } else { 1.06 - ph } + 0.005);
        }
    }

    // ---- rows ----
    let area = Rect::from_min_max(pos2(panel.min.x + 8.0, panel.min.y + head), pos2(panel.max.x - 8.0, panel.max.y - foot));
    let over = (v.rows.len() as f32 * ROW - area.height()).max(0.0);
    if st.last_selected != v.selected {
        st.last_selected = v.selected;
        let top = v.selected as f32 * ROW;
        if top < st.scroll.target {
            st.scroll.target = top;
        } else if top + ROW > st.scroll.target + area.height() {
            st.scroll.target = top + ROW - area.height();
        }
    }
    st.scroll.target = st.scroll.target.clamp(0.0, over);
    moving |= st.scroll.update(dt, 0.26, 1.0, 0.2);
    if st.armed.is_some_and(|a| now - a.1 > 3.0) {
        st.armed = None;
    }
    if let Some((_, at)) = st.armed {
        let left = at + 3.01 - now;
        out.wake = Some(out.wake.map_or(left, |w| w.min(left)));
    }
    let list = p.with_clip_rect(area.intersect(p.clip_rect()));
    moving |= st.leaving.update(now, dt, v.rows.iter().map(|r| (r.id, r.title.as_str())));
    if let Some(s) = st.leaving.wake(now) {
        out.wake = Some(out.wake.map_or(s, |w| w.min(s)));
    }
    st.ends.retain(|id, _| v.rows.iter().any(|r| r.id == *id));
    if let Some((k, title, left)) = st.leaving.ghost() {
        let mut gp = list.clone();
        gp.multiply_opacity(0.45 * left);
        let g = line_max(&gp, title, regular(13.5), fg(), area.width() - 60.0);
        let y = area.min.y + (k as f32 + 0.5 * left) * ROW - st.scroll.value;
        gp.galley(pos2(area.min.x + 48.0 + (1.0 - left) * 40.0, y - g.size().y / 2.0), g, fg());
    }
    let rp = &list;
    if v.rows.is_empty() {
        let t = if v.loading {
            "Looking…"
        } else if v.query.trim().is_empty() {
            v.empty
        } else {
            "No app by that name"
        };
        rp.text(area.center(), Align2::CENTER_CENTER, t, regular(13.5), faint());
    }
    let first = (st.scroll.value / ROW).floor().max(0.0) as usize;
    let many = (area.height() / ROW).ceil() as usize + 1;
    out.seen = (first, many);
    for (i, row) in v.rows.iter().enumerate().skip(first).take(many) {
        let y = area.min.y + (i as f32 + st.leaving.below(i)) * ROW - st.scroll.value;
        let r = Rect::from_min_size(pos2(area.min.x, y), vec2(area.width(), ROW));
        let mut rp = list.clone();
        rp.multiply_opacity(st.leaving.opacity(row.id));
        let hov = pointer.is_some_and(|q| r.contains(q) && area.contains(q));
        let armed = st.armed.is_some_and(|a| a.0 == row.id);
        let sel = v.heading.is_none() && v.typing && i == v.selected && !v.query.is_empty();
        let mut end_w = 0.0;
        let live = row.can_end && (hov || armed) && !st.leaving.ending(row.id);
        let (there, asks) = if live || st.ends.contains_key(&row.id) {
            let (a, b) = st.ends.entry(row.id).or_default();
            a.target = f32::from(u8::from(live));
            b.target = f32::from(u8::from(armed));
            moving |= a.update(dt, 0.20, 1.0, 0.01);
            moving |= b.update(dt, 0.32, 0.86, 0.004);
            (a.value.clamp(0.0, 1.0), b.value)
        } else {
            (0.0, 0.0)
        };
        if there == 0.0 && !live {
            st.ends.remove(&row.id);
        }
        if live || there > 0.0 {
            end_w = lerp(30.0, 50.0, asks);
            let b = Rect::from_center_size(pos2(r.max.x - 7.0 - end_w / 2.0, r.center().y), vec2(end_w, 28.0));
            let on = live && pointer.is_some_and(|q| b.contains(q));
            if on {
                hover = Some(ListHit::End(row.id));
            } else if hov {
                hover = Some(ListHit::Open(row.id));
            }
            draw_row_bg(&rp, r, hov, sel);
            // The X turns away while the button grows, reddens and asks.
            let layer = |a: f32| {
                let mut q = rp.clone();
                q.multiply_opacity(a.clamp(0.0, 1.0) * there);
                q
            };
            shapes::squircle_fill(&layer(1.0 - asks), b, 9.0, Fill::Color(ink(if on { 0.20 } else { 0.10 })));
            shapes::squircle_fill(&layer(asks), b, 9.0, Fill::Color(RED));
            let x = 1.0 - smoothstep(0.0, 0.5, asks);
            if x > 0.004 {
                super::icons::close_turned(&layer(x), b.center(), 9.5 * lerp(0.5, 1.0, x), fg(), asks * 1.6);
            }
            let q = smoothstep(0.4, 1.0, asks);
            if q > 0.004 {
                layer(q).with_clip_rect(b.intersect(rp.clip_rect())).text(b.center(), Align2::CENTER_CENTER, "End?", semibold(12.5), Color32::WHITE);
            }
            end_w = (end_w + 8.0) * there;
        } else {
            if hov {
                hover = Some(ListHit::Open(row.id));
            }
            draw_row_bg(&rp, r, hov, sel);
        }
        let c = pos2(r.min.x + 24.0, r.center().y);
        match row.tex {
            Some(t) => {
                let s = 28.0;
                let min = pos2(((c.x - s / 2.0) * ppp).round() / ppp, ((c.y - s / 2.0) * ppp).round() / ppp);
                rp.image(t, Rect::from_min_size(min, Vec2::splat(s)), Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)), Color32::WHITE);
            }
            None => glyphs::draw(&rp, c, 20.0, dim(), G::Window),
        }
        let x = r.min.x + 48.0;
        let w = (r.max.x - x - 12.0 - end_w).max(20.0);
        let title = line_max(&rp, &row.title, if row.current { semibold(13.5) } else { regular(13.5) }, fg(), w);
        if row.sub.is_empty() {
            rp.galley(pos2(x, r.center().y - title.size().y / 2.0), title, fg());
        } else {
            let sub = line_max(&rp, &row.sub, regular(11.5), faint(), w);
            let y = r.center().y - (title.size().y + sub.size().y) / 2.0;
            let th = title.size().y;
            rp.galley(pos2(x, y), title, fg());
            rp.galley(pos2(x, y + th), sub, fg());
        }
    }
    if over > 1.0 {
        let k = area.height() / (area.height() + over);
        let y = area.min.y + 3.0 + (area.height() - 6.0) * (1.0 - k) * (st.scroll.value / over).clamp(0.0, 1.0);
        shapes::capsule(&p, Rect::from_min_size(pos2(panel.max.x - 6.5, y), vec2(3.0, (area.height() - 6.0) * k)), ink(0.25));
    }

    // ---- foot ----
    if let Some(t) = v.foot {
        let y = panel.max.y - foot;
        p.hline((panel.min.x + 14.0)..=(panel.max.x - 14.0), y, Stroke::new(1.0, hairline()));
        let b = Rect::from_min_max(pos2(panel.min.x + 8.0, y + 5.0), pos2(panel.max.x - 8.0, panel.max.y - 6.0));
        let on = pointer.is_some_and(|q| b.contains(q));
        if on {
            hover = Some(ListHit::Foot);
            shapes::squircle_fill(&p, b, 10.0, Fill::Color(ink(0.08)));
        }
        p.text(b.center(), Align2::CENTER_CENTER, t, regular(12.5), if on { fg() } else { dim() });
    }

    if pressed {
        st.press = hover;
    }
    if released {
        let was = st.press.take();
        if let Some(h) = hover.filter(|h| was == Some(*h)) {
            match h {
                ListHit::End(id) if v.confirm && st.armed.is_none_or(|a| a.0 != id) => {
                    st.armed = Some((id, now));
                    moving = true;
                }
                h => {
                    st.armed = None;
                    if let ListHit::End(id) = h {
                        st.leaving.ask(id, now);
                        moving = true;
                    }
                    out.click = Some(h);
                }
            }
        }
    }
    st.was_moving = moving;
    out.animating = moving && !out.hidden;
    out
}

fn draw_row_bg(p: &Painter, r: Rect, hov: bool, sel: bool) {
    if hov || sel {
        shapes::squircle_fill(p, r.shrink2(vec2(0.0, 1.5)), 12.0 * round_k().min(1.15), Fill::Color(ink(if sel { 0.14 } else { 0.08 })));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn icons_shrink_to_fit() {
        assert_eq!(fit(46.0, 10, 200.0, 2560.0), (46.0, 43));
        let (s, n) = fit(46.0, 24, 230.0, 1366.0);
        assert!((SMALLEST..46.0).contains(&s) && n >= 24, "{s} {n}");
        let (s, n) = fit(46.0, 90, 230.0, 1366.0);
        assert!(s == SMALLEST && n < 90 && n as f32 * (s + SPACE) <= 1366.0 - 230.0, "{s} {n}");
    }

    #[test]
    fn closed_apps_leave_from_their_place() {
        let it = |k: u64| Item { key: k, name: String::new(), icon: Icon::Generic, windows: 1, active: false, urgent: false, launching: false };
        let mut l = Vec::new();
        merge(&mut l, &[it(1), it(2), it(3)], false);
        merge(&mut l, &[it(1), it(3), it(4)], true);
        let got: Vec<_> = l.iter().map(|s| (s.item.key, s.leaving)).collect();
        assert_eq!(got, [(1, false), (2, true), (3, false), (4, false)]);
        // Back again before it had left.
        merge(&mut l, &[it(1), it(2), it(3), it(4)], true);
        assert!(l.len() == 4 && l.iter().all(|s| !s.leaving));
    }
}
