//! Background companion process (`rusttm.exe --background`): tray icon, Dynamic Island and
//! mini monitor. Runs separately from the main window, so closing RustTM frees all of its
//! memory and GPU while the companion keeps running.
//!
//! Lightweight by design: no GPU device or OpenGL/D3D context at all. The two small windows
//! are drawn by egui on the CPU (`raster.rs`) into per-pixel-alpha layered windows, and are
//! repainted only when something visible changes (once a second for the numbers, on song /
//! lyric line changes) — and while animating, once per vblank at the monitor's refresh rate
//! (`pacer.rs`). Only changed pixels are redrawn. Hidden windows are destroyed, not just hidden.

mod anim;
mod apps;
pub mod config;
mod clips;
mod controls;
mod dock;
mod dock_ui;
mod drop;
mod fonts;
mod genie;
mod glass;
mod glyphs;
mod host;
mod hub;
mod hub_host;
pub mod index;
mod icons;
mod island;
pub mod launch;
mod look;
mod lyrics;
mod media;
mod mini;
mod net;
mod pacer;
mod pages;
mod place;
mod power;
mod raster;
mod reminders;
mod search;
mod settings;
mod shapes;
mod start;
mod start_ui;
mod state;
mod stats;
mod surface;
mod tasks;
mod text;
mod tools;
mod weather;
mod wins;

/// Entry point for `rusttm.exe --background`. Blocks until the companion exits.
pub fn run() {
    host::run();
}

/// Settings UI for the island / mini monitor / background mode, shown inside
/// the main app's Settings page. Settings are stored by the companion itself
/// (`%APPDATA%\RustTM\companion.toml`) and reach a running companion at once.
pub fn settings_ui(ui: &mut egui::Ui) {
    settings::ui(ui);
}

/// Call once when the main window starts: launches the companion if "Keep running in the
/// background" is on and it isn't running yet. Cheap (a mutex check) when it already runs.
#[allow(dead_code)] // wired up by the main window (ui::RustTm::new)
pub fn autostart() {
    if config::Config::load().background {
        crate::sys::companion::start();
    }
}
