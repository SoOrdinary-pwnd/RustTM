//! Appearance: modern gradient / "glass" presets and Windows 11 style widgets.
//!
//! `apply` builds the egui style (called by `RustTm::apply_theme` when settings change),
//! `paint_background` paints the preset's gradient behind all panels every frame.
//! Panels are drawn semi-transparent so the background shows through.
//!
//! Switching themes cross-fades every colour (widgets, panels, text and the background
//! gradient) over ~300 ms: `step_transition` drives it, repainting only while it runs.
//! The background companion's Dynamic Island and mini monitor follow the same theme
//! (`Settings::island_theme`).

use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use egui::{
    Color32, CornerRadius, FontId, LayerId, Margin, Mesh, Painter, Rect, Shadow, Stroke, TextStyle, Theme, pos2,
    vec2,
};

use super::util;
use crate::settings::{Settings, ThemeChoice};
use crate::sys::{window_fx, winutil};

/// Windows "apps use light theme", cached by `apply` so painting never touches the registry.
static SYSTEM_LIGHT: AtomicBool = AtomicBool::new(false);

#[derive(Clone, Copy)]
struct Blob {
    /// Centre, relative to the window (0..1).
    x: f32,
    y: f32,
    /// Radius relative to the larger window side.
    r: f32,
    rgb: [u8; 3],
    a: f32,
}

const fn blob(x: f32, y: f32, r: f32, rgb: [u8; 3], a: f32) -> Blob {
    Blob { x, y, r, rgb, a }
}

pub struct Preset {
    pub dark: bool,
    /// Diagonal gradient: top-left → bottom-right.
    top: [u8; 3],
    bottom: [u8; 3],
    blobs: &'static [Blob],
    /// Panel tint (alpha comes from the transparency setting).
    tint: [u8; 3],
    /// Opaque fill for menus, popups and dialogs.
    surface: [u8; 3],
    pub accent: [u8; 3],
    text: [u8; 3],
    weak: [u8; 3],
    /// Real Windows 11 Mica backdrop behind the window.
    mica: bool,
}

const GRAPHITE: Preset = Preset {
    dark: true,
    top: [34, 34, 37],
    bottom: [24, 24, 27],
    blobs: &[blob(0.9, 0.0, 0.55, [80, 96, 140], 0.12), blob(0.05, 1.0, 0.5, [70, 70, 90], 0.10)],
    tint: [30, 30, 33],
    surface: [44, 44, 48],
    accent: [96, 205, 255],
    text: [240, 240, 242],
    weak: [165, 165, 172],
    mica: false,
};

const LIGHT: Preset = Preset {
    dark: false,
    top: [245, 247, 251],
    bottom: [230, 234, 243],
    blobs: &[blob(0.92, 0.02, 0.6, [185, 208, 255], 0.40), blob(0.0, 1.0, 0.5, [220, 210, 250], 0.30)],
    tint: [247, 248, 251],
    surface: [252, 252, 253],
    accent: [0, 103, 192],
    text: [26, 26, 30],
    weak: [96, 98, 108],
    mica: false,
};

const BLACK: Preset = Preset {
    dark: true,
    top: [0, 0, 0],
    bottom: [0, 0, 0],
    blobs: &[],
    tint: [0, 0, 0],
    surface: [18, 18, 18],
    accent: [96, 205, 255],
    text: [236, 236, 236],
    weak: [150, 150, 150],
    mica: false,
};

const MIDNIGHT: Preset = Preset {
    dark: true,
    top: [10, 14, 40],
    bottom: [36, 18, 74],
    blobs: &[blob(0.15, 0.1, 0.55, [60, 84, 210], 0.30), blob(0.9, 0.95, 0.6, [128, 60, 210], 0.26)],
    tint: [14, 16, 40],
    surface: [30, 30, 64],
    accent: [138, 156, 255],
    text: [236, 238, 255],
    weak: [160, 166, 204],
    mica: false,
};

const AURORA: Preset = Preset {
    dark: true,
    top: [6, 20, 28],
    bottom: [14, 10, 32],
    blobs: &[
        blob(0.2, 0.12, 0.6, [0, 200, 170], 0.28),
        blob(0.88, 0.3, 0.55, [140, 70, 225], 0.26),
        blob(0.55, 1.0, 0.6, [60, 220, 120], 0.18),
    ],
    tint: [10, 20, 28],
    surface: [24, 36, 46],
    accent: [70, 226, 190],
    text: [230, 248, 244],
    weak: [150, 182, 180],
    mica: false,
};

