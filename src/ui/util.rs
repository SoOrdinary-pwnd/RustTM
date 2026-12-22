//! Formatting, colors, history rings, animation helpers and the chart widget.

use std::collections::VecDeque;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, Ordering};

use egui::epaint::{Mesh, PathStroke};
use egui::{
    Align2, Color32, FontFamily, FontId, Painter, Pos2, Rect, Response, RichText, Sense, Shape, Stroke, StrokeKind,
    TextStyle, Ui, Vec2, pos2, vec2,
};

pub const HISTORY: usize = 60;

// ---------- formatting ----------

pub fn bytes(b: u64) -> String {
    const U: [&str; 5] = ["B", "KB", "MB", "GB", "TB"];
    let mut v = b as f64;
    let mut i = 0;
    while v >= 1024.0 && i < U.len() - 1 {
        v /= 1024.0;
        i += 1;
    }
    if i == 0 { format!("{b} B") } else if v >= 100.0 { format!("{v:.0} {}", U[i]) } else { format!("{v:.1} {}", U[i]) }
}

pub fn rate(bps: u64) -> String {
    if bps == 0 { "0 KB/s".into() } else { format!("{}/s", bytes(bps)) }
}

/// Thousands separators: 12345.6 -> "12,345.6".
fn thousands(v: f64, decimals: usize) -> String {
    let s = format!("{v:.decimals$}");
    let (int, frac) = s.split_once('.').map(|(a, b)| (a.to_string(), Some(b.to_string()))).unwrap_or((s.clone(), None));
    let mut out = String::new();
    for (i, c) in int.chars().enumerate() {
        if i > 0 && (int.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(c);
    }
    if let Some(f) = frac {
        out.push('.');
        out.push_str(&f);
    }
    out
}

/// Task Manager's memory column: always MB, one decimal.
pub fn mem_mb(b: u64) -> String {
    format!("{} MB", thousands(b as f64 / (1024.0 * 1024.0), 1))
}

/// Task Manager's disk column: MB/s, one decimal.
pub fn disk_mbs(bps: u64) -> String {
    let mb = bps as f64 / (1024.0 * 1024.0);
    if bps == 0 {
        "0 MB/s".into()
    } else if mb < 0.1 {
        "0.1 MB/s".into()
    } else {
        format!("{} MB/s", thousands(mb, 1))
    }
}

pub fn pct(v: f32) -> String {
    if v < 0.05 { "0%".into() } else { format!("{v:.1}%") }
}

pub fn bits_rate(bps: u64) -> String {
    let bits = bps as f64 * 8.0;
    if bits >= 1e9 {
        format!("{:.1} Gbps", bits / 1e9)
    } else if bits >= 1e6 {
        format!("{:.1} Mbps", bits / 1e6)
    } else {
        format!("{:.0} Kbps", bits / 1e3)
    }
}

pub fn duration(s: u64) -> String {
    let d = s / 86400;
    let h = (s % 86400) / 3600;
    let m = (s % 3600) / 60;
    let sec = s % 60;
    if d > 0 { format!("{d}:{h:02}:{m:02}:{sec:02}") } else { format!("{h}:{m:02}:{sec:02}") }
}

// ---------- animation ----------
//
// Animations (chart glide, flowing rainbows, animated backgrounds) only run while
// the window is in front and the user is around; otherwise RustTM repaints once per
// data sample. `RustTm::ui` sets the gate each frame and reads `take_anim` at the end.

static SMOOTH: AtomicBool = AtomicBool::new(true);
static ACTIVE: AtomicBool = AtomicBool::new(true);
static WANT_ANIM: AtomicBool = AtomicBool::new(false);

/// Mirrors `settings.smooth_animations` (set once per frame).
pub fn set_smooth(on: bool) {
    SMOOTH.store(on, Ordering::Relaxed);
}

/// Window focused, visible and recently used (set once per frame).
pub fn set_active(on: bool) {
    ACTIVE.store(on, Ordering::Relaxed);
}

/// May anything animate right now? (smooth animations on, window active)
pub fn smooth() -> bool {
    SMOOTH.load(Ordering::Relaxed) && ACTIVE.load(Ordering::Relaxed)
}

/// Something animated is on screen this frame: keep repainting (at most ~30 fps).
pub fn want_anim() {
    WANT_ANIM.store(true, Ordering::Relaxed);
}

/// Read and clear the "animate" flag (end of frame).
pub fn take_anim() -> bool {
    WANT_ANIM.swap(false, Ordering::Relaxed)
}

pub fn ease_out_cubic(t: f32) -> f32 {
    let t = t.clamp(0.0, 1.0);
    1.0 - (1.0 - t).powi(3)
}

pub fn lerp(a: f32, b: f32, t: f32) -> f32 {
    a + (b - a) * t
}

/// Time for rainbow effects: flows while animations may run, otherwise it stands
/// still (the rainbow stays visible, it just doesn't move).
pub fn rainbow_time(ui: &Ui) -> f32 {
    static FROZEN: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
    if smooth() {
        want_anim();
        let t = (ui.input(|i| i.time) % 3600.0) as f32;
        FROZEN.store(t.to_bits(), Ordering::Relaxed);
        t
    } else {
        // Keep the last position, so the colours don't jump when the window loses focus.
        f32::from_bits(FROZEN.load(Ordering::Relaxed))
    }
}

/// `Some(rainbow time)` when `on`.
pub fn rainbow_time_if(ui: &Ui, on: bool) -> Option<f32> {
    on.then(|| rainbow_time(ui))
}

// ---------- colors ----------

/// Soft Task-Manager heat: warm amber -> orange -> red, strength t in 0..1.
pub fn heat(t: f32, dark: bool) -> Option<Color32> {
    let t = t.clamp(0.0, 1.0);
    if t < 0.02 {
        return None;
    }
    // (rgb, alpha) stops
    let stops: [((f32, f32, f32), f32); 3] = if dark {
        [((255.0, 200.0, 70.0), 0.10), ((255.0, 158.0, 40.0), 0.30), ((240.0, 76.0, 52.0), 0.52)]
    } else {
        [((255.0, 232.0, 150.0), 0.45), ((255.0, 196.0, 90.0), 0.70), ((244.0, 108.0, 72.0), 0.85)]
    };
    let (a, b, k) = if t < 0.5 { (stops[0], stops[1], t * 2.0) } else { (stops[1], stops[2], (t - 0.5) * 2.0) };
    let l = |x: f32, y: f32| x + (y - x) * k;
    let (r, g, bl) = (l(a.0.0, b.0.0), l(a.0.1, b.0.1), l(a.0.2, b.0.2));
    let alpha = l(a.1, b.1);
    Some(Color32::from_rgba_unmultiplied(r as u8, g as u8, bl as u8, (alpha * 255.0) as u8))
}

/// Flowing rainbow: hue depends on position `u` (0..1 across the shape) and time.
pub fn rainbow(time: f32, u: f32) -> Color32 {
    let h = (u * 0.9 - time * 0.22).rem_euclid(1.0);
    egui::ecolor::Hsva::new(h, 0.78, 1.0, 1.0).into()
}

pub fn rainbow_alpha(time: f32, u: f32, alpha: f32) -> Color32 {
    let c = rainbow(time, u);
    Color32::from_rgba_unmultiplied(c.r(), c.g(), c.b(), (alpha.clamp(0.0, 1.0) * 255.0) as u8)
}

/// Fill a rect with a horizontal flowing rainbow gradient.
pub fn paint_rainbow_rect(painter: &Painter, rect: Rect, time: f32, alpha: f32) {
    let n = ((rect.width() / 12.0).ceil() as usize).clamp(2, 64);
    let mut mesh = Mesh::default();
    for i in 0..=n {
        let u = i as f32 / n as f32;
        let x = rect.left() + rect.width() * u;
        // Hue spread is relative to a fixed width so wide and narrow cells flow alike.
        let c = rainbow_alpha(time, x / 260.0, alpha);
        mesh.colored_vertex(pos2(x, rect.top()), c);
        mesh.colored_vertex(pos2(x, rect.bottom()), c);
        if i > 0 {
            let k = (i * 2) as u32;
            mesh.add_triangle(k - 2, k - 1, k);
            mesh.add_triangle(k - 1, k + 1, k);
        }
    }
    painter.add(Shape::mesh(mesh));
}

fn rounded_rect_path(rect: Rect, r: f32) -> Vec<Pos2> {
    let r = r.min(rect.width() / 2.0).min(rect.height() / 2.0);
    let mut pts = Vec::with_capacity(40);
    let corners = [
        (pos2(rect.right() - r, rect.top() + r), -90.0f32),
        (pos2(rect.right() - r, rect.bottom() - r), 0.0),
        (pos2(rect.left() + r, rect.bottom() - r), 90.0),
        (pos2(rect.left() + r, rect.top() + r), 180.0),
    ];
    for (c, start) in corners {
        for k in 0..=6 {
            let a = (start + 90.0 * k as f32 / 6.0).to_radians();
            pts.push(c + vec2(a.cos(), a.sin()) * r);
        }
    }
    pts
}

/// Rainbow outline around a rounded rect.
pub fn rainbow_border(painter: &Painter, rect: Rect, radius: f32, width: f32, time: f32) {
    let left = rect.left();
    let w = rect.width().max(1.0);
    let stroke = PathStroke::new_uv(width, move |_, p| rainbow(time, (p.x - left) / w * 0.8));
    painter.add(Shape::closed_line(rounded_rect_path(rect.shrink(width * 0.5), radius), stroke));
}

/// Text with a soft dark shadow (readable on rainbow / heat backgrounds).
pub fn shadow_text(painter: &Painter, pos: Pos2, align: Align2, text: &str, font: FontId, color: Color32) {
    painter.text(pos + vec2(0.0, 1.0), align, text, font.clone(), Color32::from_black_alpha(170));
    painter.text(pos, align, text, font, color);
}

pub const CPU_COLOR: Color32 = Color32::from_rgb(41, 151, 227);
pub const MEM_COLOR: Color32 = Color32::from_rgb(172, 92, 230);
pub const DISK_COLOR: Color32 = Color32::from_rgb(98, 186, 70);
pub const DISK2_COLOR: Color32 = Color32::from_rgb(170, 220, 120);
pub const NET_COLOR: Color32 = Color32::from_rgb(232, 140, 48);
pub const NET2_COLOR: Color32 = Color32::from_rgb(250, 200, 120);
pub const GPU_COLOR: Color32 = Color32::from_rgb(240, 96, 80);
pub const GPU2_COLOR: Color32 = Color32::from_rgb(250, 170, 120);

// ---------- history ----------

#[derive(Clone, Default)]
pub struct Ring(pub VecDeque<f32>);

impl Ring {
    pub fn push(&mut self, v: f32) {
        if self.0.len() >= HISTORY {
            self.0.pop_front();
        }
        self.0.push_back(v);
    }
    pub fn last(&self) -> f32 {
        self.0.back().copied().unwrap_or(0.0)
    }
    /// Value eased between the previous and the latest sample (e = 0..1).
    pub fn eased(&self, e: f32) -> f32 {
        let n = self.0.len();
        if n < 2 {
            return self.last();
        }
        lerp(self.0[n - 2], self.0[n - 1], e)
    }
    pub fn max(&self) -> f32 {
        self.0.iter().copied().fold(0.0, f32::max)
    }
}

/// Round up to a "nice" chart scale (1, 2, 5 × 10^n).
pub fn nice_max(v: f32) -> f32 {
    if v <= 0.0 {
        return 1.0;
    }
    let p = 10f32.powf(v.log10().floor());
    for m in [1.0, 2.0, 5.0, 10.0] {
        if v <= m * p {
            return m * p;
        }
    }
    10.0 * p
}

// ---------- chart ----------

#[derive(Clone, Copy)]
pub struct ChartStyle {
    pub max: f32,
    pub grid: bool,
    /// Glide progress 0..1 (1 = settled on the newest sample).
    pub glide: f32,
    /// Number of samples pushed so far (moves the vertical grid with the data).
    pub tick: u64,
    /// Rainbow time when the chart should flow as a rainbow.
    pub rainbow: Option<f32>,
    pub line_width: f32,
}

impl ChartStyle {
    pub fn new(max: f32) -> Self {
        Self { max, grid: false, glide: 1.0, tick: 0, rainbow: None, line_width: 1.5 }
    }
    pub fn grid(mut self, g: bool) -> Self {
        self.grid = g;
        self
    }
    pub fn glide(mut self, glide: f32, tick: u64) -> Self {
        self.glide = glide;
        self.tick = tick;
        self
    }
    pub fn rainbow(mut self, r: Option<f32>) -> Self {
        self.rainbow = r;
        self
    }
    pub fn line(mut self, w: f32) -> Self {
        self.line_width = w;
        self
    }
}

/// Live chart of history rings. The first series is filled. Scrolls smoothly
/// between samples when `glide` animates from 0 to 1.
pub fn chart(ui: &mut Ui, size: Vec2, series: &[(&Ring, Color32)], st: &ChartStyle) -> egui::Response {
    let (rect, resp) = ui.allocate_exact_size(size, Sense::click());
    if !ui.is_rect_visible(rect) {
        return resp;
    }
    if st.glide < 1.0 {
        // Only charts that are actually on screen keep the window repainting.
        want_anim();
    }
    let step = rect.width() / (HISTORY - 1) as f32;
    let shift = (1.0 - st.glide.clamp(0.0, 1.0)) * step;
    let max = st.max.max(1e-6);
    let pts: Vec<(Vec<Pos2>, Color32)> = series
        .iter()
        .map(|(ring, color)| {
            let n = ring.0.len();
            let v = ring
                .0
                .iter()
                .enumerate()
                .map(|(i, v)| {
                    let x = rect.right() - (n - 1 - i) as f32 * step + shift;
                    pos2(x, rect.bottom() - (v / max).clamp(0.0, 1.0) * rect.height())
                })
                .collect();
            (v, *color)
        })
        .collect();
    let grid_x: Vec<f32> = if st.grid {
        let mut xs = Vec::new();
        let first = st.tick.saturating_sub(HISTORY as u64 + 1);
        for g in first..=st.tick + 1 {
            if g % 6 == 0 {
                xs.push(rect.right() - (st.tick as f32 - g as f32) * step + shift);
            }
        }
        xs
    } else {
        Vec::new()
    };
    paint_chart(ui, rect, &pts, &grid_x, st);
    resp
}

/// Static chart of plain values spread over the full width (history view).
pub fn chart_values(ui: &mut Ui, size: Vec2, series: &[(&[f32], Color32)], st: &ChartStyle) -> egui::Response {
    let (rect, resp) = ui.allocate_exact_size(size, Sense::click());
    if !ui.is_rect_visible(rect) {
        return resp;
    }
    let max = st.max.max(1e-6);
    let pts: Vec<(Vec<Pos2>, Color32)> = series
        .iter()
        .map(|(vals, color)| {
            let n = vals.len().max(2);
            let step = rect.width() / (n - 1) as f32;
            let v = vals
                .iter()
                .enumerate()
                .map(|(i, v)| pos2(rect.left() + i as f32 * step, rect.bottom() - (v / max).clamp(0.0, 1.0) * rect.height()))
                .collect();
            (v, *color)
        })
        .collect();
    let grid_x: Vec<f32> = if st.grid { (1..12).map(|i| rect.left() + rect.width() * i as f32 / 12.0).collect() } else { Vec::new() };
    paint_chart(ui, rect, &pts, &grid_x, st);
    resp
}

fn paint_chart(ui: &Ui, rect: Rect, series: &[(Vec<Pos2>, Color32)], grid_x: &[f32], st: &ChartStyle) {
    let painter = ui.painter_at(rect);
    let base = series.first().map(|s| s.1).unwrap_or(CPU_COLOR);
    let dark = ui.visuals().dark_mode;
    let bg = if dark { Color32::from_black_alpha(70) } else { Color32::from_white_alpha(200) };
    painter.rect_filled(rect, 4.0, bg);

    let grid_col = Color32::from_rgba_unmultiplied(base.r(), base.g(), base.b(), if dark { 26 } else { 34 });
    if st.grid {
        for i in 1..4 {
            let y = (rect.top() + rect.height() * i as f32 / 4.0).round() + 0.5;
            painter.hline(rect.x_range(), y, Stroke::new(1.0, grid_col));
        }
        for &x in grid_x {
            if x > rect.left() + 1.0 && x < rect.right() - 1.0 {
                painter.vline(x, rect.y_range(), Stroke::new(1.0, grid_col));
            }
        }
    }

    for (si, (raw, color)) in series.iter().enumerate() {
        if raw.len() < 2 {
            continue;
        }
        let step = (raw[1].x - raw[0].x).abs();
        let sub = ((step / 4.0).round() as usize).clamp(1, 8);
        let pts = smooth_points(raw, sub, rect);
        if si == 0 {
            fill_area(&painter, rect, &pts, *color, dark, st.rainbow);
        }
        let stroke = match st.rainbow {
            Some(t) => {
                let left = rect.left();
                let w = rect.width().max(1.0);
                PathStroke::new_uv(st.line_width + 0.5, move |_, p| rainbow(t, (p.x - left) / w))
            }
            None => PathStroke::new(st.line_width, *color),
        };
        painter.add(Shape::line(pts, stroke));
    }
    let border = match st.rainbow {
        Some(_) => None,
        None => Some(Stroke::new(1.0, base.gamma_multiply(if dark { 0.55 } else { 0.7 }))),
    };
    if let Some(b) = border {
        painter.rect_stroke(rect, 4.0, b, StrokeKind::Inside);
    } else if let Some(t) = st.rainbow {
        rainbow_border(&painter, rect, 4.0, 1.5, t);
    }
}

/// Single-mesh gradient fill under the line (no seams between quads).
fn fill_area(painter: &Painter, rect: Rect, pts: &[Pos2], color: Color32, dark: bool, rainbow_t: Option<f32>) {
    let (a_top, a_bot) = if dark { (0.34, 0.04) } else { (0.28, 0.03) };
    let mut mesh = Mesh::default();
    mesh.reserve_vertices(pts.len() * 2);
    mesh.reserve_triangles(pts.len() * 2);
    for (i, p) in pts.iter().enumerate() {
        let (top, bot) = match rainbow_t {
            Some(t) => {
                let u = (p.x - rect.left()) / rect.width().max(1.0);
                (rainbow_alpha(t, u, a_top + 0.06), rainbow_alpha(t, u, a_bot))
            }
            None => (
                Color32::from_rgba_unmultiplied(color.r(), color.g(), color.b(), (a_top * 255.0) as u8),
                Color32::from_rgba_unmultiplied(color.r(), color.g(), color.b(), (a_bot * 255.0) as u8),
            ),
        };
        mesh.colored_vertex(*p, top);
        mesh.colored_vertex(pos2(p.x, rect.bottom()), bot);
        if i > 0 {
            let k = (i * 2) as u32;
            mesh.add_triangle(k - 2, k - 1, k);
            mesh.add_triangle(k - 1, k + 1, k);
        }
    }
    painter.add(Shape::mesh(mesh));
}

/// Monotone cubic (Fritsch–Carlson) resampling: smooth, never overshoots.
fn smooth_points(p: &[Pos2], sub: usize, rect: Rect) -> Vec<Pos2> {
    let n = p.len();
    if sub <= 1 || n < 3 {
        return p.to_vec();
    }
    let d: Vec<f32> = (0..n - 1)
        .map(|i| {
            let dx = (p[i + 1].x - p[i].x).max(1e-3);
            (p[i + 1].y - p[i].y) / dx
        })
        .collect();
    let mut m = vec![0.0f32; n];
    m[0] = d[0];
    m[n - 1] = d[n - 2];
    for i in 1..n - 1 {
        m[i] = if d[i - 1] * d[i] <= 0.0 { 0.0 } else { (d[i - 1] + d[i]) * 0.5 };
    }
    for i in 0..n - 1 {
        if d[i].abs() < 1e-6 {
            m[i] = 0.0;
            m[i + 1] = 0.0;
            continue;
        }
        let a = m[i] / d[i];
        let b = m[i + 1] / d[i];
        let s = a * a + b * b;
        if s > 9.0 {
            let t = 3.0 / s.sqrt();
            m[i] = t * a * d[i];
            m[i + 1] = t * b * d[i];
        }
    }
    let mut out = Vec::with_capacity((n - 1) * sub + 1);
    for i in 0..n - 1 {
        let (p0, p1) = (p[i], p[i + 1]);
        let h = p1.x - p0.x;
        for k in 0..sub {
            let t = k as f32 / sub as f32;
            let (t2, t3) = (t * t, t * t * t);
            let h00 = 2.0 * t3 - 3.0 * t2 + 1.0;
            let h10 = t3 - 2.0 * t2 + t;
            let h01 = -2.0 * t3 + 3.0 * t2;
            let h11 = t3 - t2;
            let y = h00 * p0.y + h10 * h * m[i] + h01 * p1.y + h11 * h * m[i + 1];
            out.push(pos2(p0.x + h * t, y.clamp(rect.top(), rect.bottom())));
        }
    }
    out.push(p[n - 1]);
    out
}

/// Small colored square + label (chart legends).
pub fn legend(ui: &mut Ui, color: Color32, text: &str) -> Response {
    let (r, resp) = ui.allocate_exact_size(vec2(10.0, 10.0), Sense::hover());
    ui.painter().rect_filled(r, 2.0, color);
    let l = ui.label(RichText::new(text).small());
    resp.union(l)
}

// ---------- typography (Windows 11 type ramp) ----------
//
// Caption 12 · Body 14 · Body Strong 14 semibold · Body Large 18 · Subtitle 20 semibold ·
// Title 28 semibold, all scaled with the "Text size" setting (14 = Windows default).
// Semibold is a named font family (Segoe UI Variable at weight 600, or Segoe UI Semibold).

pub const SEMIBOLD: &str = "semibold";
pub const ICONS: &str = "icons";

/// Segoe UI Semibold (Body Strong / Subtitle / Title).
pub fn semibold() -> FontFamily {
    static F: OnceLock<FontFamily> = OnceLock::new();
    F.get_or_init(|| FontFamily::Name(SEMIBOLD.into())).clone()
}

/// Segoe Fluent Icons (Segoe MDL2 Assets on Windows 10).
pub fn icons() -> FontFamily {
    static F: OnceLock<FontFamily> = OnceLock::new();
    F.get_or_init(|| FontFamily::Name(ICONS.into())).clone()
}

pub fn title_style() -> TextStyle {
    TextStyle::Name("title".into())
}

pub fn large_style() -> TextStyle {
    TextStyle::Name("large".into())
}

/// Page / dialog title (28 semibold).
pub fn title(t: impl Into<String>) -> RichText {
    RichText::new(t).text_style(title_style()).strong()
}

/// Section / page heading (20 semibold).
pub fn subtitle(t: impl Into<String>) -> RichText {
    RichText::new(t).heading().strong()
}

/// Body Strong (14 semibold).
pub fn strong(t: impl Into<String>) -> RichText {
    RichText::new(t).family(semibold()).strong()
}

/// Body Large (18), for big numbers.
pub fn large(t: impl Into<String>) -> RichText {
    RichText::new(t).text_style(large_style())
}

pub fn body_size(ui: &Ui) -> f32 {
    TextStyle::Body.resolve(ui.style()).size
}

pub fn caption_size(ui: &Ui) -> f32 {
    TextStyle::Small.resolve(ui.style()).size
}

pub fn body_font(ui: &Ui) -> FontId {
    TextStyle::Body.resolve(ui.style())
}

pub fn caption_font(ui: &Ui) -> FontId {
    TextStyle::Small.resolve(ui.style())
}

pub fn strong_font(ui: &Ui) -> FontId {
    FontId::new(body_size(ui), semibold())
}

pub fn icon_font(size: f32) -> FontId {
    FontId::new(size, icons())
}

// ---------- icons (Segoe Fluent Icons code points) ----------

#[allow(dead_code)] // the full icon palette; not every page uses every icon
pub mod ic {
    pub const PROCESSES: &str = "\u{ECA5}"; // Tiles
    pub const PERFORMANCE: &str = "\u{E9D2}"; // AreaChart
    pub const SERVICES: &str = "\u{E912}"; // Manage
    pub const STARTUP: &str = "\u{EC4A}"; // SpeedHigh
    pub const GAMING: &str = "\u{E7FC}"; // Game
    pub const TOOLS: &str = "\u{EC7A}"; // DeveloperTools
    pub const SETTINGS: &str = "\u{E713}"; // Settings
    pub const HISTORY: &str = "\u{E81C}"; // History
    pub const LEAF: &str = "\u{E8BE}"; // Leaf (efficiency mode)
    pub const PAUSE: &str = "\u{E769}";
    pub const PLAY: &str = "\u{E768}";
    pub const STOP: &str = "\u{E71A}";
    pub const REFRESH: &str = "\u{E72C}";
    pub const SEARCH: &str = "\u{E721}";
    pub const CLOSE: &str = "\u{E711}"; // Cancel
    pub const CHECK: &str = "\u{E73E}";
    pub const WARNING: &str = "\u{E7BA}";
    pub const INFO: &str = "\u{E946}";
    pub const SHIELD: &str = "\u{EA18}";
    pub const LIGHTNING: &str = "\u{E945}";
    pub const POWER: &str = "\u{E7E8}"; // PowerButton (power plan)
    pub const UP: &str = "\u{E74A}";
    pub const FOLDER: &str = "\u{E838}"; // FolderOpen
    pub const COPY: &str = "\u{E8C8}";
    pub const WORLD: &str = "\u{E909}"; // search online
    pub const LIST: &str = "\u{E8FD}"; // BulletedList (properties / details)
    pub const MINI: &str = "\u{E73F}"; // BackToWindow (mini monitor)
    pub const ISLAND: &str = "\u{EC4F}"; // MusicNote (Dynamic Island)
    pub const TIMER: &str = "\u{E916}"; // Stopwatch
    pub const CHEVRON_UP: &str = "\u{E70E}";
    pub const CHEVRON_DOWN: &str = "\u{E70D}";
    pub const CHEVRON_RIGHT: &str = "\u{E76C}";
    pub const OPEN: &str = "\u{E8A7}"; // OpenInNewWindow
    pub const DELETE: &str = "\u{E74D}";
    pub const SPEED: &str = "\u{EC4A}"; // SpeedHigh
    pub const CHIP: &str = "\u{E950}"; // Component (processors)
    pub const TREE: &str = "\u{E71D}"; // AllApps
}

/// Icon glyph + text in one string (the icon font is a fallback of the text font).
pub fn itext(icon: &str, text: &str) -> String {
    format!("{icon}  {text}")
}

/// Esc closes an open details window (unless something is being typed into).
pub fn esc_closes(ctx: &egui::Context) -> bool {
    ctx.memory(|m| m.focused().is_none()) && ctx.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::Escape))
}

