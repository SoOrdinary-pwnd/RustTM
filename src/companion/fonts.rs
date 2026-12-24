//! Fonts for the companion windows: Segoe UI (+ Semibold) straight from the Windows font
//! folder, Arial as fallback for Arabic presentation forms, and a CJK font only when a song
//! title actually needs one. No emoji fonts. Font files are read once and shared (Arc) by
//! both windows.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, OnceLock};

use egui::{FontData, FontDefinitions, FontFamily};

use super::look::{DISPLAY, SEMIBOLD};

fn font_dir() -> PathBuf {
    if let Ok(d) = std::env::var("RUSTTM_FONT_DIR") {
        return PathBuf::from(d);
    }
    let win = std::env::var("WINDIR").unwrap_or_else(|_| r"C:\Windows".into());
    PathBuf::from(win).join("Fonts")
}

/// The file itself as memory (shared with every other program that uses the font).
#[cfg(windows)]
fn bytes(p: &std::path::Path) -> Option<&'static [u8]> {
    crate::sys::winutil::map_file(p)
}
#[cfg(not(windows))]
fn bytes(p: &std::path::Path) -> Option<&'static [u8]> {
    std::fs::read(p).ok().map(|b| &*b.leak())
}

/// Font file bytes, cached for the life of the process.
fn load(name: &str) -> Option<Arc<FontData>> {
    static CACHE: OnceLock<Mutex<HashMap<String, Option<Arc<FontData>>>>> = OnceLock::new();
    let cache = CACHE.get_or_init(Default::default);
    let mut g = cache.lock().ok()?;
    g.entry(name.to_string())
        .or_insert_with(|| {
            Some(Arc::new(FontData::from_static(bytes(&font_dir().join(name))?)))
        })
        .clone()
}

/// A face of Segoe UI Variable (one variable font file) at the given weight / optical size.
fn variable(var: &Arc<FontData>, wght: f32, opsz: f32) -> Arc<FontData> {
    let tweak = egui::FontTweak {
        coords: egui::epaint::text::VariationCoords::new([(b"wght", wght), (b"opsz", opsz)]),
        ..Default::default()
    };
    Arc::new(FontData { font: var.font.clone(), index: var.index, tweak })
}

/// Font set for an egui context. `cjk` adds a Chinese/Japanese/Korean face.
///
/// Families: Proportional (Segoe UI Variable Text, or Segoe UI), `semibold`, and `display`
/// (Segoe UI Variable Display Semibold for big numbers; Segoe UI Semibold without it).
pub fn definitions() -> FontDefinitions {
    let regular = load("segoeui.ttf");
    let Some(regular) = regular else {
        // Not on Windows (tests) or fonts missing: egui's built-in font, same families.
        let mut d = FontDefinitions::default();
        let prop = d.families.get(&FontFamily::Proportional).cloned().unwrap_or_default();
        d.families.insert(FontFamily::Name(SEMIBOLD.into()), prop.clone());
        d.families.insert(FontFamily::Name(DISPLAY.into()), prop);
        return d;
    };
    let mut d = FontDefinitions::empty();
    let mut fallbacks = Vec::new();
    // Segoe UI stays as the first fallback: it covers more scripts than the variable face.
    d.font_data.insert("segoe".into(), regular);
    if let Some(a) = load("arial.ttf") {
        d.font_data.insert("arial".into(), a);
        fallbacks.push("arial".to_string());
    }
    for (key, file) in [
        ("cjk", "msyh.ttc"),
        ("cjk", "msyhbd.ttc"),
        ("cjk", "YuGothM.ttc"),
        ("cjk", "malgun.ttf"),
    ] {
        if let Some(f) = load(file) {
            d.font_data.insert(key.into(), f);
            fallbacks.push(key.to_string());
            break;
        }
    }
    let var = load("SegUIVar.ttf").filter(|v| !v.variation_axes().is_empty());
    let mut prop = Vec::new();
    let mut semi = Vec::new();
    let mut disp = Vec::new();
    if let Some(v) = &var {
        d.font_data.insert("var-text".into(), variable(v, 490.0, 10.5));
        d.font_data.insert("var-semibold".into(), variable(v, 660.0, 10.5));
        d.font_data.insert("var-display".into(), variable(v, 600.0, 36.0));
        prop.push("var-text".to_string());
        semi.push("var-semibold".to_string());
        disp.push("var-display".to_string());
    }
    prop.push("segoe".to_string());
    prop.extend(fallbacks.iter().cloned());
    if let Some(s) = load("seguisb.ttf") {
        d.font_data.insert("segoe-semibold".into(), s);
        semi.push("segoe-semibold".to_string());
        disp.push("segoe-semibold".to_string());
    }
    semi.extend(prop.iter().cloned());
    disp.extend(semi.iter().cloned());
    d.families.insert(FontFamily::Proportional, prop.clone());
    d.families.insert(FontFamily::Monospace, prop);
    d.families.insert(FontFamily::Name(SEMIBOLD.into()), semi);
    d.families.insert(FontFamily::Name(DISPLAY.into()), disp);
    d
}