const SUNSET: Preset = Preset {
    dark: true,
    top: [44, 10, 50],
    bottom: [88, 28, 22],
    blobs: &[blob(0.08, 0.08, 0.6, [232, 40, 140], 0.30), blob(0.92, 0.88, 0.65, [255, 140, 40], 0.30)],
    tint: [38, 14, 34],
    surface: [62, 26, 50],
    accent: [255, 146, 96],
    text: [255, 241, 236],
    weak: [212, 172, 172],
    mica: false,
};

const OCEAN: Preset = Preset {
    dark: true,
    top: [4, 22, 46],
    bottom: [0, 58, 88],
    blobs: &[blob(0.88, 0.08, 0.6, [0, 170, 222], 0.26), blob(0.08, 0.92, 0.6, [22, 60, 184], 0.26)],
    tint: [6, 26, 48],
    surface: [16, 44, 70],
    accent: [64, 194, 255],
    text: [230, 244, 255],
    weak: [150, 182, 206],
    mica: false,
};

const FOREST: Preset = Preset {
    dark: true,
    top: [10, 26, 18],
    bottom: [26, 40, 22],
    blobs: &[blob(0.15, 0.2, 0.6, [40, 160, 92], 0.22), blob(0.9, 0.82, 0.6, [150, 172, 60], 0.16)],
    tint: [14, 28, 20],
    surface: [30, 48, 36],
    accent: [112, 212, 132],
    text: [234, 246, 236],
    weak: [160, 186, 166],
    mica: false,
};

const NORD: Preset = Preset {
    dark: true,
    top: [46, 52, 64],
    bottom: [59, 66, 82],
    blobs: &[blob(0.88, 0.08, 0.6, [136, 192, 208], 0.14), blob(0.08, 0.92, 0.6, [94, 129, 172], 0.16)],
    tint: [46, 52, 64],
    surface: [59, 66, 82],
    accent: [136, 192, 208],
    text: [236, 239, 244],
    weak: [180, 188, 204],
    mica: false,
};

const ROSE: Preset = Preset {
    dark: true,
    top: [25, 23, 36],
    bottom: [40, 34, 56],
    blobs: &[blob(0.9, 0.08, 0.55, [235, 111, 146], 0.22), blob(0.08, 0.92, 0.6, [196, 167, 231], 0.20)],
    tint: [30, 28, 44],
    surface: [44, 40, 64],
    accent: [238, 164, 192],
    text: [226, 224, 244],
    weak: [148, 144, 174],
    mica: false,
};

const CYBERPUNK: Preset = Preset {
    dark: true,
    top: [10, 6, 22],
    bottom: [22, 4, 32],
    blobs: &[
        blob(0.04, 0.04, 0.5, [255, 0, 140], 0.30),
        blob(0.96, 0.96, 0.55, [0, 236, 255], 0.24),
        blob(0.92, 0.04, 0.32, [250, 230, 0], 0.10),
    ],
    tint: [14, 8, 26],
    surface: [30, 16, 46],
    accent: [0, 238, 255],
    text: [242, 240, 255],
    weak: [172, 162, 204],
    mica: false,
};

const FROST: Preset = Preset {
    dark: false,
    top: [236, 244, 252],
    bottom: [216, 230, 248],
    blobs: &[blob(0.92, 0.0, 0.6, [150, 200, 255], 0.38), blob(0.0, 1.0, 0.6, [200, 182, 255], 0.28)],
    tint: [244, 248, 253],
    surface: [252, 253, 255],
    accent: [0, 110, 210],
    text: [22, 30, 42],
    weak: [90, 104, 122],
    mica: false,
};

const SAND: Preset = Preset {
    dark: false,
    top: [250, 244, 234],
    bottom: [236, 224, 204],
    blobs: &[blob(0.9, 0.08, 0.6, [255, 200, 140], 0.32), blob(0.08, 0.92, 0.6, [228, 186, 156], 0.26)],
    tint: [250, 246, 238],
    surface: [255, 252, 246],
    accent: [190, 92, 26],
    text: [42, 32, 24],
    weak: [122, 102, 86],
    mica: false,
};

const MICA_DARK: Preset = Preset {
    dark: true,
    top: [32, 32, 32],
    bottom: [28, 28, 30],
    blobs: &[],
    tint: [32, 32, 32],
    surface: [44, 44, 44],
    accent: [96, 205, 255],
    text: [240, 240, 240],
    weak: [166, 166, 166],
    mica: true,
};

