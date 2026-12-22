//! Shapes for the island: rounded rectangles with continuous ("squircle") corners like
//! Apple's, filled with a colour or a texture, plus a hairline ring. Built as meshes with
//! one physical pixel of feathering (anti-aliasing) and no snapping to the pixel grid, so
//! they animate smoothly at sub-pixel positions.

use egui::epaint::{Mesh, Vertex, WHITE_UV};
use egui::{Color32, Painter, Pos2, Rect, Shape, TextureId, Vec2, pos2, vec2};

/// Outline (clockwise on screen) of `rect` with continuous corners. `radius` is the look of
/// an ordinary circular corner; a radius of half the height or more gives a capsule.
pub fn squircle(rect: Rect, radius: f32, ppp: f32) -> Vec<Pos2> {
    let half = (rect.width().min(rect.height()) / 2.0).max(0.0);
    let r = radius.clamp(0.0, half.max(0.0));
    if r <= 0.01 {
        return vec![rect.left_top(), rect.right_top(), rect.right_bottom(), rect.left_bottom()];
    }
    // Superellipse corner: wider than a circle of the same visual radius, flatter at the
    // ends (continuous curvature). Turns into a plain circle as it approaches a capsule.
    let wanted = r * 1.55;
    let (e, n) = if wanted <= half {
        (wanted, 4.6f32)
    } else {
        let t = ((wanted - half) / (half * 0.55).max(1e-3)).clamp(0.0, 1.0);
        (half, 4.6 + (2.0 - 4.6) * t)
    };
    let segs = ((e * ppp / 2.5) as usize).clamp(6, 28);
    let ex = 2.0 / n;
    let mut pts = Vec::with_capacity(segs * 4 + 4);
    // (corner centre, sign x, sign y) clockwise from top-left.
    let corners = [
        (pos2(rect.min.x + e, rect.min.y + e), -1.0, -1.0),
        (pos2(rect.max.x - e, rect.min.y + e), 1.0, -1.0),
        (pos2(rect.max.x - e, rect.max.y - e), 1.0, 1.0),
        (pos2(rect.min.x + e, rect.max.y - e), -1.0, 1.0),
    ];
    for (k, (c, sx, sy)) in corners.into_iter().enumerate() {
        for i in 0..=segs {
            // Angle runs so the corners are traversed clockwise.
            let t = i as f32 / segs as f32;
            let th = match k {
                0 => t * std::f32::consts::FRAC_PI_2,         // left → top
                1 => (1.0 - t) * std::f32::consts::FRAC_PI_2, // top → right
                2 => t * std::f32::consts::FRAC_PI_2,         // right → bottom
                _ => (1.0 - t) * std::f32::consts::FRAC_PI_2, // bottom → left
            };
            let (s, co) = th.sin_cos();
            let dx = co.abs().powf(ex) * e;
            let dy = s.abs().powf(ex) * e;
            pts.push(pos2(c.x + sx * dx, c.y + sy * dy));
        }
    }
    pts.dedup_by(|a, b| (*a - *b).length_sq() < 1e-6);
    if pts.len() > 1 && (pts[0] - pts[pts.len() - 1]).length_sq() < 1e-6 {
        pts.pop();
    }
    pts
}

/// Outward vertex normals (miter-scaled) of a clockwise polygon.
fn normals(pts: &[Pos2]) -> Vec<Vec2> {
    let n = pts.len();
    let edge_n = |i: usize| {
        let d = pts[(i + 1) % n] - pts[i];
        let l = d.length().max(1e-6);
        vec2(d.y, -d.x) / l
    };
    (0..n)
        .map(|i| {
            let a = edge_n((i + n - 1) % n);
            let b = edge_n(i);
            let m = (a + b) * 0.5;
            let l2 = m.length_sq();
            if l2 < 1e-6 { b } else { m / l2.max(0.25) }
        })
        .collect()
}

/// Triangulate a convex polygon top to bottom (indices into `pts`).
fn strip(pts: &[Pos2]) -> Vec<(u32, u32, u32)> {
    let n = pts.len();
    let mut out = Vec::with_capacity(n.saturating_sub(2));
    if n < 3 {
        return out;
    }
    let top = (0..n).min_by(|&a, &b| pts[a].y.total_cmp(&pts[b].y)).unwrap_or(0);
    let (mut a, mut b) = (top, (top + n - 1) % n); // a walks forward (clockwise), b backward
    for _ in 0..n - 2 {
        let na = (a + 1) % n;
        let nb = (b + n - 1) % n;
        if pts[na].y <= pts[nb].y {
            out.push((b as u32, a as u32, na as u32));
            a = na;
        } else {
            out.push((b as u32, a as u32, nb as u32));
            b = nb;
        }
    }
    out
}

/// What fills a shape.
#[derive(Clone, Copy)]
pub enum Fill {
    Color(Color32),
    /// Texture with a tint, mapped so `uv` covers the shape's bounding rect.
    Texture(TextureId, Rect, Color32),
}

