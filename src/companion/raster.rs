//! A small, fast CPU rasterizer for egui's tessellated output.
//!
//! The companion draws its two small windows (Dynamic Island, mini monitor) on the CPU and
//! hands the pixels to Windows as a per-pixel-alpha layered window. That means no GPU device,
//! no OpenGL/D3D driver DLLs in the process (tens of MB of RAM saved), zero GPU work while
//! idle, and real transparency with anti-aliased edges. egui anti-aliases by "feathering"
//! (thin outer triangles that fade to alpha 0), so exact triangle filling gives smooth edges.
//!
//! Speed matters because the island animates at the monitor's refresh rate (144–240 Hz):
//! * triangles are filled span by span (exact edge tests only at the two ends of a span),
//!   with attributes stepped incrementally and integer blending for solid colours;
//! * texel-aligned textures (text, icons drawn 1:1) are fetched without filtering;
//! * [`Raster::damage`] hashes what touches every 32 × 32 tile and only the tiles that
//!   changed since the last frame are cleared and redrawn.
//!
//! Two extras for the island, passed as egui paint callbacks ([`Layer`]): content between a
//! `Begin` and an `End` is drawn into a separate layer, then composited with soft fade edges
//! and an optional sub-pixel shift — used for the scrolling title and the lyrics, which then
//! move perfectly smoothly instead of in whole-pixel steps.
//!
//! Output is premultiplied BGRA in `u32`s (`0xAARRGGBB`), exactly what `UpdateLayeredWindow`
//! expects from a 32-bit top-down DIB.

use std::collections::HashMap;
use std::sync::Arc;

use egui::Color32;
use egui::epaint::textures::{TextureFilter, TexturesDelta};
use egui::epaint::{ClippedPrimitive, ImageData, Primitive, TextureId, Vertex};

pub struct Texture {
    w: usize,
    h: usize,
    px: Vec<Color32>,
    linear: bool,
}

#[derive(Default)]
pub struct Textures {
    map: HashMap<TextureId, Texture>,
}

impl Textures {
    /// Apply the "set" half of a delta (call before painting). Returns true if a texture
    /// that was already in use got replaced (everything must be redrawn).
    pub fn set(&mut self, delta: &TexturesDelta) -> bool {
        let mut replaced = false;
        for (id, deltas) in &delta.set {
            for d in deltas {
                let ImageData::Color(img) = &d.image;
                let [w, h] = img.resolution();
                let linear = d.options.magnification == TextureFilter::Linear;
                match d.pos {
                    None => {
                        replaced |= self.map.contains_key(id);
                        self.map.insert(*id, Texture { w, h, px: img.pixels().to_vec(), linear });
                    }
                    Some([x0, y0]) => {
                        let Some(t) = self.map.get_mut(id) else { continue };
                        for y in 0..h {
                            let ty = y0 + y;
                            if ty >= t.h {
                                break;
                            }
                            let n = w.min(t.w.saturating_sub(x0));
                            let src = &img.pixels()[y * w..y * w + n];
                            t.px[ty * t.w + x0..ty * t.w + x0 + n].copy_from_slice(src);
                        }
                    }
                }
            }
        }
        replaced
    }

    /// Apply the "free" half of a delta (call after painting) and mark the delta handled.
    pub fn free(&mut self, mut delta: TexturesDelta) {
        for id in &delta.free {
            self.map.remove(id);
        }
        delta.clear();
    }
}

/// Premultiplied BGRA pixels, row-major, top-down (owned; used by tests / PNG dumps).
#[derive(Default)]
pub struct Canvas {
    pub w: usize,
    pub h: usize,
    pub px: Vec<u32>,
}

#[allow(dead_code)] // used by the PNG test harness
impl Canvas {
    pub fn resize(&mut self, w: usize, h: usize) {
        if self.w != w || self.h != h {
            self.w = w;
            self.h = h;
            self.px = vec![0; w * h];
        }
    }

    pub fn target(&mut self) -> Target<'_> {
        Target { px: &mut self.px, w: self.w, h: self.h }
    }

    /// Straight RGBA bytes.
    pub fn to_rgba_unmultiplied(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(self.px.len() * 4);
        for &p in &self.px {
            let a = (p >> 24) & 0xFF;
            let (r, g, b) = ((p >> 16) & 0xFF, (p >> 8) & 0xFF, p & 0xFF);
            if a == 0 {
                out.extend_from_slice(&[0, 0, 0, 0]);
            } else {
                let un = |c: u32| ((c * 255 + a / 2) / a).min(255) as u8;
                out.extend_from_slice(&[un(r), un(g), un(b), a as u8]);
            }
        }
        out
    }
}

/// Where pixels go: a premultiplied BGRA buffer (the window's DIB, or a [`Canvas`]).
pub struct Target<'a> {
    pub px: &'a mut [u32],
    pub w: usize,
    pub h: usize,
}

/// Pixel rectangle, half-open (`x0..x1`, `y0..y1`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub struct IRect {
    pub x0: i32,
    pub y0: i32,
    pub x1: i32,
    pub y1: i32,
}