const MICA_LIGHT: Preset = Preset {
    dark: false,
    top: [243, 243, 243],
    bottom: [236, 238, 242],
    blobs: &[],
    tint: [243, 243, 243],
    surface: [251, 251, 251],
    accent: [0, 103, 192],
    text: [26, 26, 26],
    weak: [96, 96, 96],
    mica: true,
};

pub fn preset(choice: ThemeChoice, system_light: bool) -> &'static Preset {
    match choice {
        ThemeChoice::System => {
            if system_light {
                &LIGHT
            } else {
                &GRAPHITE
            }
        }
        ThemeChoice::Light => &LIGHT,
        ThemeChoice::Dark => &GRAPHITE,
        ThemeChoice::Black => &BLACK,
        ThemeChoice::Midnight => &MIDNIGHT,
        ThemeChoice::Aurora => &AURORA,
        ThemeChoice::Sunset => &SUNSET,
        ThemeChoice::Ocean => &OCEAN,
        ThemeChoice::Forest => &FOREST,
        ThemeChoice::Nord => &NORD,
        ThemeChoice::Rose => &ROSE,
        ThemeChoice::Cyberpunk => &CYBERPUNK,
        ThemeChoice::Frost => &FROST,
        ThemeChoice::Sand => &SAND,
        ThemeChoice::Mica => {
            if system_light {
                &MICA_LIGHT
            } else {
                &MICA_DARK
            }
        }
    }
}

pub fn system_light() -> bool {
    SYSTEM_LIGHT.load(Ordering::Relaxed)
}

fn rgb(c: [u8; 3]) -> Color32 {
    Color32::from_rgb(c[0], c[1], c[2])
}

fn rgba(c: [u8; 3], a: f32) -> Color32 {
    Color32::from_rgba_unmultiplied(c[0], c[1], c[2], (a.clamp(0.0, 1.0) * 255.0).round() as u8)
}

fn mix(a: [u8; 3], b: [u8; 3], t: f32) -> [u8; 3] {
    let l = |x: u8, y: u8| (x as f32 + (y as f32 - x as f32) * t).round().clamp(0.0, 255.0) as u8;
    [l(a[0], b[0]), l(a[1], b[1]), l(a[2], b[2])]
}

fn luminance(c: [u8; 3]) -> f32 {
    (0.2126 * c[0] as f32 + 0.7152 * c[1] as f32 + 0.0722 * c[2] as f32) / 255.0
}

/// Accent after user overrides, nudged for contrast against the preset.
pub fn resolve_accent(s: &Settings, p: &Preset) -> Color32 {
    let base = if s.use_accent { winutil::accent_color().map(|(r, g, b)| [r, g, b]) } else { None }
        .or(s.custom_accent)
        .unwrap_or(p.accent);
    let lum = luminance(base);
    let fixed = if p.dark && lum < 0.45 {
        mix(base, [255, 255, 255], ((0.45 - lum) * 1.3).min(0.6))
    } else if !p.dark && lum > 0.55 {
        mix(base, [0, 0, 0], ((lum - 0.55) * 1.3).min(0.6))
    } else {
        base
    };
    rgb(fixed)
}

/// Paint `p`'s background into `rect`. `alpha` < 1 lets whatever is behind show through.
fn paint_preset(painter: &Painter, rect: Rect, p: &Preset, alpha: f32, time: Option<f64>) {
    let mut mesh = Mesh::default();
    let (a, b) = (p.top, p.bottom);
    let m = mix(a, b, 0.5);
    let c = |x: [u8; 3]| rgba(x, alpha);
    mesh.colored_vertex(rect.left_top(), c(a));
    mesh.colored_vertex(rect.right_top(), c(m));
    mesh.colored_vertex(rect.right_bottom(), c(b));
    mesh.colored_vertex(rect.left_bottom(), c(m));
    mesh.add_triangle(0, 1, 2);
    mesh.add_triangle(0, 2, 3);

    // Soft radial blobs: centre + rings fading to transparent.
    const SEG: u32 = 48;
    const RINGS: [(f32, f32); 4] = [(0.0, 1.0), (0.35, 0.72), (0.7, 0.28), (1.0, 0.0)];
    let side = rect.width().max(rect.height());
    for (i, bl) in p.blobs.iter().enumerate() {
        let (dx, dy) = match time {
            Some(t) => {
                let k = i as f64 * 2.1;
                (((t * 0.07 + k).sin() * 0.07) as f32, ((t * 0.05 + k * 0.6).cos() * 0.06) as f32)
            }
            None => (0.0, 0.0),
        };
        let center = pos2(rect.left() + (bl.x + dx) * rect.width(), rect.top() + (bl.y + dy) * rect.height());
        let radius = bl.r * side;
        let base = mesh.vertices.len() as u32;
        mesh.colored_vertex(center, rgba(bl.rgb, bl.a * alpha));
        for (ri, (rf, af)) in RINGS.iter().enumerate().skip(1) {
            for s in 0..SEG {
                let ang = s as f32 / SEG as f32 * std::f32::consts::TAU;
                let pos = center + vec2(ang.cos(), ang.sin()) * radius * *rf;
                mesh.colored_vertex(pos, rgba(bl.rgb, bl.a * af * alpha));
            }
            let ring = base + 1 + (ri as u32 - 1) * SEG;
            for s in 0..SEG {
                let n = (s + 1) % SEG;
                if ri == 1 {
                    mesh.add_triangle(base, ring + s, ring + n);
                } else {
                    let prev = ring - SEG;
                    mesh.add_triangle(prev + s, ring + s, ring + n);
                    mesh.add_triangle(prev + s, ring + n, prev + n);
                }
            }
        }
    }
    painter.with_clip_rect(rect).add(mesh);
}