/// Fill a convex clockwise polygon, anti-aliased by one physical pixel.
pub fn fill_convex(pts: &[Pos2], fill: Fill, ppp: f32) -> Mesh {
    let mut mesh = Mesh::default();
    if pts.len() < 3 {
        return mesh;
    }
    let (tex, uv_rect, color) = match fill {
        Fill::Color(c) => (TextureId::default(), None, c),
        Fill::Texture(id, uv, c) => (id, Some(uv), c),
    };
    if color.a() == 0 {
        return mesh;
    }
    mesh.texture_id = tex;
    let bounds = Rect::from_points(pts);
    let uv_of = |p: Pos2| match uv_rect {
        None => WHITE_UV,
        Some(uv) => {
            let t = (p - bounds.min) / bounds.size().max(vec2(1e-3, 1e-3));
            pos2(uv.min.x + t.x * uv.width(), uv.min.y + t.y * uv.height())
        }
    };
    let half = 0.5 / ppp;
    let ns = normals(pts);
    let n = pts.len() as u32;
    let transparent = Color32::TRANSPARENT;
    for (p, nn) in pts.iter().zip(&ns) {
        let inner = *p - *nn * half;
        let outer = *p + *nn * half;
        mesh.vertices.push(Vertex { pos: inner, uv: uv_of(inner), color });
        mesh.vertices.push(Vertex { pos: outer, uv: uv_of(outer), color: transparent });
    }
    // Inner ring as a strip of thin horizontal slabs (walking down both sides from the top
    // point): each triangle covers only a few rows, which the rasterizer fills fastest.
    for (a, b, c) in strip(pts) {
        mesh.add_triangle(2 * a, 2 * b, 2 * c);
    }
    // feather strip
    for i in 0..n {
        let j = (i + 1) % n;
        let (a, b, c, d) = (2 * i, 2 * i + 1, 2 * j, 2 * j + 1);
        mesh.add_triangle(a, b, c);
        mesh.add_triangle(c, b, d);
    }
    mesh
}

/// A hairline just inside the outline (`width` points, fading out inwards).
pub fn inner_ring(pts: &[Pos2], width: f32, color: Color32, ppp: f32) -> Mesh {
    let mut mesh = Mesh::default();
    if pts.len() < 3 || color.a() == 0 {
        return mesh;
    }
    let ns = normals(pts);
    let px = 1.0 / ppp;
    // Offsets along the normal (outward positive) and opacity at each.
    let rings = [(0.5 * px, 0.0), (-0.3 * px, 1.0), (-(width).max(px * 0.8), 1.0), (-(width).max(px * 0.8) - px, 0.0)];
    for (p, nn) in pts.iter().zip(&ns) {
        for (off, a) in rings {
            mesh.vertices.push(Vertex { pos: *p + *nn * off, uv: WHITE_UV, color: color.gamma_multiply(a) });
        }
    }
    let n = pts.len() as u32;
    let k = rings.len() as u32;
    for i in 0..n {
        let j = (i + 1) % n;
        for r in 0..k - 1 {
            let (a, b, c, d) = (i * k + r, i * k + r + 1, j * k + r, j * k + r + 1);
            mesh.add_triangle(a, b, c);
            mesh.add_triangle(c, b, d);
        }
    }
    mesh
}

/// The inside of a rounded inner corner (like where a phone's notch meets the edge): fills
/// between the corner `c` and a circle of radius `r` that touches both sides. `dir` points
/// from the corner to that circle's centre.
pub fn fillet(c: Pos2, dir: Vec2, r: f32, color: Color32, ppp: f32) -> Mesh {
    let mut mesh = Mesh::default();
    let centre = c + dir * r;
    // Tucked half a pixel under the body, so no seam shows.
    let root = c - dir * (0.5 / ppp);
    let half = 0.5 / ppp;
    let n = ((r * ppp / 1.2) as usize).clamp(8, 48);
    mesh.vertices.push(Vertex { pos: root, uv: WHITE_UV, color });
    for i in 0..=n {
        let a = i as f32 / n as f32 * std::f32::consts::FRAC_PI_2;
        let out = vec2(-dir.x * a.cos(), -dir.y * a.sin());
        for (rr, col) in [(r + half, color), (r - half, Color32::TRANSPARENT)] {
            mesh.vertices.push(Vertex { pos: centre + out * rr, uv: WHITE_UV, color: col });
        }
    }
    for i in 0..n as u32 {
        let (a, b) = (1 + 2 * i, 3 + 2 * i);
        mesh.add_triangle(0, a, b);
        mesh.add_triangle(a, a + 1, b);
        mesh.add_triangle(b, a + 1, b + 1);
    }
    mesh
}

/// Fill a squircle.
pub fn squircle_fill(p: &Painter, rect: Rect, radius: f32, fill: Fill) {
    let ppp = p.pixels_per_point();
    let pts = squircle(rect, radius, ppp);
    p.add(Shape::mesh(fill_convex(&pts, fill, ppp)));
}

/// Capsule (fully rounded ends), e.g. progress bars and pill buttons.
pub fn capsule(p: &Painter, rect: Rect, color: Color32) {
    squircle_fill(p, rect, rect.height().min(rect.width()) / 2.0, Fill::Color(color));
}

/// A picture cut to a circle.
pub fn circle_image(p: &Painter, c: Pos2, r: f32, tex: TextureId) {
    let ppp = p.pixels_per_point();
    let uv = Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0));
    p.add(Shape::mesh(fill_convex(&circle_points(c, r, ppp), Fill::Texture(tex, uv, Color32::WHITE), ppp)));
}

fn circle_points(c: Pos2, r: f32, ppp: f32) -> Vec<Pos2> {
    // One point per ~¾ pixel of outline: small knobs are as round as big ones.
    let n = ((std::f32::consts::TAU * r * ppp / 0.75) as usize).clamp(32, 160);
    (0..n)
        .map(|i| {
            let a = i as f32 / n as f32 * std::f32::consts::TAU - std::f32::consts::FRAC_PI_2;
            pos2(c.x + a.cos() * r, c.y + a.sin() * r)
        })
        .collect()
}

/// Circle as a polygon (anti-aliased, no pixel snapping).
pub fn circle(p: &Painter, c: Pos2, r: f32, color: Color32) {
    let ppp = p.pixels_per_point();
    p.add(Shape::mesh(fill_convex(&circle_points(c, r, ppp), Fill::Color(color), ppp)));
}