impl IRect {
    pub fn new(x0: i32, y0: i32, x1: i32, y1: i32) -> Self {
        Self { x0, y0, x1, y1 }
    }
    pub fn is_empty(&self) -> bool {
        self.x0 >= self.x1 || self.y0 >= self.y1
    }
    pub fn intersect(&self, o: &IRect) -> IRect {
        IRect::new(self.x0.max(o.x0), self.y0.max(o.y0), self.x1.min(o.x1), self.y1.min(o.y1))
    }
    pub fn union(&self, o: &IRect) -> IRect {
        if self.is_empty() {
            return *o;
        }
        if o.is_empty() {
            return *self;
        }
        IRect::new(self.x0.min(o.x0), self.y0.min(o.y0), self.x1.max(o.x1), self.y1.max(o.y1))
    }
    fn from_points(r: egui::Rect, ppp: f32) -> IRect {
        IRect::new(
            (r.min.x * ppp).round() as i32,
            (r.min.y * ppp).round() as i32,
            (r.max.x * ppp).round() as i32,
            (r.max.y * ppp).round() as i32,
        )
    }
}

/// Island-only drawing operations, passed through egui as paint callbacks
/// (`egui::PaintCallback { rect, callback: Arc::new(Layer::…) }`, see [`layer_shape`]).
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Layer {
    /// Everything up to the matching `End` is drawn into a separate layer covering the rect.
    Begin,
    /// Composite the layer: fade lengths in points (left, right, top, bottom), a sub-pixel
    /// shift in physical pixels (each in `0.0..1.0`, applied right / down) and an opacity.
    End { fade: [f32; 4], shift: [f32; 2], opacity: f32 },
}

impl Layer {
    fn key(&self) -> u64 {
        match *self {
            Layer::Begin => 0x9E37_79B9_7F4A_7C15,
            Layer::End { fade, shift, opacity } => {
                let mut h = Hasher(0x51_7CC1_B727_220A);
                for v in fade.iter().chain(&shift).chain(std::iter::once(&opacity)) {
                    h.add(v.to_bits() as u64);
                }
                h.0
            }
        }
    }
}

/// Shape for a layer operation over `rect` (points).
pub fn layer_shape(rect: egui::Rect, op: Layer) -> egui::Shape {
    egui::Shape::Callback(egui::PaintCallback { rect, callback: Arc::new(op) })
}

fn layer_of(cb: &egui::PaintCallback) -> Option<Layer> {
    cb.callback.downcast_ref::<Layer>().copied()
}

// ---------------------------------------------------------------- damage tracking

const TILE: i32 = 32;

struct Hasher(u64);

impl Hasher {
    #[inline]
    fn add(&mut self, v: u64) {
        self.0 = (self.0.rotate_left(5) ^ v).wrapping_mul(0x51_7CC1_B727_220A);
    }
}

#[derive(Default)]
pub struct Raster {
    /// Tile hashes of the last frame drawn (`tiles_w × tiles_h`).
    prev: Vec<u64>,
    cur: Vec<u64>,
    tiles_w: i32,
    tiles_h: i32,
    /// Scratch buffer for layers.
    layer: Vec<u32>,
}

impl Raster {
    /// Forget the last frame (next `damage` returns everything).
    pub fn invalidate(&mut self) {
        self.prev.clear();
    }

    /// Drop scratch memory (window hidden).
    pub fn release(&mut self) {
        *self = Raster::default();
    }