/// The colour `paint_preset` gives at (`u`, `v`) of the window (0..1 each), for a typical
/// 16:10 window: diagonal gradient plus the radial glows, with the same ring falloff.
fn bg_sample(p: &Preset, u: f32, v: f32) -> [u8; 3] {
    let mut c = mix(p.top, p.bottom, ((u + v) * 0.5).clamp(0.0, 1.0));
    const RINGS: [(f32, f32); 4] = [(0.0, 1.0), (0.35, 0.72), (0.7, 0.28), (1.0, 0.0)];
    let (w, h) = (1.6f32, 1.0f32);
    for bl in p.blobs {
        let d = (((u - bl.x) * w).powi(2) + ((v - bl.y) * h).powi(2)).sqrt() / (bl.r * w);
        let f = RINGS
            .windows(2)
            .find(|r| d >= r[0].0 && d <= r[1].0)
            .map(|r| r[0].1 + (r[1].1 - r[0].1) * (d - r[0].0) / (r[1].0 - r[0].0))
            .unwrap_or(0.0);
        c = mix(c, bl.rgb, (bl.a * f).clamp(0.0, 1.0));
    }
    c
}

/// Small preview of a preset (used by the theme picker).
pub fn paint_swatch(painter: &Painter, rect: Rect, choice: ThemeChoice) {
    let p = preset(choice, system_light());
    paint_preset(painter, rect, p, 1.0, None);
    // A mini "panel + accent" so the swatch reads like a window.
    let panel = Rect::from_min_size(rect.left_top() + vec2(6.0, 6.0), vec2(rect.width() * 0.32, rect.height() - 12.0));
    painter.rect_filled(panel, CornerRadius::same(3), rgba(p.tint, 0.65));
    let bar = Rect::from_min_size(
        pos2(panel.right() + 6.0, rect.top() + 8.0),
        vec2(rect.right() - panel.right() - 12.0, 6.0),
    );
    painter.rect_filled(bar, CornerRadius::same(3), rgb(p.accent));
    let bar2 = bar.translate(vec2(0.0, 10.0));
    painter.rect_filled(
        Rect::from_min_size(bar2.min, vec2(bar2.width() * 0.6, 5.0)),
        CornerRadius::same(3),
        rgba(p.text, 0.45),
    );
}

/// Background opacity of a preset (Mica leaves room for the real backdrop, which is only
/// visible if the GPU surface keeps alpha).
fn bg_alpha(p: &Preset) -> f32 {
    if p.mica { if p.dark { 0.6 } else { 0.85 } } else { 1.0 }
}

/// Paint the theme background behind every panel. Called first thing every frame.
pub fn paint_background(ui: &egui::Ui, s: &Settings) {
    let ctx = ui.ctx();
    let p = preset(s.theme, system_light());
    let rect = ctx.viewport_rect();
    // Moves only while the window is in front and in use (see util::smooth); otherwise the
    // blobs stay where they are and nothing repaints for it.
    let animate = s.animated_background && util::smooth() && !p.blobs.is_empty();
    let time = if s.animated_background && !p.blobs.is_empty() { Some(bg_time(ctx, animate)) } else { None };
    let alpha = bg_alpha(p);
    let painter = ctx.layer_painter(LayerId::background());
    // Theme change in progress: the old background, the new one fading in on top.
    let fade = TRANSITION.lock().ok().and_then(|g| g.as_ref().map(|t| (t.from_bg, t.progress)));
    match fade {
        Some((old, k)) if !std::ptr::eq(old, p) => {
            paint_preset(&painter, rect, old, bg_alpha(old), time);
            paint_preset(&painter, rect, p, alpha * k, time);
        }
        _ => paint_preset(&painter, rect, p, alpha, time),
    }
    if animate {
        util::want_anim();
    }
}