/// Room and spacing of a right-click menu. Call it first in every one.
pub fn menu_style(ui: &mut Ui) {
    ui.set_min_width(236.0);
    ui.spacing_mut().button_padding = vec2(8.0, 6.0);
    ui.spacing_mut().item_spacing.y = 1.0;
}

/// Name (and a short second line) of what the menu is about, under an icon drawn by `icon`.
pub fn menu_head(ui: &mut Ui, name: &str, sub: &str, icon: impl FnOnce(&mut Ui)) {
    ui.add_space(3.0);
    ui.horizontal(|ui| {
        ui.add_space(6.0);
        ui.spacing_mut().item_spacing.x = 10.0;
        icon(ui);
        ui.vertical(|ui| {
            ui.set_max_width(240.0);
            ui.spacing_mut().item_spacing.y = 1.0;
            ui.add(egui::Label::new(strong(name)).selectable(false).truncate());
            ui.add(egui::Label::new(RichText::new(sub).weak().small()).selectable(false).truncate());
        });
    });
    ui.add_space(2.0);
    ui.separator();
}

/// Icon in the accent colour + text; all of it red for things that end or stop something.
pub fn menu_text(ui: &Ui, icon: &str, text: &str, danger: bool) -> egui::text::LayoutJob {
    let v = ui.visuals();
    let red = if v.dark_mode { Color32::from_rgb(255, 122, 112) } else { Color32::from_rgb(190, 36, 24) };
    let (ic, tc) = if danger { (red, red) } else { (v.hyperlink_color, v.text_color()) };
    let size = body_size(ui);
    let mut job = egui::text::LayoutJob::default();
    let f = |font: FontId, color: Color32| egui::TextFormat { font_id: font, color, valign: egui::Align::Center, ..Default::default() };
    job.append(icon, 0.0, f(icon_font(size + 1.0), ic));
    job.append(text, 12.0, f(FontId::proportional(size), tc));
    job
}

