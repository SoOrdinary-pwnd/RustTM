//! Small vector icons drawn with egui shapes (no icon or emoji fonts), so they stay crisp at
//! every DPI and match the clean look of the island and the mini monitor.

use std::f32::consts::{PI, TAU};

use egui::epaint::{Mesh, PathShape, PathStroke};
use egui::{Color32, Painter, Pos2, Rect, Shape, Stroke, pos2, vec2};

use super::shapes;
use super::state::Sky;

pub const SUN: Color32 = Color32::from_rgb(255, 200, 77);
pub const RAIN: Color32 = Color32::from_rgb(110, 190, 255);
pub const CLAUDE: Color32 = Color32::from_rgb(217, 119, 87);

/// Round-cornered triangle (Apple-style media glyphs).
fn soft_triangle(p: &Painter, pts: [Pos2; 3], col: Color32, round: f32) {
    let mut out = Vec::with_capacity(3 * 7);
    for i in 0..3 {
        let (a, b, n) = (pts[(i + 2) % 3], pts[i], pts[(i + 1) % 3]);
        let (da, dn) = ((a - b).normalized(), (n - b).normalized());
        let half = da.dot(dn).clamp(-1.0, 1.0).acos() / 2.0;
        let cut = round / half.tan().max(0.05);
        let (p0, p1) = (b + da * cut, b + dn * cut);
        let bis = (da + dn).normalized();
        let centre = b + bis * (round / half.sin().max(0.05));
        let a0 = (p0 - centre).angle();
        let mut a1 = (p1 - centre).angle();
        while a1 - a0 > PI {
            a1 -= TAU;
        }
        while a0 - a1 > PI {
            a1 += TAU;
        }
        for k in 0..=6 {
            let t = a0 + (a1 - a0) * k as f32 / 6.0;
            out.push(centre + vec2(t.cos(), t.sin()) * round);
        }
    }
    // clockwise for the mesh builder
    let area: f32 = (0..out.len()).map(|i| {
        let (a, b) = (out[i], out[(i + 1) % out.len()]);
        a.x * b.y - b.x * a.y
    }).sum();
    if area < 0.0 {
        out.reverse();
    }
    let ppp = p.pixels_per_point();
    p.add(Shape::mesh(shapes::fill_convex(&out, shapes::Fill::Color(col), ppp)));
}

pub fn play(p: &Painter, c: Pos2, s: f32, col: Color32) {
    let pts = [pos2(c.x - s * 0.36, c.y - s * 0.5), pos2(c.x + s * 0.52, c.y), pos2(c.x - s * 0.36, c.y + s * 0.5)];
    soft_triangle(p, pts, col, s * 0.1);
}

pub fn pause(p: &Painter, c: Pos2, s: f32, col: Color32) {
    let (bw, gap) = (s * 0.3, s * 0.22);
    for dx in [-(gap / 2.0 + bw / 2.0), gap / 2.0 + bw / 2.0] {
        let r = Rect::from_center_size(pos2(c.x + dx, c.y), vec2(bw, s));
        shapes::squircle_fill(p, r, bw * 0.3, shapes::Fill::Color(col));
    }
}

/// Skip forward (`dir` = 1) or back (`dir` = -1): two triangles, like Apple's.
pub fn skip(p: &Painter, c: Pos2, s: f32, col: Color32, dir: f32) {
    let h = s * 0.42;
    let w = s * 0.5;
    for k in [-1.0, 0.0] {
        let back = c.x + dir * (k * w);
        let tip = back + dir * w;
        let base = back - dir * s * 0.02;
        let mut pts = [pos2(base, c.y - h), pos2(tip, c.y), pos2(base, c.y + h)];
        if dir < 0.0 {
            pts.reverse();
        }
        soft_triangle(p, pts, col, s * 0.07);
    }
}