// ---------------- theme cross-fade ----------------

/// How long a theme change takes to cross-fade.
const FADE: Duration = Duration::from_millis(300);

struct Transition {
    from: egui::Visuals,
    to: egui::Visuals,
    from_bg: &'static Preset,
    start: Instant,
    /// Eased 0..1, as of the last step.
    progress: f32,
}

static TRANSITION: Mutex<Option<Transition>> = Mutex::new(None);
/// The background preset on screen (what a new transition fades from).
static SHOWN_BG: Mutex<Option<&'static Preset>> = Mutex::new(None);
/// The first `apply` (at start-up) never animates.
static APPLIED_ONCE: AtomicBool = AtomicBool::new(false);

fn lerp_c(a: Color32, b: Color32, t: f32) -> Color32 {
    if a == b { b } else { a.lerp_to_gamma(b, t) }
}

fn lerp_oc(a: Option<Color32>, b: Option<Color32>, t: f32) -> Option<Color32> {
    match (a, b) {
        (Some(a), Some(b)) => Some(lerp_c(a, b, t)),
        _ => b,
    }
}

fn lerp_stroke(a: Stroke, b: Stroke, t: f32) -> Stroke {
    Stroke::new(a.width + (b.width - a.width) * t, lerp_c(a.color, b.color, t))
}

fn lerp_widget(a: &egui::style::WidgetVisuals, b: &egui::style::WidgetVisuals, t: f32) -> egui::style::WidgetVisuals {
    let mut w = *b;
    w.bg_fill = lerp_c(a.bg_fill, b.bg_fill, t);
    w.weak_bg_fill = lerp_c(a.weak_bg_fill, b.weak_bg_fill, t);
    w.bg_stroke = lerp_stroke(a.bg_stroke, b.bg_stroke, t);
    w.fg_stroke = lerp_stroke(a.fg_stroke, b.fg_stroke, t);
    w
}

/// Every colour of `a` blended towards `b`; everything else (rounding, spacing, flags) is `b`'s.
fn lerp_visuals(a: &egui::Visuals, b: &egui::Visuals, t: f32) -> egui::Visuals {
    let mut v = b.clone();
    v.override_text_color = lerp_oc(a.override_text_color, b.override_text_color, t);
    v.weak_text_color = lerp_oc(a.weak_text_color, b.weak_text_color, t);
    let (wa, wb) = (&a.widgets, &b.widgets);
    v.widgets.noninteractive = lerp_widget(&wa.noninteractive, &wb.noninteractive, t);
    v.widgets.inactive = lerp_widget(&wa.inactive, &wb.inactive, t);
    v.widgets.hovered = lerp_widget(&wa.hovered, &wb.hovered, t);
    v.widgets.active = lerp_widget(&wa.active, &wb.active, t);
    v.widgets.open = lerp_widget(&wa.open, &wb.open, t);
    v.selection.bg_fill = lerp_c(a.selection.bg_fill, b.selection.bg_fill, t);
    v.selection.stroke = lerp_stroke(a.selection.stroke, b.selection.stroke, t);
    v.hyperlink_color = lerp_c(a.hyperlink_color, b.hyperlink_color, t);
    v.faint_bg_color = lerp_c(a.faint_bg_color, b.faint_bg_color, t);
    v.extreme_bg_color = lerp_c(a.extreme_bg_color, b.extreme_bg_color, t);
    v.text_edit_bg_color = lerp_oc(a.text_edit_bg_color, b.text_edit_bg_color, t);
    v.code.bg_color = lerp_c(a.code.bg_color, b.code.bg_color, t);
    v.code.stroke = lerp_stroke(a.code.stroke, b.code.stroke, t);
    v.code.text_color = lerp_oc(a.code.text_color, b.code.text_color, t);
    v.warn_fg_color = lerp_c(a.warn_fg_color, b.warn_fg_color, t);
    v.error_fg_color = lerp_c(a.error_fg_color, b.error_fg_color, t);
    v.window_shadow.color = lerp_c(a.window_shadow.color, b.window_shadow.color, t);
    v.popup_shadow.color = lerp_c(a.popup_shadow.color, b.popup_shadow.color, t);
    v.window_fill = lerp_c(a.window_fill, b.window_fill, t);
    v.window_stroke = lerp_stroke(a.window_stroke, b.window_stroke, t);
    v.panel_fill = lerp_c(a.panel_fill, b.panel_fill, t);
    v.text_cursor.stroke = lerp_stroke(a.text_cursor.stroke, b.text_cursor.stroke, t);
    v.grid.stripe_fill = lerp_oc(a.grid.stripe_fill, b.grid.stripe_fill, t);
    v.table.stripe_fill = lerp_oc(a.table.stripe_fill, b.table.stripe_fill, t);
    v.table.header_fill = lerp_c(a.table.header_fill, b.table.header_fill, t);
    v.table.hovered_row_fill = lerp_oc(a.table.hovered_row_fill, b.table.hovered_row_fill, t);
    v.ime_composition.active_underline_stroke =
        lerp_stroke(a.ime_composition.active_underline_stroke, b.ime_composition.active_underline_stroke, t);
    v.ime_composition.inactive_underline_stroke =
        lerp_stroke(a.ime_composition.inactive_underline_stroke, b.ime_composition.inactive_underline_stroke, t);
    v
}

