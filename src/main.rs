// No console window in release builds.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

#[cfg(not(windows))]
compile_error!("RustTM is a Windows application. Build it on Windows (target x86_64-pc-windows-msvc).");

mod collector;
mod companion;
mod gaming;
mod history;
mod model;
mod settings;
mod setup;
mod sys;
mod ui;

const TITLE: &str = "RustTM";

mod crashlog;
#[cfg(test)]
mod selftest;

fn main() -> eframe::Result {
    crashlog::install("RustTM");
    // Installer / uninstaller jobs (--setup, --setup-admin, --uninstall): do it and exit.
    if let Some(code) = setup::run_cli() {
        std::process::exit(code);
    }
    // Brings Windows' taskbar back if the companion (and its dock) ever dies.
    if let Some(code) = sys::taskbar::run_guard() {
        std::process::exit(code);
    }
    // Elevated helper for "Replace Task Manager": do that one job and exit (no window).
    if let Some(code) = sys::taskmgr_hook::run_cli() {
        std::process::exit(code);
    }
    // One-shot launches (jump list --mini / --island, elevated --clean-temp): do it and exit.
    if let Some(code) = sys::launch_args::run_cli() {
        std::process::exit(code);
    }
    // Background companion: tray icon, Dynamic Island, mini monitor (separate light process).
    if std::env::args().any(|a| a == "--background") {
        if std::env::args().any(|a| a == sys::signin_task::FLAG) && !companion::at_sign_in() {
            return Ok(());
        }
        companion::run();
        return Ok(());
    }
    // "Always run as administrator": hand this launch to the elevated scheduled task (no UAC
    // prompt), or, when started by that task, continue with the original arguments.
    if let Some(code) = sys::admin_task::handle_launch(settings::Settings::load().always_admin) {
        std::process::exit(code);
    }
    // Second launch just focuses the running window.
    // For developers: with RUSTTM_TEST_COPY set, a fresh build opens beside the installed one.
    let _guard = if std::env::var_os("RUSTTM_TEST_COPY").is_some() {
        None
    } else {
        let g = sys::instance::acquire(TITLE, std::env::args().any(|a| a == "--elevated"));
        if g.is_none() {
            return Ok(());
        }
        g
    };
    // A new version was downloaded (only with automatic updates on): install it before opening.
    // Not at sign-in, where nobody asked for RustTM.
    if settings::Settings::load().auto_update && !sys::launch_args::start_minimized() && sys::update::install() {
        return Ok(());
    }
    if sys::taskbar::hidden() && !sys::companion::is_running() {
        sys::taskbar::restore();
    }
    // At sign-in (Run entry "rusttm.exe --minimized"): start as a taskbar button, no focus steal.
    let minimized = sys::launch_args::start_minimized();

    // Renderer: OpenGL (glow) by default — it needs far less memory than wgpu/DirectX 12
    // (roughly 100 MB less with the NVIDIA driver). Only the Windows Mica theme uses wgpu,
    // because the real Mica backdrop needs a DirectComposition surface that keeps alpha.
    let mica = settings::Settings::load().theme == settings::ThemeChoice::Mica;
    // If this renderer can't start (no OpenGL on a basic display driver, Remote Desktop or
    // some VMs; no DirectX 12 / Vulkan for Mica), we relaunch once with the other one.
    let fallback = std::env::var_os(RENDERER_FALLBACK).is_some();
    let use_wgpu = mica != fallback;
    let mut options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title(TITLE)
            .with_inner_size([1280.0, 800.0])
            .with_min_inner_size([900.0, 560.0])
            .with_transparent(mica && use_wgpu)
            .with_active(!minimized)
            .with_icon(std::sync::Arc::new(ui::logo::icon_data())),
        renderer: if use_wgpu { eframe::Renderer::Wgpu } else { eframe::Renderer::Glow },
        ..Default::default()
    };
    options.wgpu_options.present_above_child_windows = mica && use_wgpu;
    let result = eframe::run_native(
        TITLE,
        options,
        Box::new(move |cc| {
            // Taskbar / Alt+Tab icons from the exe resource, and --minimized.
            setup::after_window_created(cc, minimized);
            Ok(Box::new(ui::RustTm::new(cc)))
        }),
    );
    if let Err(e) = &result {
        // Only start-up failures get here (the window never opened).
        drop(_guard);
        if !fallback
            && let Ok(exe) = std::env::current_exe()
            && std::process::Command::new(exe).args(std::env::args_os().skip(1)).env(RENDERER_FALLBACK, "1").spawn().is_ok()
        {
            return Ok(());
        }
        crashlog::fatal(&format!(
            "The window could not be created with either graphics renderer (OpenGL or DirectX).\n\n{e}\n\nUpdating the graphics driver usually fixes this."
        ));
    }
    result
}

/// Set on the relaunch that tries the other renderer.
const RENDERER_FALLBACK: &str = "RUSTTM_RENDERER_FALLBACK";