/// Power symbol: open ring with a bar.
pub fn power(p: &Painter, c: Pos2, s: f32, col: Color32) {
    let r = s * 0.4;
    let w = (s * 0.11).max(1.3);
    let a0 = -PI / 2.0 + 0.62;
    let a1 = -PI / 2.0 - 0.62 + TAU;
    let pts = arc(c + vec2(0.0, s * 0.04), r, a0, a1, 36);
    p.add(Shape::Path(PathShape { points: pts, closed: false, fill: Color32::TRANSPARENT, stroke: PathStroke::new(w, col) }));
    p.line_segment([pos2(c.x, c.y - s * 0.48), pos2(c.x, c.y - s * 0.02)], Stroke::new(w, col));
    p.circle_filled(pos2(c.x, c.y - s * 0.48), w / 2.0, col);
    p.circle_filled(pos2(c.x, c.y - s * 0.02), w / 2.0, col);
}

/// Padlock.
pub fn lock(p: &Painter, c: Pos2, s: f32, col: Color32) {
    let body = Rect::from_center_size(pos2(c.x, c.y + s * 0.14), vec2(s * 0.7, s * 0.5));
    shapes::squircle_fill(p, body, s * 0.1, shapes::Fill::Color(col));
    let w = (s * 0.1).max(1.3);
    let r = s * 0.22;
    let top = c.y - s * 0.16;
    let mut pts = vec![pos2(c.x - r, body.min.y)];
    pts.extend(arc(pos2(c.x, top), r, PI, TAU, 18));
    pts.push(pos2(c.x + r, body.min.y));
    p.add(Shape::Path(PathShape { points: pts, closed: false, fill: Color32::TRANSPARENT, stroke: PathStroke::new(w, col) }));
}

/// Sleep: crescent moon.
pub fn sleep(p: &Painter, c: Pos2, s: f32, col: Color32) {
    moon(p, c, s * 1.05, col);
}

/// Restart: circular arrow.
pub fn restart(p: &Painter, c: Pos2, s: f32, col: Color32) {
    let r = s * 0.38;
    let w = (s * 0.11).max(1.3);
    let (a0, a1) = (-PI / 2.0 + 0.2, -PI / 2.0 + TAU * 0.82);
    let pts = arc(c, r, a0, a1, 36);
    p.add(Shape::Path(PathShape { points: pts, closed: false, fill: Color32::TRANSPARENT, stroke: PathStroke::new(w, col) }));
    // arrow head at the start, pointing clockwise
    let tip = c + vec2(a0.cos(), a0.sin()) * r;
    let tangent = vec2(-a0.sin(), a0.cos());
    let normal = vec2(a0.cos(), a0.sin());
    let hs = s * 0.2;
    let pts = vec![tip + tangent * hs * 0.9, tip - normal * hs * 0.75 - tangent * hs * 0.1, tip + normal * hs * 0.75 - tangent * hs * 0.1];
    p.add(Shape::convex_polygon(pts, col, Stroke::NONE));
}

/// Shield with a keyhole (Windows asks for administrator permission).
pub fn shield(p: &Painter, c: Pos2, s: f32) {
    let half = [(0.0, -0.5), (0.40, -0.36), (0.40, 0.0), (0.36, 0.14), (0.28, 0.27), (0.16, 0.40), (0.0, 0.5)];
    let left = half[1..half.len() - 1].iter().rev().map(|(x, y)| (-x, *y));
    let pts = half.iter().copied().chain(left).map(|(x, y)| c + vec2(x, y) * s).collect();
    p.add(Shape::convex_polygon(pts, Color32::from_rgb(10, 132, 255), Stroke::NONE));
    p.circle_filled(c - vec2(0.0, s * 0.09), s * 0.105, Color32::WHITE);
    let k = [(-0.045, -0.06), (0.045, -0.06), (0.075, 0.19), (-0.075, 0.19)];
    p.add(Shape::convex_polygon(k.iter().map(|(x, y)| c + vec2(*x, *y) * s).collect(), Color32::WHITE, Stroke::NONE));
}

