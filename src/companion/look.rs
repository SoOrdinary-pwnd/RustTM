//! Shared look of the island and the mini monitor: colours, fonts, text helpers.

use std::sync::Arc;

use egui::text::{LayoutJob, TextFormat, TextWrapping};
use egui::{Color32, FontFamily, FontId, Galley, Painter};

use super::text::visual_runs;

/// The island / mini monitor colours, taken from the main app's theme (see
/// `Settings::island_theme`). Light themes give a light frosted island with dark text.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Theme {
    pub light: bool,
    /// Glass tint behind everything.
    pub bg: [u8; 3],
    /// Background at the corners (TL, TR, BL, BR), like the main window's.
    pub grad: [[u8; 3]; 4],
    /// Glass opacity (0..1).
    pub alpha: f32,
    pub text: [u8; 3],
    pub accent: [u8; 3],
    /// The main app's corner roundness (0..14 px, 8 = Windows 11).
    pub round: f32,
}

impl Default for Theme {
    /// Apple black, white text, Graphite's blue accent.
    fn default() -> Self {
        Self { light: false, bg: [6, 6, 8], grad: [[6, 6, 8]; 4], alpha: 0.955, text: [244, 244, 247], accent: [96, 205, 255], round: 8.0 }
    }
}

/// Theme as floats, so two themes can be blended while cross-fading.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Fx {
    light: f32,
    bg: [f32; 3],
    grad: [[f32; 3]; 4],
    alpha: f32,
    text: [f32; 3],
    accent: [f32; 3],
    round: f32,
}

impl From<Theme> for Fx {
    fn from(t: Theme) -> Self {
        let f = |c: [u8; 3]| c.map(|x| x as f32);
        Fx {
            light: if t.light { 1.0 } else { 0.0 },
            bg: f(t.bg),
            grad: t.grad.map(f),
            alpha: t.alpha.clamp(0.0, 1.0),
            text: f(t.text),
            accent: f(t.accent),
            round: t.round.clamp(0.0, 14.0),
        }
    }
}

impl Fx {
    fn lerp(a: Fx, b: Fx, t: f32) -> Fx {
        let l = |x: f32, y: f32| x + (y - x) * t;
        let l3 = |x: [f32; 3], y: [f32; 3]| [l(x[0], y[0]), l(x[1], y[1]), l(x[2], y[2])];
        Fx {
            light: l(a.light, b.light),
            bg: l3(a.bg, b.bg),
            grad: [0, 1, 2, 3].map(|i| l3(a.grad[i], b.grad[i])),
            alpha: l(a.alpha, b.alpha),
            text: l3(a.text, b.text),
            accent: l3(a.accent, b.accent),
            round: l(a.round, b.round),
        }
    }
}

/// Cross-fade length when the theme changes.
const FADE: f32 = 0.3;

struct Fade {
    from: Fx,
    to: Fx,
    start: Option<std::time::Instant>,
    cur: Fx,
    theme: Theme,
}

thread_local! {
    static FADE_STATE: std::cell::RefCell<Fade> = std::cell::RefCell::new({
        let d = Fx::from(Theme::default());
        Fade { from: d, to: d, start: None, cur: d, theme: Theme::default() }
    });
}

/// Switch to `t`; `animate` cross-fades from the current colours (~300 ms). Returns true
/// when anything changed.
pub fn set_theme(t: Theme, animate: bool) -> bool {
    FADE_STATE.with(|s| {
        let mut s = s.borrow_mut();
        if s.theme == t {
            return false;
        }
        s.theme = t;
        let to = Fx::from(t);
        if animate {
            s.from = s.cur;
            s.start = Some(std::time::Instant::now());
        } else {
            s.from = to;
            s.start = None;
            s.cur = to;
        }
        s.to = to;
        true
    })
}

/// Called at the start of every frame: advances the cross-fade. True while still fading
/// (the caller keeps drawing frames until it is done; nothing repaints otherwise).
pub fn begin_frame() -> bool {
    FADE_STATE.with(|s| {
        let mut s = s.borrow_mut();
        let Some(t0) = s.start else { return false };
        let k = (t0.elapsed().as_secs_f32() / FADE).clamp(0.0, 1.0);
        let e = k * k * (3.0 - 2.0 * k);
        s.cur = Fx::lerp(s.from, s.to, e);
        if k >= 1.0 {
            s.start = None;
            s.cur = s.to;
            return false;
        }
        true
    })
}