    /// Which parts of a `w × h` frame differ from the last one: a few rectangles (empty if
    /// nothing changed). `full` forces everything.
    pub fn damage(&mut self, prims: &[ClippedPrimitive], ppp: f32, w: usize, h: usize, full: bool) -> Vec<IRect> {
        let (tw, th) = ((w as i32 + TILE - 1) / TILE, (h as i32 + TILE - 1) / TILE);
        let screen = IRect::new(0, 0, w as i32, h as i32);
        let n = (tw * th) as usize;
        self.cur.clear();
        self.cur.resize(n, 0xCBF2_9CE4_8422_2325);
        let tiles = &mut self.cur;
        let mut touch = |r: IRect, v: u64| {
            let r = r.intersect(&screen);
            if r.is_empty() {
                return;
            }
            let (tx0, ty0, tx1, ty1) = (r.x0 / TILE, r.y0 / TILE, (r.x1 - 1) / TILE, (r.y1 - 1) / TILE);
            for ty in ty0..=ty1 {
                let row = (ty * tw) as usize;
                for tx in tx0..=tx1 {
                    let t = &mut tiles[row + tx as usize];
                    *t = (t.rotate_left(5) ^ v).wrapping_mul(0x51_7CC1_B727_220A);
                }
            }
        };
        for p in prims {
            let clip = IRect::from_points(p.clip_rect, ppp).intersect(&screen);
            if clip.is_empty() {
                continue;
            }
            let mut ch = Hasher(0);
            for v in [clip.x0, clip.y0, clip.x1, clip.y1] {
                ch.add(v as u64);
            }
            match &p.primitive {
                Primitive::Mesh(mesh) => {
                    let tex = match mesh.texture_id {
                        TextureId::Managed(m) => m,
                        TextureId::User(u) => u ^ (1 << 63),
                    };
                    for tri in mesh.indices.chunks_exact(3) {
                        let (Some(a), Some(b), Some(c)) = (
                            mesh.vertices.get(tri[0] as usize),
                            mesh.vertices.get(tri[1] as usize),
                            mesh.vertices.get(tri[2] as usize),
                        ) else {
                            continue;
                        };
                        if a.color.a() == 0 && b.color.a() == 0 && c.color.a() == 0 {
                            continue;
                        }
                        let mut hh = Hasher(ch.0 ^ tex);
                        for v in [a, b, c] {
                            hh.add((v.pos.x.to_bits() as u64) << 32 | v.pos.y.to_bits() as u64);
                            hh.add((v.uv.x.to_bits() as u64) << 32 | v.uv.y.to_bits() as u64);
                            hh.add(u32::from_le_bytes(v.color.to_array()) as u64);
                        }
                        let x0 = floor_i(a.pos.x.min(b.pos.x).min(c.pos.x) * ppp) - 1;
                        let y0 = floor_i(a.pos.y.min(b.pos.y).min(c.pos.y) * ppp) - 1;
                        let x1 = ceil_i(a.pos.x.max(b.pos.x).max(c.pos.x) * ppp) + 2;
                        let y1 = ceil_i(a.pos.y.max(b.pos.y).max(c.pos.y) * ppp) + 2;
                        touch(IRect::new(x0, y0, x1, y1).intersect(&clip), hh.0);
                    }
                }
                Primitive::Callback(cb) => {
                    if let Some(op) = layer_of(cb) {
                        let r = IRect::from_points(cb.rect, ppp);
                        let r = IRect::new(r.x0 - 1, r.y0 - 1, r.x1 + 1, r.y1 + 1);
                        touch(r.intersect(&clip), op.key() ^ ch.0);
                    }
                }
                Primitive::Clear(r) => touch(IRect::from_points(*r, ppp).intersect(&clip), 0xC1EA),
            }
        }
        let same_grid = self.tiles_w == tw && self.tiles_h == th && self.prev.len() == n;
        let mut out = Vec::new();
        if full || !same_grid {
            out.push(screen);
        } else {
            // Runs of dirty tiles per tile row, merged with identical runs of the row above.
            let mut open: Vec<IRect> = Vec::new();
            for ty in 0..th {
                let mut runs = Vec::new();
                let mut tx = 0;
                while tx < tw {
                    let i = (ty * tw + tx) as usize;
                    if self.cur[i] != self.prev[i] {
                        let start = tx;
                        while tx < tw && self.cur[(ty * tw + tx) as usize] != self.prev[(ty * tw + tx) as usize] {
                            tx += 1;
                        }
                        runs.push((start, tx));
                    } else {
                        tx += 1;
                    }
                }
                let mut next_open = Vec::new();
                for (a, b) in runs {
                    let (x0, x1) = (a * TILE, b * TILE);
                    if let Some(pos) = open.iter().position(|r| r.x0 == x0 && r.x1 == x1 && r.y1 == ty * TILE) {
                        let mut r = open.swap_remove(pos);
                        r.y1 = (ty + 1) * TILE;
                        next_open.push(r);
                    } else {
                        next_open.push(IRect::new(x0, ty * TILE, x1, (ty + 1) * TILE));
                    }
                }
                out.append(&mut open);
                open = next_open;
            }
            out.extend(open);
            for r in &mut out {
                *r = r.intersect(&screen);
            }
            // Many small pieces: one bounding box is cheaper to draw.
            if out.len() > 6 {
                let b = out.iter().fold(IRect::default(), |acc, r| acc.union(r));
                out = vec![b];
            }
        }
        std::mem::swap(&mut self.prev, &mut self.cur);
        self.tiles_w = tw;
        self.tiles_h = th;
        out
    }

    /// Clear `dirty` and draw egui's primitives into it.
    pub fn render(&mut self, t: &mut Target, prims: &[ClippedPrimitive], textures: &Textures, ppp: f32, dirty: &[IRect]) {
        let screen = IRect::new(0, 0, t.w as i32, t.h as i32);
        for d in dirty {
            let d = d.intersect(&screen);
            if d.is_empty() {
                continue;
            }
            for y in d.y0..d.y1 {
                let row = y as usize * t.w;
                t.px[row + d.x0 as usize..row + d.x1 as usize].fill(0);
            }
            self.render_rect(t, prims, textures, ppp, d);
        }
    }