/// One line of a right-click menu, as wide as the menu.
pub fn menu_item(ui: &mut Ui, enabled: bool, icon: &str, text: &str, danger: bool, tip: &str) -> bool {
    let job = menu_text(ui, icon, text, danger);
    ui.add_enabled(enabled, egui::Button::new(job)).on_hover_text(tip).clicked()
}

/// Small "ⓘ" icon that explains something on hover.
pub fn info_icon(ui: &mut Ui, tip: &str) -> Response {
    let size = caption_size(ui) + 1.0;
    let color = ui.visuals().weak_text_color();
    ui.add(egui::Label::new(RichText::new(ic::INFO).family(icons()).size(size).color(color)).selectable(false).sense(Sense::hover()))
        .on_hover_cursor(egui::CursorIcon::Help)
        .on_hover_text(tip)
}

/// Frameless square icon button with a tooltip.
pub fn icon_button(ui: &mut Ui, icon: &str, tip: &str) -> Response {
    let size = body_size(ui) + 2.0;
    let h = ui.spacing().interact_size.y.max(26.0);
    ui.add(egui::Button::new(RichText::new(icon).family(icons()).size(size)).min_size(vec2(h + 4.0, h)))
        .on_hover_text(tip)
}

/// Page heading (20 semibold) with an optional explanation icon.
pub fn page_title(ui: &mut Ui, text: &str, tip: &str) {
    ui.label(subtitle(text));
    if !tip.is_empty() {
        info_icon(ui, tip);
    }
}