/// Is a cross-fade running?
pub fn fading() -> bool {
    FADE_STATE.with(|s| s.borrow().start.is_some())
}

fn cur() -> Fx {
    FADE_STATE.with(|s| s.borrow().cur)
}

fn c8(x: f32) -> u8 {
    x.round().clamp(0.0, 255.0) as u8
}

fn col(c: [f32; 3], a: f32) -> Color32 {
    Color32::from_rgba_unmultiplied(c8(c[0]), c8(c[1]), c8(c[2]), c8(a.clamp(0.0, 1.0) * 255.0))
}

fn mix3(a: [f32; 3], b: [f32; 3], t: f32) -> [f32; 3] {
    [a[0] + (b[0] - a[0]) * t, a[1] + (b[1] - a[1]) * t, a[2] + (b[2] - a[2]) * t]
}

/// Blend of two colours by how light the island is (`a` on dark, `b` on light).
pub fn by_light(dark: [u8; 3], light: [u8; 3]) -> Color32 {
    let f = |c: [u8; 3]| c.map(|x| x as f32);
    col(mix3(f(dark), f(light), cur().light), 1.0)
}

/// Main text colour (opaque).
pub fn fg() -> Color32 {
    col(cur().text, 1.0)
}

/// Text colour at `a` opacity: secondary text, hover fills, tracks and hairlines.
pub fn ink(a: f32) -> Color32 {
    let c = cur();
    // Dark ink on a light island needs a little more weight to read the same.
    col(c.text, a * (1.0 + 0.18 * c.light))
}

pub fn dim() -> Color32 {
    ink(0.80)
}

pub fn faint() -> Color32 {
    ink(0.62)
}

pub fn accent() -> Color32 {
    col(cur().accent, 1.0)
}

/// Accent at `a` opacity.
pub fn accent_a(a: f32) -> Color32 {
    col(cur().accent, a)
}

/// Glass background of the mini monitor (a touch lighter than the island).
pub fn glass(alpha: f32) -> Color32 {
    let c = cur();
    let bg = mix3(c.bg, c.text, 0.035);
    col(bg, alpha.min(c.alpha * 0.92 + 0.04))
}

/// The island: the theme's glass tint (Apple black by default), very slightly see-through.
pub fn island_bg() -> Color32 {
    let c = cur();
    col(c.bg, c.alpha)
}

/// Island glass colour at (`u`, `v`) of its rect (0..1): the main window's gradient.
/// `open` (0..1): the open card is less see-through, so its text stays readable over anything.
pub fn island_bg_at(u: f32, v: f32, open: f32) -> Color32 {
    let c = cur();
    let (u, v) = (u.clamp(0.0, 1.0), v.clamp(0.0, 1.0));
    let top = mix3(c.grad[0], c.grad[1], u);
    let bottom = mix3(c.grad[2], c.grad[3], u);
    let alpha = c.alpha + (c.alpha.max(0.95) - c.alpha) * open.clamp(0.0, 1.0);
    col(mix3(top, bottom, v), alpha)
}

pub fn hairline() -> Color32 {
    ink(0.09)
}

/// Raised capsule on the island (hover hints).
pub fn raised() -> Color32 {
    let c = cur();
    let dark = mix3(c.bg, c.text, 0.2);
    col(mix3(dark, [255.0, 255.0, 255.0], c.light), 1.0)
}

/// Corner radius scale from the main app's corner roundness (1.0 at the default 8 px).
pub fn round_k() -> f32 {
    (0.4 + 0.6 * cur().round / 8.0).clamp(0.4, 1.3)
}

fn rgb_to_hsl(c: [f32; 3]) -> (f32, f32, f32) {
    let [r, g, b] = c.map(|x| x / 255.0);
    let (mx, mn) = (r.max(g).max(b), r.min(g).min(b));
    let l = (mx + mn) / 2.0;
    if mx - mn < 1e-5 {
        return (0.0, 0.0, l);
    }
    let d = mx - mn;
    let s = if l > 0.5 { d / (2.0 - mx - mn) } else { d / (mx + mn) };
    let h = if mx == r {
        (g - b) / d + if g < b { 6.0 } else { 0.0 }
    } else if mx == g {
        (b - r) / d + 2.0
    } else {
        (r - g) / d + 4.0
    };
    (h * 60.0, s, l)
}