/// Advance a running theme cross-fade (call once per frame, before painting). Installs the
/// blended colours and keeps frames coming (through the animation gate) until it is done.
/// Returns true when the style changed this frame.
pub fn step_transition(ctx: &egui::Context) -> bool {
    let Ok(mut g) = TRANSITION.lock() else { return false };
    let Some(tr) = g.as_mut() else { return false };
    let k = tr.start.elapsed().as_secs_f32() / FADE.as_secs_f32();
    if k >= 1.0 || !util::smooth() {
        // Done (or animations are off / the window went to the background): final colours.
        let to = tr.to.clone();
        *g = None;
        ctx.all_styles_mut(|st| st.visuals = to.clone());
        return true;
    }
    let e = util::ease_out_cubic(k);
    tr.progress = e;
    let v = lerp_visuals(&tr.from, &tr.to, e);
    ctx.all_styles_mut(|st| st.visuals = v.clone());
    util::want_anim();
    // The 30 fps gate is a little coarse for a 300 ms fade: ask for the next vsync too.
    ctx.request_repaint_after(Duration::from_millis(14));
    true
}

/// Background animation clock that pauses (instead of jumping) while animations are off.
fn bg_time(ctx: &egui::Context, running: bool) -> f64 {
    use std::sync::Mutex;
    static CLOCK: Mutex<(f64, f64)> = Mutex::new((0.0, 0.0)); // (shown time, last real time)
    let now = ctx.input(|i| i.time);
    let mut c = CLOCK.lock().unwrap_or_else(|e| e.into_inner());
    if running {
        let dt = (now - c.1).clamp(0.0, 0.1);
        c.0 += dt;
    }
    c.1 = now;
    c.0
}

/// Size of normal text in points (Windows 11's own) and the zoom of the whole window, on top of
/// Windows' display scaling. The same for everybody: every page is laid out for these.
const TEXT_SIZE: f32 = 14.0;
const UI_SCALE: f32 = 1.05;