    fn render_rect(&mut self, t: &mut Target, prims: &[ClippedPrimitive], textures: &Textures, ppp: f32, d: IRect) {
        // Active layer: its pixel rect (in target coords), and the rect being drawn into it.
        let mut layer: Option<(IRect, IRect)> = None;
        for p in prims {
            let clip = IRect::from_points(p.clip_rect, ppp).intersect(&d);
            match &p.primitive {
                Primitive::Mesh(mesh) => {
                    let tex = textures.map.get(&mesh.texture_id);
                    let (tw, th) = tex.map(|t| (t.w as f32, t.h as f32)).unwrap_or((1.0, 1.0));
                    let (mut dst, area) = match layer {
                        Some((lr, area)) => (
                            Dst {
                                px: &mut self.layer,
                                w: (lr.x1 - lr.x0) as usize,
                                ox: lr.x0,
                                oy: lr.y0,
                            },
                            area.intersect(&IRect::from_points(p.clip_rect, ppp)),
                        ),
                        None => (Dst { px: &mut *t.px, w: t.w, ox: 0, oy: 0 }, clip),
                    };
                    if area.is_empty() {
                        continue;
                    }
                    let (idx, vs) = (&mesh.indices, &mesh.vertices);
                    let mut k = 0;
                    while k + 3 <= idx.len() {
                        // egui's rectangles with a texture (glyphs, images): (i, i+1, i+2), (i+2, i+1, i+3).
                        if k + 6 <= idx.len() {
                            let i = idx[k];
                            if idx[k + 1] == i + 1
                                && idx[k + 2] == i + 2
                                && idx[k + 3] == i + 2
                                && idx[k + 4] == i + 1
                                && idx[k + 5] == i + 3
                                && let Some(q) = vs.get(i as usize..i as usize + 4)
                                && fill_quad(&mut dst, q, ppp, tw, th, tex, area)
                            {
                                k += 6;
                                continue;
                            }
                        }
                        let tri = &idx[k..k + 3];
                        k += 3;
                        let (Some(a), Some(b), Some(c)) =
                            (vs.get(tri[0] as usize), vs.get(tri[1] as usize), vs.get(tri[2] as usize))
                        else {
                            continue;
                        };
                        if a.color.a() == 0 && b.color.a() == 0 && c.color.a() == 0 {
                            continue;
                        }
                        fill_triangle(&mut dst, vert(a, ppp, tw, th), vert(b, ppp, tw, th), vert(c, ppp, tw, th), tex, area);
                    }
                }
                Primitive::Callback(cb) => match layer_of(cb) {
                    Some(Layer::Begin) => {
                        let lr = IRect::from_points(cb.rect, ppp);
                        // One extra pixel left / above: the sub-pixel shift reads from there.
                        let area = IRect::new(d.x0 - 1, d.y0 - 1, d.x1, d.y1).intersect(&lr);
                        if area.is_empty() {
                            layer = Some((lr, area));
                            continue;
                        }
                        let n = ((lr.x1 - lr.x0) * (lr.y1 - lr.y0)) as usize;
                        if self.layer.len() < n {
                            self.layer.resize(n, 0);
                        }
                        let lw = (lr.x1 - lr.x0) as usize;
                        for y in area.y0..area.y1 {
                            let row = (y - lr.y0) as usize * lw;
                            self.layer[row + (area.x0 - lr.x0) as usize..row + (area.x1 - lr.x0) as usize].fill(0);
                        }
                        layer = Some((lr, area));
                    }
                    Some(Layer::End { fade, shift, opacity }) => {
                        if let Some((lr, area)) = layer.take()
                            && !area.is_empty()
                        {
                            let fade = fade.map(|f| f * ppp);
                            composite(t, &self.layer, lr, clip, fade, shift, opacity);
                        }
                    }
                    None => {}
                },
                Primitive::Clear(r) => {
                    let r = IRect::from_points(*r, ppp).intersect(&clip);
                    for y in r.y0..r.y1.max(r.y0) {
                        let row = y as usize * t.w;
                        t.px[row + r.x0 as usize..row + r.x1 as usize].fill(0);
                    }
                }
            }
        }
    }
}

/// Composite the layer `src` (covering `lr`) onto the target inside `clip`.
fn composite(t: &mut Target, src: &[u32], lr: IRect, clip: IRect, fade: [f32; 4], shift: [f32; 2], opacity: f32) {
    let r = clip.intersect(&lr);
    if r.is_empty() || opacity <= 0.0 {
        return;
    }
    let lw = (lr.x1 - lr.x0) as usize;
    let (sx, sy) = (shift[0].clamp(0.0, 0.999), shift[1].clamp(0.0, 0.999));
    let get = |x: i32, y: i32| -> [f32; 4] {
        if x < lr.x0 || y < lr.y0 || x >= lr.x1 || y >= lr.y1 {
            return [0.0; 4];
        }
        let p = src[(y - lr.y0) as usize * lw + (x - lr.x0) as usize];
        [((p >> 16) & 255) as f32, ((p >> 8) & 255) as f32, (p & 255) as f32, (p >> 24) as f32]
    };
    let ramp = |d: f32, len: f32| if len <= 0.0 { 1.0 } else { (d / len).clamp(0.0, 1.0) };
    let smooth = |v: f32| v * v * (3.0 - 2.0 * v);
    for y in r.y0..r.y1 {
        let cy = y as f32 + 0.5;
        let my = smooth(ramp(cy - lr.y0 as f32, fade[2])) * smooth(ramp(lr.y1 as f32 - cy, fade[3])) * opacity;
        if my <= 0.0 {
            continue;
        }
        let row = y as usize * t.w;
        for x in r.x0..r.x1 {
            let cx = x as f32 + 0.5;
            let m = my * smooth(ramp(cx - lr.x0 as f32, fade[0])) * smooth(ramp(lr.x1 as f32 - cx, fade[1]));
            if m <= 0.0 {
                continue;
            }
            let mut s = get(x, y);
            if sx > 0.0 {
                let l = get(x - 1, y);
                for i in 0..4 {
                    s[i] = s[i] * (1.0 - sx) + l[i] * sx;
                }
            }
            if sy > 0.0 {
                let mut u = get(x, y - 1);
                if sx > 0.0 {
                    let ul = get(x - 1, y - 1);
                    for i in 0..4 {
                        u[i] = u[i] * (1.0 - sx) + ul[i] * sx;
                    }
                }
                for i in 0..4 {
                    s[i] = s[i] * (1.0 - sy) + u[i] * sy;
                }
            }
            if s[3] <= 0.0 {
                continue;
            }
            let px = &mut t.px[row + x as usize];
            blend_f(px, [s[0] * m, s[1] * m, s[2] * m, s[3] * m]);
        }
    }
}

