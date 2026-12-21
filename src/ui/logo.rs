//! The RustTM logo (same drawing as build.rs uses for the exe icon): a rounded
//! slate tile with four rust-orange bars. Generated at runtime, no binary assets.

use egui::{ColorImage, TextureHandle, TextureOptions};

/// Straight-alpha RGBA, `n`×`n`, supersampled 4×4 for smooth edges.
pub fn rgba(n: usize) -> Vec<u8> {
    let mut px = vec![0u8; n * n * 4];
    let ss = 4;
    for y in 0..n {
        for x in 0..n {
            let (mut r, mut g, mut b, mut a) = (0f32, 0f32, 0f32, 0f32);
            for sy in 0..ss {
                for sx in 0..ss {
                    let u = (x as f32 + (sx as f32 + 0.5) / ss as f32) / n as f32;
                    let v = (y as f32 + (sy as f32 + 0.5) / ss as f32) / n as f32;
                    if let Some((cr, cg, cb)) = sample(u, v) {
                        r += cr;
                        g += cg;
                        b += cb;
                        a += 1.0;
                    }
                }
            }
            let i = (y * n + x) * 4;
            if a > 0.0 {
                px[i] = (r / a) as u8;
                px[i + 1] = (g / a) as u8;
                px[i + 2] = (b / a) as u8;
                px[i + 3] = (a / (ss * ss) as f32 * 255.0) as u8;
            }
        }
    }
    px
}

fn sample(u: f32, v: f32) -> Option<(f32, f32, f32)> {
    // Rounded square, radius 0.22, inset 0.04.
    let (inset, rad) = (0.04, 0.22);
    let qx = ((u - 0.5).abs() - (0.5 - inset - rad)).max(0.0);
    let qy = ((v - 0.5).abs() - (0.5 - inset - rad)).max(0.0);
    if qx * qx + qy * qy > rad * rad {
        return None;
    }
    // Bars (x0, top) in unit space, bottom at 0.80, width 0.13.
    let bars = [(0.17, 0.52), (0.35, 0.34), (0.53, 0.58), (0.71, 0.22)];
    for (bx, top) in bars {
        if u >= bx && u < bx + 0.13 && v >= top && v < 0.80 {
            // Orange → amber vertical gradient.
            let t = (v - top) / (0.80 - top);
            return Some((247.0 - 20.0 * t, 140.0 - 30.0 * t, 60.0 - 10.0 * t));
        }
    }
    // Tile: deep slate gradient.
    let t = (u + v) * 0.5;
    Some((30.0 + 14.0 * (1.0 - t), 32.0 + 12.0 * (1.0 - t), 44.0 + 20.0 * (1.0 - t)))
}

/// Window / taskbar icon.
pub fn icon_data() -> egui::IconData {
    let n = 64;
    egui::IconData { rgba: rgba(n), width: n as u32, height: n as u32 }
}

/// Small texture for the sidebar header (48 px: sharp up to 200 % scaling).
pub fn texture(ctx: &egui::Context) -> TextureHandle {
    let n = 48;
    let img = ColorImage::from_rgba_unmultiplied([n, n], &rgba(n));
    ctx.load_texture("rusttm_logo", img, TextureOptions::LINEAR)
}