/// Build and install the whole egui style for the current settings.
pub fn apply(ctx: &egui::Context, s: &Settings) {
    // What's on screen now (possibly mid-fade): a new transition starts from here.
    let shown = ctx.global_style().visuals.clone();
    let light_os = winutil::system_prefers_light();
    SYSTEM_LIGHT.store(light_os, Ordering::Relaxed);
    let p = preset(s.theme, light_os);
    let dark = p.dark;
    let accent = resolve_accent(s, p);
    let text = rgb(p.text);
    let weak = rgb(p.weak);
    let strong = if dark { Color32::WHITE } else { Color32::BLACK };

    // Black stays solid; Mica panels are mostly see-through.
    let glass = if p.mica { 0.85 } else if p.blobs.is_empty() { s.transparency * 0.4 } else { s.transparency };
    let panel_alpha = 1.0 - 0.72 * glass.clamp(0.0, 1.0);
    let panel = rgba(p.tint, panel_alpha);
    let surface = rgb(p.surface);

    let r = s.corner_radius.clamp(0.0, 14.0);
    let r_widget = CornerRadius::same((r * 0.6).round() as u8);
    let r_window = CornerRadius::same(r.round() as u8);

    // Translucent overlays work on top of any background colour.
    let over = |a: u8| if dark { Color32::from_white_alpha(a) } else { Color32::from_black_alpha(a) };
    let lift = |a: u8| if dark { Color32::from_white_alpha(a) } else { Color32::from_white_alpha(a.saturating_mul(8).max(a)) };

    let mut v = if dark { egui::Visuals::dark() } else { egui::Visuals::light() };
    v.dark_mode = dark;
    v.panel_fill = panel;
    v.window_fill = surface;
    v.window_stroke = Stroke::new(1.0, over(if dark { 24 } else { 26 }));
    v.window_corner_radius = r_window;
    v.menu_corner_radius = r_window;
    v.window_shadow = Shadow { offset: [0, 8], blur: 28, spread: 0, color: Color32::from_black_alpha(if dark { 120 } else { 40 }) };
    v.popup_shadow = Shadow { offset: [0, 4], blur: 16, spread: 0, color: Color32::from_black_alpha(if dark { 100 } else { 30 }) };
    v.faint_bg_color = if dark { Color32::from_white_alpha(11) } else { Color32::from_white_alpha(150) };
    v.extreme_bg_color = if dark { Color32::from_black_alpha(80) } else { Color32::from_white_alpha(215) };
    v.text_edit_bg_color = Some(if dark { Color32::from_white_alpha(14) } else { Color32::from_white_alpha(235) });
    v.hyperlink_color = accent;
    v.selection.bg_fill = accent.gamma_multiply(if dark { 0.42 } else { 0.28 });
    v.selection.stroke = Stroke::new(1.0, strong);
    v.slider_trailing_fill = true;
    v.handle_shape = egui::style::HandleShape::Circle;
    // Crisper text: whole-pixel glyph positions (no sub-pixel binning, which blurs a little and
    // needs 4x the atlas space), hinting on (Segoe UI is hinted for screens).
    v.text_options.subpixel_binning = false;
    v.text_options.font_hinting = true;
    v.weak_text_color = Some(weak);
    v.override_text_color = None;
    v.warn_fg_color = if dark { Color32::from_rgb(252, 185, 0) } else { Color32::from_rgb(157, 93, 0) };
    v.error_fg_color = if dark { Color32::from_rgb(255, 110, 110) } else { Color32::from_rgb(196, 43, 28) };
    v.indent_has_left_vline = false;

    let w = &mut v.widgets;
    w.noninteractive.bg_fill = surface;
    w.noninteractive.weak_bg_fill = surface;
    w.noninteractive.bg_stroke = Stroke::new(1.0, over(20));
    w.noninteractive.fg_stroke = Stroke::new(1.0, text);
    w.noninteractive.corner_radius = r_widget;

    w.inactive.weak_bg_fill = lift(if dark { 18 } else { 26 });
    w.inactive.bg_fill = over(if dark { 34 } else { 22 });
    w.inactive.bg_stroke = Stroke::new(1.0, over(if dark { 16 } else { 22 }));
    w.inactive.fg_stroke = Stroke::new(1.0, text);
    w.inactive.corner_radius = r_widget;

    w.hovered.weak_bg_fill = lift(30);
    w.hovered.bg_fill = over(if dark { 48 } else { 32 });
    w.hovered.bg_stroke = Stroke::new(1.0, over(if dark { 30 } else { 34 }));
    w.hovered.fg_stroke = Stroke::new(1.5, strong);
    w.hovered.corner_radius = r_widget;
    w.hovered.expansion = 0.0;

    w.active.weak_bg_fill = over(12);
    w.active.bg_fill = over(if dark { 40 } else { 28 });
    w.active.bg_stroke = Stroke::new(1.0, accent);
    w.active.fg_stroke = Stroke::new(1.5, text);
    w.active.corner_radius = r_widget;
    w.active.expansion = 0.0;

    w.open.weak_bg_fill = lift(if dark { 24 } else { 30 });
    w.open.bg_fill = over(if dark { 30 } else { 18 });
    w.open.bg_stroke = Stroke::new(1.0, over(if dark { 28 } else { 30 }));
    w.open.fg_stroke = Stroke::new(1.0, text);
    w.open.corner_radius = r_widget;

    // Windows 11 type ramp, for body text of TEXT_SIZE.
    // Sizes are rounded to half points so only a handful of glyph sizes end up in the atlas.
    let fs = TEXT_SIZE;
    let k = fs / 14.0;
    let half = |x: f32| (x * 2.0).round() / 2.0;
    let semibold = util::semibold();
    let compact = s.compact;
    let smooth = s.smooth_animations;
    ctx.all_styles_mut(|st| {
        st.visuals = v.clone();
        st.text_styles.insert(TextStyle::Small, FontId::proportional(half(12.0 * k)));
        st.text_styles.insert(TextStyle::Body, FontId::proportional(fs));
        st.text_styles.insert(TextStyle::Button, FontId::proportional(fs));
        st.text_styles.insert(util::large_style(), FontId::proportional(half(18.0 * k)));
        st.text_styles.insert(TextStyle::Heading, FontId::new(half(20.0 * k), semibold.clone()));
        st.text_styles.insert(util::title_style(), FontId::new(half(28.0 * k), semibold.clone()));
        st.text_styles.insert(TextStyle::Monospace, FontId::monospace(half(fs * 0.93)));
        if compact {
            st.spacing.item_spacing = vec2(6.0, 3.0);
            st.spacing.button_padding = vec2(10.0, 3.0);
        } else {
            st.spacing.item_spacing = vec2(8.0, 6.0);
            st.spacing.button_padding = vec2(12.0, 5.0);
        }
        st.spacing.slider_width = 160.0;
        st.spacing.slider_rail_height = 4.0;
        st.spacing.icon_width = 18.0;
        st.spacing.icon_width_inner = 10.0;
        st.spacing.menu_margin = Margin::same(6);
        st.spacing.window_margin = Margin::same(12);
        st.spacing.combo_height = 320.0;
        st.spacing.tooltip_width = 340.0;
        st.interaction.tooltip_delay = 0.35;
        st.animation_time = if smooth { 0.12 } else { 0.0 };
    });
    ctx.set_theme(if dark { Theme::Dark } else { Theme::Light });
    // Cross-fade to the new colours (not at start-up, not with "Reduce motion").
    let first = !APPLIED_ONCE.swap(true, Ordering::Relaxed);
    let from_bg = SHOWN_BG.lock().ok().and_then(|mut g| g.replace(p));
    if let Ok(mut tr) = TRANSITION.lock() {
        if !first && util::smooth() && (shown != v || from_bg.is_some_and(|b| !std::ptr::eq(b, p))) {
            *tr = Some(Transition { from: shown.clone(), to: v, from_bg: from_bg.unwrap_or(p), start: Instant::now(), progress: 0.0 });
            // Keep showing the current colours this frame; `step_transition` takes it from here.
            ctx.all_styles_mut(|st| st.visuals = shown.clone());
            util::want_anim();
            ctx.request_repaint();
        } else {
            *tr = None;
        }
    }
    ctx.options_mut(|o| o.zoom_with_keyboard = false);
    if (ctx.zoom_factor() - UI_SCALE).abs() > 0.001 {
        ctx.set_zoom_factor(UI_SCALE);
    }

    // Title bar: dark/light, tinted like the theme (Windows 11), or Mica.
    window_fx::style_main_window(dark, mix(p.top, p.tint, 0.5), p.text, p.mica);
}