/// A destination buffer with its origin in target coordinates.
struct Dst<'a> {
    px: &'a mut [u32],
    w: usize,
    ox: i32,
    oy: i32,
}

#[derive(Clone, Copy)]
struct V {
    x: f32,
    y: f32,
    u: f32,
    v: f32,
    c: [f32; 4],
}

fn vert(v: &Vertex, ppp: f32, tw: f32, th: f32) -> V {
    V {
        x: v.pos.x * ppp,
        y: v.pos.y * ppp,
        // texel space, so texel centres are at +0.5
        u: v.uv.x * tw,
        v: v.uv.y * th,
        c: [v.color.r() as f32, v.color.g() as f32, v.color.b() as f32, v.color.a() as f32],
    }
}

#[inline]
fn edge(ax: f32, ay: f32, bx: f32, by: f32, px: f32, py: f32) -> f32 {
    (bx - ax) * (py - ay) - (by - ay) * (px - ax)
}

/// `edge` evaluated from a canonical end point, so the edge shared by two triangles gives
/// exactly opposite values in both (no double-blended or missing pixels along it).
#[inline]
fn edge_c(ax: f32, ay: f32, bx: f32, by: f32, px: f32, py: f32) -> f32 {
    if (ax, ay) <= (bx, by) { edge(ax, ay, bx, by, px, py) } else { -edge(bx, by, ax, ay, px, py) }
}

/// Top-left fill rule for a counter-clockwise (positive area, y down) triangle edge a→b.
#[inline]
fn owns_edge(ax: f32, ay: f32, bx: f32, by: f32) -> bool {
    let (dx, dy) = (bx - ax, by - ay);
    (dy == 0.0 && dx > 0.0) || dy < 0.0
}

impl Texture {
    #[inline]
    fn texel(&self, x: isize, y: isize) -> [f32; 4] {
        let x = x.clamp(0, self.w as isize - 1) as usize;
        let y = y.clamp(0, self.h as isize - 1) as usize;
        let c = self.px[y * self.w + x];
        [c.r() as f32, c.g() as f32, c.b() as f32, c.a() as f32]
    }

    #[inline]
    fn sample(&self, u: f32, v: f32) -> [f32; 4] {
        if self.w == 0 || self.h == 0 {
            return [255.0; 4];
        }
        if !self.linear {
            return self.texel(floor_i(u) as isize, floor_i(v) as isize);
        }
        let fx = u - 0.5;
        let fy = v - 0.5;
        let x0 = floor_i(fx) as f32;
        let y0 = floor_i(fy) as f32;
        let (tx, ty) = (fx - x0, fy - y0);
        let (xa, ya) = (x0 as isize, y0 as isize);
        let (c00, c10, c01, c11) = (self.texel(xa, ya), self.texel(xa + 1, ya), self.texel(xa, ya + 1), self.texel(xa + 1, ya + 1));
        let mut out = [0.0; 4];
        for i in 0..4 {
            let top = c00[i] + (c10[i] - c00[i]) * tx;
            let bot = c01[i] + (c11[i] - c01[i]) * tx;
            out[i] = top + (bot - top) * ty;
        }
        out
    }
}

/// Linear attribute over the triangle: value at pixel centre (x, y) = `base + dx·x + dy·y`.
#[derive(Clone, Copy, Default)]
struct Plane {
    base: f32,
    dx: f32,
    dy: f32,
}

impl Plane {
    fn new(a: (f32, f32, f32), b: (f32, f32, f32), c: (f32, f32, f32), inv_area: f32) -> Self {
        // Barycentric weights' gradients.
        let dx = ((b.1 - c.1) * a.2 + (c.1 - a.1) * b.2 + (a.1 - b.1) * c.2) * inv_area;
        let dy = ((c.0 - b.0) * a.2 + (a.0 - c.0) * b.2 + (b.0 - a.0) * c.2) * inv_area;
        Plane { base: a.2 - dx * a.0 - dy * a.1, dx, dy }
    }
    #[inline]
    fn at(&self, x: f32, y: f32) -> f32 {
        self.base + self.dx * x + self.dy * y
    }
}