/// Globe (web links).
pub fn globe(p: &Painter, c: Pos2, s: f32, col: Color32) {
    let r = s * 0.42;
    let w = (s * 0.08).max(1.1);
    p.circle_stroke(c, r, Stroke::new(w, col));
    p.line_segment([pos2(c.x - r, c.y), pos2(c.x + r, c.y)], Stroke::new(w, col));
    let ell: Vec<Pos2> = (0..=32)
        .map(|i| {
            let t = i as f32 / 32.0 * TAU;
            pos2(c.x + t.cos() * r * 0.45, c.y + t.sin() * r)
        })
        .collect();
    p.add(Shape::Path(PathShape { points: ell, closed: true, fill: Color32::TRANSPARENT, stroke: PathStroke::new(w, col) }));
}

/// Generic app: 2 × 2 rounded squares.
pub fn app(p: &Painter, c: Pos2, s: f32, col: Color32) {
    let q = s * 0.36;
    let g = s * 0.1;
    for (dx, dy) in [(-1.0, -1.0), (1.0, -1.0), (-1.0, 1.0), (1.0, 1.0)] {
        let r = Rect::from_center_size(pos2(c.x + dx * (q + g) / 2.0, c.y + dy * (q + g) / 2.0), vec2(q, q));
        shapes::squircle_fill(p, r, q * 0.28, shapes::Fill::Color(col));
    }
}

pub fn close(p: &Painter, c: Pos2, s: f32, col: Color32) {
    close_turned(p, c, s, col, 0.0);
}

/// The same, turned by `a` radians.
pub fn close_turned(p: &Painter, c: Pos2, s: f32, col: Color32, a: f32) {
    let st = Stroke::new((s * 0.14).max(1.2), col);
    let (x, y) = (s * 0.5 * (a.cos() - a.sin()), s * 0.5 * (a.cos() + a.sin()));
    p.line_segment([pos2(c.x - x, c.y - y), pos2(c.x + x, c.y + y)], st);
    p.line_segment([pos2(c.x - y, c.y + x), pos2(c.x + y, c.y - x)], st);
}

pub fn dots(p: &Painter, c: Pos2, s: f32, col: Color32) {
    for i in -1..=1 {
        p.circle_filled(pos2(c.x + i as f32 * s * 0.42, c.y), s * 0.13, col);
    }
}

/// The RustTM logo (same drawing as the exe icon): dark rounded tile with four orange bars.
pub fn rusttm_logo(p: &Painter, r: Rect) {
    let n = r.width();
    p.rect_filled(r, n * 0.24, Color32::from_rgb(40, 42, 58));
    let bars = [(0.17, 0.52), (0.35, 0.34), (0.53, 0.58), (0.71, 0.22)];
    for (bx, top) in bars {
        let b = Rect::from_min_max(
            pos2(r.min.x + bx * n, r.min.y + top * n),
            pos2(r.min.x + (bx + 0.13) * n, r.min.y + 0.80 * n),
        );
        p.rect_filled(b, n * 0.03, Color32::from_rgb(240, 132, 56));
    }
}

/// The Claude mark: an irregular orange starburst.
pub fn claude_logo(p: &Painter, c: Pos2, r: f32, col: Color32) {
    // ray lengths (fraction of r), slightly irregular like the real mark
    const RAYS: [f32; 12] = [1.0, 0.82, 0.95, 0.78, 1.0, 0.86, 0.92, 0.8, 1.0, 0.84, 0.96, 0.8];
    for (i, len) in RAYS.iter().enumerate() {
        let a = i as f32 / RAYS.len() as f32 * TAU - PI / 2.0 + 0.13;
        let dir = vec2(a.cos(), a.sin());
        let perp = vec2(-dir.y, dir.x);
        let base_w = r * 0.13;
        let tip = c + dir * r * *len;
        let tip_w = r * 0.075;
        let pts = vec![c + perp * base_w, tip + perp * tip_w, tip - perp * tip_w, c - perp * base_w];
        p.add(Shape::convex_polygon(pts, col, Stroke::NONE));
        p.circle_filled(tip, tip_w, col);
    }
    p.circle_filled(c, r * 0.2, col);
}

