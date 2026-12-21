//! Exe icon textures (loaded by the exeinfo worker, uploaded here on first use).
//!
//! Memory: icons are small (20 px), the CPU copy is dropped once the texture is on the GPU,
//! and textures of programs that are no longer running are freed by `prune`.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use egui::{Color32, Rect, Sense, TextureHandle, TextureOptions, Ui, vec2};

use crate::model::Snapshot;
use crate::sys::exeinfo::{self, Icon};

struct Entry {
    tex: Option<TextureHandle>,
    used: Instant,
}

#[derive(Default)]
pub struct Icons {
    map: HashMap<PathBuf, Entry>,
}

impl Icons {
    /// Texture for an exe, or None while loading / when it has no icon.
    pub fn get(&mut self, ctx: &egui::Context, path: &Path) -> Option<&TextureHandle> {
        if !self.map.contains_key(path) {
            let tex = match exeinfo::icon(path) {
                Icon::Pending => return None,
                Icon::Missing => None,
                Icon::Ready(img) => {
                    let img = std::sync::Arc::try_unwrap(img).unwrap_or_else(|a| (*a).clone());
                    Some(ctx.load_texture(format!("icon:{}", path.display()), img, TextureOptions::LINEAR))
                }
            };
            // The GPU has it now: the worker's copy isn't needed any more.
            exeinfo::forget_icon(path);
            self.map.insert(path.to_path_buf(), Entry { tex, used: Instant::now() });
        }
        let e = self.map.get_mut(path)?;
        e.used = Instant::now();
        e.tex.as_ref()
    }

    /// Draw an icon (or a neutral placeholder) and advance the layout.
    pub fn show(&mut self, ui: &mut Ui, path: Option<&Path>, size: f32) {
        let (rect, _) = ui.allocate_exact_size(vec2(size, size), Sense::hover());
        if !ui.is_rect_visible(rect) {
            return;
        }
        let tex = path.and_then(|p| self.get(ui.ctx(), p)).map(|t| t.id());
        paint(ui, rect, tex);
    }

    /// Free textures of programs that aren't running any more (and weren't drawn lately,
    /// e.g. by the usage history).
    pub fn prune(&mut self, s: &Snapshot) {
        let running: HashSet<&Path> = s.procs.iter().filter_map(|p| p.exe.as_deref()).collect();
        let keep_for = Duration::from_secs(120);
        self.map.retain(|path, e| running.contains(path.as_path()) || e.used.elapsed() < keep_for);
    }
}

pub fn paint(ui: &Ui, rect: Rect, tex: Option<egui::TextureId>) {
    match tex {
        Some(id) => {
            ui.painter().image(id, rect, Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0)), Color32::WHITE);
        }
        None => {
            // Generic "window" glyph while loading / for processes without an exe.
            let v = ui.visuals();
            let c = v.weak_text_color().gamma_multiply(0.7);
            let r = rect.shrink(1.5);
            ui.painter().rect_stroke(r, 2.0, egui::Stroke::new(1.0, c), egui::StrokeKind::Inside);
            let bar = Rect::from_min_max(r.min, egui::pos2(r.max.x, r.min.y + r.height() * 0.28));
            ui.painter().rect_filled(bar, 2.0, c);
        }
    }
}