fn fill_triangle(dst: &mut Dst, a: V, b: V, c: V, tex: Option<&Texture>, clip: IRect) {
    let (mut b, mut c) = (b, c);
    let mut area = edge(a.x, a.y, b.x, b.y, c.x, c.y);
    if area.abs() < 1e-6 {
        return;
    }
    if area < 0.0 {
        std::mem::swap(&mut b, &mut c);
        area = -area;
    }
    let x0 = floor_i(a.x.min(b.x).min(c.x)).max(clip.x0);
    let y0 = floor_i(a.y.min(b.y).min(c.y)).max(clip.y0);
    let x1 = (ceil_i(a.x.max(b.x).max(c.x)) + 1).min(clip.x1);
    let y1 = (ceil_i(a.y.max(b.y).max(c.y)) + 1).min(clip.y1);
    if x0 >= x1 || y0 >= y1 {
        return;
    }
    let edges = [(b.x, b.y, c.x, c.y), (c.x, c.y, a.x, a.y), (a.x, a.y, b.x, b.y)];
    let owns = edges.map(|(ax, ay, bx, by)| owns_edge(ax, ay, bx, by));
    let inside = |px: f32, py: f32| -> bool {
        for (i, &(ax, ay, bx, by)) in edges.iter().enumerate() {
            let e = edge_c(ax, ay, bx, by, px, py);
            if e < 0.0 || (e == 0.0 && !owns[i]) {
                return false;
            }
        }
        true
    };

    let inv = 1.0 / area;
    let flat_col = a.c == b.c && b.c == c.c;
    let flat_uv = a.u == b.u && b.u == c.u && a.v == b.v && b.v == c.v;
    let flat_tex = flat_uv.then(|| match tex {
        Some(t) => t.sample(a.u, a.v),
        None => [255.0; 4],
    });

    // Constant source colour (most pixels: backgrounds, bars).
    let solid = match flat_tex {
        Some(t) if flat_col => Some(pack([
            a.c[0] * t[0] / 255.0,
            a.c[1] * t[1] / 255.0,
            a.c[2] * t[2] / 255.0,
            a.c[3] * t[3] / 255.0,
        ])),
        _ => None,
    };
    if solid == Some(0) {
        return;
    }
    let pl = |f: fn(&V) -> f32| Plane::new((a.x, a.y, f(&a)), (b.x, b.y, f(&b)), (c.x, c.y, f(&c)), inv);
    let col = if flat_col { None } else { Some([pl(|v| v.c[0]), pl(|v| v.c[1]), pl(|v| v.c[2]), pl(|v| v.c[3])]) };
    let (pu, pv) = (pl(|v| v.u), pl(|v| v.v));
    // Texel-aligned (text, icons drawn 1:1): fetch texels directly, no filtering.
    let tex_varying = !flat_uv && tex.is_some();
    let aligned = tex_varying && {
        let near = |x: f32, v: f32| (x - v).abs() < 1e-3;
        let (u0, v0) = (pu.at(x0 as f32 + 0.5, y0 as f32 + 0.5), pv.at(x0 as f32 + 0.5, y0 as f32 + 0.5));
        near(pu.dx, 1.0) && near(pu.dy, 0.0) && near(pv.dx, 0.0) && near(pv.dy, 1.0)
            && on_texel_centre(u0)
            && on_texel_centre(v0)
    };

    for y in y0..y1 {
        let py = y as f32 + 0.5;
        // Where the row crosses each edge (left / right bounds), then exact tests at the ends.
        let (mut lo, mut hi) = (x0 as f32, x1 as f32);
        let mut empty = false;
        for (i, &(ax, ay, bx, by)) in edges.iter().enumerate() {
            let dy = by - ay;
            if dy == 0.0 {
                // Horizontal edge: the row is inside, outside, or exactly on it.
                let e = (bx - ax) * (py - ay);
                if e < 0.0 || (e == 0.0 && !owns[i]) {
                    empty = true;
                }
                continue;
            }
            let xc = ax + (py - ay) * (bx - ax) / dy;
            if dy < 0.0 {
                lo = lo.max(xc);
            } else {
                hi = hi.min(xc);
            }
        }
        if empty || lo > hi + 0.02 {
            continue;
        }
        // First / last pixel centres in [lo, hi], with a little tolerance either way.
        let mut sx = ceil_i(lo - 0.52).max(x0);
        let mut ex = floor_i(hi - 0.48).min(x1 - 1);
        while sx <= ex && !inside(sx as f32 + 0.5, py) {
            sx += 1;
        }
        while ex >= sx && !inside(ex as f32 + 0.5, py) {
            ex -= 1;
        }
        if sx > ex {
            continue;
        }
        let row = (y - dst.oy) as usize * dst.w;
        let span = &mut dst.px[row + (sx - dst.ox) as usize..=row + (ex - dst.ox) as usize];
        if let Some(s) = solid {
            blend_span(span, s);
            continue;
        }
        let fx = sx as f32 + 0.5;
        let mut cc = match &col {
            Some(p) => [p[0].at(fx, py), p[1].at(fx, py), p[2].at(fx, py), p[3].at(fx, py)],
            None => a.c,
        };
        let dc = match &col {
            Some(p) => [p[0].dx, p[1].dx, p[2].dx, p[3].dx],
            None => [0.0; 4],
        };
        let (mut u, mut v) = (pu.at(fx, py), pv.at(fx, py));
        if aligned && let Some(t) = tex {
            // Integer texel walk along the row.
            let ty = (floor_i(v) as isize).clamp(0, t.h as isize - 1) as usize;
            let mut tx = floor_i(u) as isize;
            let trow = &t.px[ty * t.w..(ty + 1) * t.w];
            if col.is_none() {
                let k = pack(cc);
                for d in span.iter_mut() {
                    let tc = trow[tx.clamp(0, t.w as isize - 1) as usize];
                    tint_over(d, k, tc);
                    tx += 1;
                }
                continue;
            }
            for d in span.iter_mut() {
                let tc = trow[tx.clamp(0, t.w as isize - 1) as usize];
                if tc.a() != 0 {
                    let s = [
                        cc[0] * tc.r() as f32 * (1.0 / 255.0),
                        cc[1] * tc.g() as f32 * (1.0 / 255.0),
                        cc[2] * tc.b() as f32 * (1.0 / 255.0),
                        cc[3] * tc.a() as f32 * (1.0 / 255.0),
                    ];
                    blend_f(d, s);
                }
                tx += 1;
                for i in 0..4 {
                    cc[i] += dc[i];
                }
            }
            continue;
        }
        for d in span.iter_mut() {
            let t = match flat_tex {
                Some(t) => t,
                None => match tex {
                    Some(t) => t.sample(u, v),
                    None => [255.0; 4],
                },
            };
            let s = [
                cc[0] * t[0] * (1.0 / 255.0),
                cc[1] * t[1] * (1.0 / 255.0),
                cc[2] * t[2] * (1.0 / 255.0),
                cc[3] * t[3] * (1.0 / 255.0),
            ];
            blend_f(d, s);
            u += pu.dx;
            v += pv.dx;
            for i in 0..4 {
                cc[i] += dc[i];
            }
        }
    }
}