pub fn sun(p: &Painter, c: Pos2, s: f32) {
    p.circle_filled(c, s * 0.2, SUN);
    let st = Stroke::new(s * 0.075, SUN);
    for i in 0..8 {
        let a = i as f32 / 8.0 * TAU;
        let d = vec2(a.cos(), a.sin());
        let (a0, a1) = (c + d * s * 0.3, c + d * s * 0.42);
        p.line_segment([a0, a1], st);
        p.circle_filled(a0, s * 0.0375, SUN);
        p.circle_filled(a1, s * 0.0375, SUN);
    }
}

fn arc(c: Pos2, r: f32, a0: f32, a1: f32, n: usize) -> Vec<Pos2> {
    (0..=n).map(|i| {
        let a = a0 + (a1 - a0) * i as f32 / n as f32;
        c + vec2(a.cos(), a.sin()) * r
    })
    .collect()
}

/// Shortest-or-longest arc from angle `a` to `b` whose midpoint satisfies `want_mid`.
fn pick_arc(a: f32, b: f32, want_mid: impl Fn(f32) -> bool) -> (f32, f32) {
    let mut b1 = b;
    while b1 <= a {
        b1 += TAU;
    }
    // candidate 1: a → b1 counter-clockwise; candidate 2: a → b1 - TAU clockwise
    if want_mid((a + b1) / 2.0) { (a, b1) } else { (a, b1 - TAU) }
}

pub fn moon(p: &Painter, c: Pos2, s: f32, col: Color32) {
    let r = s * 0.34;
    let cc = c + vec2(r * 0.62, -r * 0.42);
    let rc = r * 0.82;
    // circle-circle intersection
    let d = (cc - c).length();
    let a = (r * r - rc * rc + d * d) / (2.0 * d);
    let h = (r * r - a * a).max(0.0).sqrt();
    let u = (cc - c) / d;
    let mid = c + u * a;
    let perp = vec2(-u.y, u.x);
    let (p1, p2) = (mid + perp * h, mid - perp * h);
    let ang = |o: Pos2, q: Pos2| (q.y - o.y).atan2(q.x - o.x);
    // Outer arc on the moon circle, away from the cutter.
    let (o0, o1) = pick_arc(ang(c, p1), ang(c, p2), |m| {
        let q = c + vec2(m.cos(), m.sin()) * r;
        (q - cc).length() > rc
    });
    // Inner arc on the cutter circle, inside the moon.
    let (i0, i1) = pick_arc(ang(cc, p1), ang(cc, p2), |m| {
        let q = cc + vec2(m.cos(), m.sin()) * rc;
        (q - c).length() < r
    });
    let n = 40;
    let outer = arc(c, r, o0, o1, n);
    let inner = arc(cc, rc, i0, i1, n);
    // Filled between the two arcs, with its own soft edge. (An outline drawn on top has no
    // direction where the horns meet and can shoot off as a long spike.)
    let half = 0.5 / p.pixels_per_point();
    let mut mesh = Mesh::default();
    for (o, i) in outer.iter().zip(&inner) {
        let (no, ni) = ((*o - c).normalized(), (cc - *i).normalized());
        // Towards the tips there is less and less to fill.
        let k = ((*o - *i).length() / (2.0 * half)).min(1.0);
        mesh.colored_vertex(*o + no * half * k, Color32::TRANSPARENT);
        mesh.colored_vertex(*o - no * half * k, col.gamma_multiply(k));
        mesh.colored_vertex(*i - ni * half * k, col.gamma_multiply(k));
        mesh.colored_vertex(*i + ni * half * k, Color32::TRANSPARENT);
    }
    for k in 0..n as u32 {
        for q in 0..3 {
            let (a, b) = (4 * k + q, 4 * k + 4 + q);
            mesh.add_triangle(a, b, a + 1);
            mesh.add_triangle(a + 1, b, b + 1);
        }
    }
    p.add(Shape::mesh(mesh));
}

/// Cloud centred at `c`, `w` wide (about 0.62 w tall).
pub fn cloud(p: &Painter, c: Pos2, w: f32, col: Color32) {
    p.circle_filled(pos2(c.x - w * 0.22, c.y + w * 0.06), w * 0.17, col);
    p.circle_filled(pos2(c.x + w * 0.02, c.y - w * 0.07), w * 0.24, col);
    p.circle_filled(pos2(c.x + w * 0.25, c.y + w * 0.07), w * 0.16, col);
    let base = Rect::from_min_max(pos2(c.x - w * 0.22, c.y + w * 0.02), pos2(c.x + w * 0.25, c.y + w * 0.23));
    p.rect_filled(base, 0.0, col);
}