// ---------------- the background companion follows the theme ----------------

impl Settings {
    /// Colours for the Dynamic Island and the mini monitor (drawn by the background
    /// companion): the preset's tint as dark (or, for light presets, frosted light) glass,
    /// the accent, the text colour, the transparency and the corner roundness.
    pub fn island_theme(&self) -> crate::settings::IslandTheme {
        let p = preset(self.theme, winutil::system_prefers_light());
        let a = resolve_accent(self, p);
        // Same rule as the panels: Black / Graphite-like presets stay mostly solid.
        let glass = if p.mica { 0.6 } else if p.blobs.is_empty() { self.transparency * 0.4 } else { self.transparency };
        let glass = glass.clamp(0.0, 1.0);
        // The app's own background (gradient + glows), sampled at the window's corners. Dark
        // themes are pulled a little towards the panel tint so text keeps its contrast, just
        // like the translucent panels do in the main window.
        let shade = |c: [u8; 3]| if p.dark { mix(c, p.tint, 0.25) } else { mix(c, p.surface, 0.3) };
        let grad = [bg_sample(p, 0.0, 0.0), bg_sample(p, 1.0, 0.0), bg_sample(p, 0.0, 1.0), bg_sample(p, 1.0, 1.0)].map(shade);
        let avg = {
            let s = |i: usize| (grad.iter().map(|c| c[i] as u32).sum::<u32>() / 4) as u8;
            [s(0), s(1), s(2)]
        };
        let alpha = if p.dark { 0.985 - 0.2 * glass } else { 0.97 - 0.2 * glass };
        crate::settings::IslandTheme {
            light: !p.dark,
            bg: avg,
            grad,
            alpha,
            text: p.text,
            accent: [a.r(), a.g(), a.b()],
            round: self.corner_radius.clamp(0.0, 14.0),
        }
    }
}