/// An axis-aligned rectangle with one colour and an axis-aligned texture mapping (vertices:
/// left-top, right-top, left-bottom, right-bottom). Returns false if `q` isn't one.
fn fill_quad(dst: &mut Dst, q: &[Vertex], ppp: f32, tw: f32, th: f32, tex: Option<&Texture>, clip: IRect) -> bool {
    let (lt, rt, lb, rb) = (&q[0], &q[1], &q[2], &q[3]);
    let rect = lt.pos.y == rt.pos.y
        && lb.pos.y == rb.pos.y
        && lt.pos.x == lb.pos.x
        && rt.pos.x == rb.pos.x
        && lt.uv.y == rt.uv.y
        && lb.uv.y == rb.uv.y
        && lt.uv.x == lb.uv.x
        && rt.uv.x == rb.uv.x
        && lt.color == rt.color
        && lt.color == lb.color
        && lt.color == rb.color
        && lt.pos.x < rt.pos.x
        && lt.pos.y < lb.pos.y;
    if !rect {
        return false;
    }
    if lt.color.a() == 0 {
        return true;
    }
    let (fx0, fy0, fx1, fy1) = (lt.pos.x * ppp, lt.pos.y * ppp, rb.pos.x * ppp, rb.pos.y * ppp);
    // Pixels whose centre is inside [x0, x1) × [y0, y1).
    let x0 = ceil_i(fx0 - 0.5).max(clip.x0);
    let x1 = ceil_i(fx1 - 0.5).min(clip.x1);
    let y0 = ceil_i(fy0 - 0.5).max(clip.y0);
    let y1 = ceil_i(fy1 - 0.5).min(clip.y1);
    if x0 >= x1 || y0 >= y1 {
        return true;
    }
    let c = lt.color;
    let cc = [c.r() as f32, c.g() as f32, c.b() as f32, c.a() as f32];
    let (u0, u1, v0, v1) = (lt.uv.x * tw, rb.uv.x * tw, lt.uv.y * th, rb.uv.y * th);
    let du = (u1 - u0) / (fx1 - fx0);
    let dv = (v1 - v0) / (fy1 - fy0);
    let u_at = |x: i32| u0 + (x as f32 + 0.5 - fx0) * du;
    let v_at = |y: i32| v0 + (y as f32 + 0.5 - fy0) * dv;
    let near = |a: f32, b: f32| (a - b).abs() < 1e-3;
    let flat = u0 == u1 && v0 == v1;
    let Some(t) = tex else {
        let s = pack(cc);
        for y in y0..y1 {
            let row = (y - dst.oy) as usize * dst.w;
            blend_span(&mut dst.px[row + (x0 - dst.ox) as usize..row + (x1 - dst.ox) as usize], s);
        }
        return true;
    };
    if flat {
        let tc = t.sample(u0, v0);
        let s = pack([cc[0] * tc[0] / 255.0, cc[1] * tc[1] / 255.0, cc[2] * tc[2] / 255.0, cc[3] * tc[3] / 255.0]);
        for y in y0..y1 {
            let row = (y - dst.oy) as usize * dst.w;
            blend_span(&mut dst.px[row + (x0 - dst.ox) as usize..row + (x1 - dst.ox) as usize], s);
        }
        return true;
    }
    let aligned = near(du, 1.0) && near(dv, 1.0) && on_texel_centre(u_at(x0)) && on_texel_centre(v_at(y0));
    let k = [cc[0] / 255.0, cc[1] / 255.0, cc[2] / 255.0, cc[3] / 255.0];
    for y in y0..y1 {
        let row = (y - dst.oy) as usize * dst.w;
        let span = &mut dst.px[row + (x0 - dst.ox) as usize..row + (x1 - dst.ox) as usize];
        let v = v_at(y);
        if aligned {
            let ty = (floor_i(v) as isize).clamp(0, t.h as isize - 1) as usize;
            let tx0 = floor_i(u_at(x0)) as isize;
            let trow = &t.px[ty * t.w..(ty + 1) * t.w];
            let kc = pack(cc);
            if tx0 >= 0 && tx0 as usize + span.len() <= t.w {
                for (d, tc) in span.iter_mut().zip(&trow[tx0 as usize..]) {
                    tint_over(d, kc, *tc);
                }
            } else {
                for (i, d) in span.iter_mut().enumerate() {
                    tint_over(d, kc, trow[(tx0 + i as isize).clamp(0, t.w as isize - 1) as usize]);
                }
            }
        } else {
            let mut u = u_at(x0);
            for d in span.iter_mut() {
                let tc = t.sample(u, v);
                blend_f(d, [k[0] * tc[0], k[1] * tc[1], k[2] * tc[2], k[3] * tc[3]]);
                u += du;
            }
        }
    }
    true
}