fn hsl_to_rgb(h: f32, s: f32, l: f32) -> [f32; 3] {
    let c = (1.0 - (2.0 * l - 1.0).abs()) * s;
    let hp = h.rem_euclid(360.0) / 60.0;
    let x = c * (1.0 - (hp % 2.0 - 1.0).abs());
    let (r, g, b) = match hp as u32 {
        0 => (c, x, 0.0),
        1 => (x, c, 0.0),
        2 => (0.0, c, x),
        3 => (0.0, x, c),
        4 => (x, 0.0, c),
        _ => (c, 0.0, x),
    };
    let m = l - c / 2.0;
    [(r + m) * 255.0, (g + m) * 255.0, (b + m) * 255.0]
}

/// The accent turned by `deg` on the colour wheel, readable on the island.
fn stat_colour(deg: f32) -> Color32 {
    let c = cur();
    let (h, s, l) = rgb_to_hsl(c.accent);
    let s = s.max(0.6);
    // Bright on a dark island, deeper on a light one.
    let l = l.clamp(0.55, 0.7) + (0.42 - l.clamp(0.55, 0.7)) * c.light;
    col(hsl_to_rgb(h + deg, s, l), 1.0)
}

/// Stat colours (dots, graphs): CPU in the accent, GPU and RAM a third of the wheel away.
pub fn cpu() -> Color32 {
    stat_colour(0.0)
}

pub fn gpu() -> Color32 {
    stat_colour(65.0)
}

pub fn ram() -> Color32 {
    stat_colour(-45.0)
}

/// Destructive actions (Shut down / Restart), Apple's system red.
pub const RED: Color32 = Color32::from_rgb(255, 69, 58);

pub fn regular(size: f32) -> FontId {
    FontId::new(size, FontFamily::Proportional)
}

/// Segoe UI Semibold (falls back to the regular face when missing).
pub fn semibold(size: f32) -> FontId {
    FontId::new(size, FontFamily::Name(SEMIBOLD.into()))
}

pub const SEMIBOLD: &str = "semibold";
pub const DISPLAY: &str = "display";

/// Large numbers (clock, temperature): Segoe UI Variable Display Semibold when available.
pub fn display(size: f32) -> FontId {
    FontId::new(size, FontFamily::Name(DISPLAY.into()))
}


/// Append `text` to `job`, one section per direction run in visual order (see [`visual_runs`]).
fn append_bidi(job: &mut LayoutJob, text: &str, fmt: TextFormat) {
    match visual_runs(text) {
        None => job.append(text, 0.0, fmt),
        Some(runs) => {
            // A (tiny, invisible) leading space stops `append` from merging the runs back into
            // one section: each run must be shaped on its own.
            for r in runs {
                job.append(&r, 1e-4, fmt.clone());
            }
        }
    }
}

fn single_line_job(max_w: f32, elide: bool) -> LayoutJob {
    LayoutJob {
        wrap: TextWrapping {
            max_width: max_w.max(1.0),
            max_rows: 1,
            break_anywhere: true,
            overflow_character: elide.then_some('…'),
        },
        break_on_newline: false,
        ..Default::default()
    }
}

/// Single line, no wrapping.
pub fn line(p: &Painter, text: &str, font: FontId, color: Color32) -> Arc<Galley> {
    let mut job = single_line_job(f32::INFINITY, false);
    append_bidi(&mut job, text, TextFormat::simple(font, color));
    p.layout_job(job)
}

/// Single line, cut with "…" at `max_w`.
pub fn line_max(p: &Painter, text: &str, font: FontId, color: Color32, max_w: f32) -> Arc<Galley> {
    let mut job = single_line_job(max_w, true);
    append_bidi(&mut job, text, TextFormat::simple(font, color));
    p.layout_job(job)
}

/// Two-part line ("Title · Artist") with different styles.
pub fn two_part(p: &Painter, a: &str, fa: FontId, ca: Color32, b: &str, fb: FontId, cb: Color32) -> Arc<Galley> {
    let mut job = single_line_job(f32::INFINITY, false);
    append_bidi(&mut job, a, TextFormat::simple(fa, ca));
    if !b.is_empty() {
        job.append("  ·  ", 0.0, TextFormat::simple(fb.clone(), cb));
        append_bidi(&mut job, b, TextFormat::simple(fb, cb));
    }
    p.layout_job(job)
}

pub fn pct(v: f32) -> String {
    format!("{:.0}%", v.clamp(0.0, 100.0))
}

pub fn temp(c: f32, fahrenheit: bool) -> String {
    if fahrenheit { format!("{:.0}°", c * 9.0 / 5.0 + 32.0) } else { format!("{c:.0}°") }
}