pub fn weather(p: &Painter, c: Pos2, s: f32, sky: Sky, is_day: bool) {
    // On a light island the pale clouds / moon would vanish: deeper greys there.
    let cloud_c = super::look::by_light([214, 219, 228], [150, 160, 176]);
    let cloud_dark = super::look::by_light([160, 168, 182], [112, 122, 140]);
    let moon_c = super::look::by_light([226, 230, 244], [120, 128, 152]);
    let snow = super::look::by_light([255, 255, 255], [120, 150, 190]);
    match sky {
        Sky::Clear => {
            if is_day {
                sun(p, c, s)
            } else {
                moon(p, c, s * 1.1, moon_c)
            }
        }
        Sky::PartlyCloudy => {
            let bc = c + vec2(s * 0.14, -s * 0.14);
            if is_day {
                sun(p, bc, s * 0.78)
            } else {
                moon(p, bc, s * 0.8, moon_c)
            }
            cloud(p, c + vec2(-s * 0.06, s * 0.1), s * 0.8, cloud_c);
        }
        Sky::Cloudy => {
            cloud(p, c + vec2(s * 0.12, -s * 0.1), s * 0.62, cloud_dark);
            cloud(p, c + vec2(-s * 0.04, s * 0.06), s * 0.84, cloud_c);
        }
        Sky::Fog => {
            let st = Stroke::new(s * 0.08, cloud_c);
            for (i, (l, r)) in [(-0.38, 0.3), (-0.3, 0.38), (-0.38, 0.22)].iter().enumerate() {
                let y = c.y - s * 0.2 + i as f32 * s * 0.2;
                let (a, b) = (pos2(c.x + l * s, y), pos2(c.x + r * s, y));
                p.line_segment([a, b], st);
                p.circle_filled(a, s * 0.04, cloud_c);
                p.circle_filled(b, s * 0.04, cloud_c);
            }
        }
        Sky::Drizzle | Sky::Rain | Sky::Snow | Sky::Storm => {
            let cc = c + vec2(0.0, -s * 0.12);
            cloud(p, cc, s * 0.86, cloud_c);
            let y0 = c.y + s * 0.22;
            match sky {
                Sky::Snow => {
                    for (dx, dy) in [(-0.22, 0.0), (0.0, 0.1), (0.22, 0.0)] {
                        p.circle_filled(pos2(c.x + dx * s, y0 + dy * s + s * 0.06), s * 0.06, snow);
                    }
                }
                Sky::Storm => {
                    let pts1 = vec![
                        pos2(c.x + s * 0.04, y0 - s * 0.08),
                        pos2(c.x - s * 0.12, y0 + s * 0.14),
                        pos2(c.x + s * 0.02, y0 + s * 0.14),
                    ];
                    let pts2 = vec![
                        pos2(c.x - s * 0.02, y0 + s * 0.1),
                        pos2(c.x + s * 0.12, y0 + s * 0.1),
                        pos2(c.x - s * 0.06, y0 + s * 0.34),
                    ];
                    p.add(Shape::convex_polygon(pts1, SUN, Stroke::NONE));
                    p.add(Shape::convex_polygon(pts2, SUN, Stroke::NONE));
                }
                _ => {
                    let n = if sky == Sky::Drizzle { 2 } else { 3 };
                    let st = Stroke::new(s * 0.07, RAIN);
                    for i in 0..n {
                        let x = c.x + (i as f32 - (n - 1) as f32 / 2.0) * s * 0.22;
                        let (a, b) = (pos2(x + s * 0.05, y0), pos2(x - s * 0.04, y0 + s * 0.2));
                        p.line_segment([a, b], st);
                        p.circle_filled(a, s * 0.035, RAIN);
                        p.circle_filled(b, s * 0.035, RAIN);
                    }
                }
            }
        }
    }
}