/// `floor` / `ceil` without a libm call (the default x86-64 target has no SSE4.1 `roundss`).
fn on_texel_centre(t: f32) -> bool {
    let f = (t - 0.5) - floor_i(t - 0.5) as f32;
    !(1e-3..=1.0 - 1e-3).contains(&f)
}

#[inline]
fn floor_i(x: f32) -> i32 {
    let i = x as i32;
    if (i as f32) > x { i - 1 } else { i }
}

#[inline]
fn ceil_i(x: f32) -> i32 {
    let i = x as i32;
    if (i as f32) < x { i + 1 } else { i }
}

/// Packed premultiplied tint `k` × texel `t`, blended over `d` (integer maths).
#[inline]
fn tint_over(d: &mut u32, k: u32, t: Color32) {
    let ta = t.a() as u32;
    if ta == 0 {
        return;
    }
    let m = |kc: u32, tc: u32| (kc * tc + 128 + ((kc * tc + 128) >> 8)) >> 8;
    let a = m(k >> 24, ta);
    if a == 0 {
        return;
    }
    let r = m((k >> 16) & 255, t.r() as u32).min(a);
    let g = m((k >> 8) & 255, t.g() as u32).min(a);
    let b = m(k & 255, t.b() as u32).min(a);
    let s = (a << 24) | (r << 16) | (g << 8) | b;
    *d = if a == 255 { s } else { s.wrapping_add(scale(*d, 255 - a)) };
}

/// Premultiplied float colour → packed `0xAARRGGBB` (colour channels never above alpha).
#[inline]
fn pack(s: [f32; 4]) -> u32 {
    let a = (s[3] + 0.5).clamp(0.0, 255.0) as u32;
    let o = |v: f32| ((v + 0.5).clamp(0.0, 255.0) as u32).min(a);
    (a << 24) | (o(s[0]) << 16) | (o(s[1]) << 8) | o(s[2])
}

/// dst × (255 − a) / 255 for all four channels at once (exact rounding).
#[inline]
fn scale(d: u32, inv: u32) -> u32 {
    let mut rb = (d & 0x00FF_00FF) * inv + 0x0080_0080;
    rb = ((rb + ((rb >> 8) & 0x00FF_00FF)) >> 8) & 0x00FF_00FF;
    let mut ag = ((d >> 8) & 0x00FF_00FF) * inv + 0x0080_0080;
    ag = (ag + ((ag >> 8) & 0x00FF_00FF)) & 0xFF00_FF00;
    rb | ag
}

/// Premultiplied "over" of one packed colour onto a span. Written as 16-byte blocks of
/// 8-bit lanes so it vectorises with plain SSE2 (16-bit multiplies).
#[inline]
fn blend_span(span: &mut [u32], s: u32) {
    let a = s >> 24;
    if a == 255 {
        span.fill(s);
        return;
    }
    let inv = (255 - a) as u16;
    let sb = s.to_le_bytes();
    let mut pat = [0u8; 16];
    for (i, p) in pat.iter_mut().enumerate() {
        *p = sb[i & 3];
    }
    // SAFETY: u32 → 4 × u8 view of the same memory (alignment of u8 is 1).
    let bytes = unsafe { std::slice::from_raw_parts_mut(span.as_mut_ptr().cast::<u8>(), span.len() * 4) };
    let mut blocks = bytes.chunks_exact_mut(16);
    for blk in &mut blocks {
        for i in 0..16 {
            let t = blk[i] as u16 * inv + 128;
            blk[i] = pat[i].wrapping_add(((t + (t >> 8)) >> 8) as u8);
        }
    }
    for (i, b) in blocks.into_remainder().iter_mut().enumerate() {
        let t = *b as u16 * inv + 128;
        *b = pat[i & 3].wrapping_add(((t + (t >> 8)) >> 8) as u8);
    }
}

/// Premultiplied "over": dst = src + dst × (1 − src.a).
#[inline]
fn blend_f(d: &mut u32, s: [f32; 4]) {
    let s = pack(s);
    if s == 0 {
        return;
    }
    let a = s >> 24;
    *d = if a == 255 { s } else { s.wrapping_add(scale(*d, 255 - a)) };
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scale_exact() {
        for d in [0u32, 0xFFFF_FFFF, 0x80FF_7F01, 0x1234_5678] {
            for inv in [0u32, 1, 127, 254, 255] {
                let got = scale(d, inv);
                for sh in [0, 8, 16, 24] {
                    let c = (d >> sh) & 255;
                    let want = (c * inv + 127) / 255;
                    let g = (got >> sh) & 255;
                    assert!(g.abs_diff(want) <= 1, "d={d:x} inv={inv} sh={sh} got={g} want={want}");
                }
            }
        }
    }
}
