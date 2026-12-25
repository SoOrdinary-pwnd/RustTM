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
mod menu;
mod menu_ui;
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
mod lang;
mod link;
mod mixer;
mod preview;
mod preview_ui;
pub(crate) mod traffic;
mod wifi;
mod wifi_xml;
mod wins;

/// Entry point for `rusttm.exe --background`. Blocks until the companion exits.
pub fn run() {
    host::run();
}

/// Started by the sign-in task (sys/signin_task.rs), possibly before the desktop is there: wait
/// for it. False = not needed (turned off, or running already), end.
pub fn at_sign_in() -> bool {
    use std::time::{Duration, Instant};
    use windows::Win32::UI::WindowsAndMessaging::{FindWindowW, GetShellWindow, IsWindowVisible};
    use windows::core::{PCWSTR, w};
    if !config::start_with_windows() || config::startup_disabled() || !config::Config::load().background {
        return false;
    }
    let start = Instant::now();
    while start.elapsed() < Duration::from_secs(60) {
        // The Run entry was quicker (its dock hides the taskbar we'd be waiting for).
        if crate::sys::companion::is_running() {
            return false;
        }
        let ready = unsafe {
            !GetShellWindow().is_invalid() && FindWindowW(w!("Shell_TrayWnd"), PCWSTR::null()).is_ok_and(|h| IsWindowVisible(h).as_bool())
        };
        if ready {
            // The taskbar is there but still reading its settings, which the dock remembers.
            std::thread::sleep(Duration::from_millis(500));
            break;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    true
}

/// The options of the island, dock and mini monitor, shown on tabs of the main app's Settings
/// page. They are stored by the companion itself (`%APPDATA%\RustTM\companion.toml`) and reach
/// a running companion at once.
pub use settings::{Part as SettingsPart, ui as settings_ui, wants_picker};

/// Call once when the main window starts: launches the companion if "Keep running in the
/// background" is on and it isn't running yet. Cheap (a mutex check) when it already runs.
#[allow(dead_code)] // wired up by the main window (ui::RustTm::new)
pub fn autostart() {
    if config::Config::load().background {
        crate::sys::companion::start();
    }
}

/// What the dock needs from Windows: the installed apps, their icons and programs.
#[cfg(test)]
pub fn selftest() {
    wifi::selftest();
    link::selftest();
    lang::selftest();
    mixer::selftest();
    traffic::selftest();
    let l = apps::installed_apps();
    let icons = l.iter().filter(|a| apps::icon(&a.target, 48).is_some()).count();
    let programs: Vec<_> = l.iter().filter_map(|a| apps::program_of(&a.target)).collect();
    println!("apps: {}, with an icon: {icons}, with a program: {}", l.len(), programs.len());
    assert!(l.len() > 20 && icons * 10 >= l.len() * 9 && programs.len() > 5);
    for p in wins::taskbar_pins() {
        println!("taskbar pin: {} (file {:?})", p.name, host::file_of(&p.target).is_some());
    }
}
