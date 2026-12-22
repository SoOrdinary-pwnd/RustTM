//! RustTM Setup: one window, one button. Installs RustTM for the current user (no admin) to
//! `%LOCALAPPDATA%\Programs\RustTM`, adds it to Start / the desktop / the right-click menus,
//! optionally starts it with Windows (minimized), and lists it in Settings → Apps so it can be
//! uninstalled like any other app. Everything RustTM needs is inside this one exe.

// No console window in release builds.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

#[cfg(not(windows))]
compile_error!("RustTM Setup is a Windows application. Build it on Windows (target x86_64-pc-windows-msvc).");

#[path = "../../build_icon.rs"]
mod icon;
mod install;
mod payload;
mod procs;

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::mpsc::{Receiver, channel};
use std::time::Duration;

use egui::{
    Align, Align2, Color32, CornerRadius, FontFamily, FontId, Frame, Layout, Margin, RichText, Sense, Stroke, Ui,
    vec2,
};

use install::{Existing, Options, Progress};

const BG: Color32 = Color32::from_rgb(20, 22, 28);
const CARD: Color32 = Color32::from_rgb(29, 32, 41);
const BORDER: Color32 = Color32::from_rgb(44, 48, 60);
const TEXT: Color32 = Color32::from_rgb(232, 233, 238);
const WEAK: Color32 = Color32::from_rgb(150, 156, 172);
const ACCENT: Color32 = Color32::from_rgb(247, 140, 60);
const ACCENT_HOVER: Color32 = Color32::from_rgb(255, 162, 88);
const ON_ACCENT: Color32 = Color32::from_rgb(28, 22, 18);
const GREEN: Color32 = Color32::from_rgb(90, 200, 120);
const WARN: Color32 = Color32::from_rgb(240, 182, 72);
const RED: Color32 = Color32::from_rgb(232, 84, 72);
const SEMIBOLD: &str = "semibold";

mod crashlog;

fn main() -> eframe::Result {
    crashlog::install("RustTM Setup");
    let n = 64;
    let icon_data = egui::IconData { rgba: icon::logo_rgba(n), width: n as u32, height: n as u32 };
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("RustTM Setup")
            .with_inner_size([520.0, 530.0])
            .with_resizable(false)
            .with_maximize_button(false)
            .with_icon(Arc::new(icon_data)),
        centered: true,
        ..Default::default()
    };
    eframe::run_native("RustTM Setup", options, Box::new(|cc| Ok(Box::new(App::new(cc)))))
}

enum Screen {
    Welcome,
    Options,
    Working,
    Done { exe: PathBuf },
    Failed(String),
}

struct App {
    screen: Screen,
    opts: Options,
    existing: Existing,
    hwnd: isize,
    logo: egui::TextureHandle,
    rx: Option<Receiver<Progress>>,
    step: String,
    progress: f32,
    warnings: Vec<String>,
    /// Started by RustTM's own updater: no questions, and RustTM opens again afterwards.
    auto: bool,
}

impl App {
    fn new(cc: &eframe::CreationContext<'_>) -> Self {
        use raw_window_handle::{HasWindowHandle, RawWindowHandle};
        install_fonts(&cc.egui_ctx);
        style(&cc.egui_ctx);
        let hwnd = match cc.window_handle().map(|h| h.as_raw()) {
            Ok(RawWindowHandle::Win32(w)) => w.hwnd.get(),
            _ => 0,
        };
        let n = 112;
        let img = egui::ColorImage::from_rgba_unmultiplied([n, n], &icon::logo_rgba(n));
        let logo = cc.egui_ctx.load_texture("logo", img, egui::TextureOptions::LINEAR);
        let existing = install::detect();
        let opts = install::default_options(&existing);
        let mut app = Self {
            screen: Screen::Welcome,
            opts,
            existing,
            hwnd,
            logo,
            rx: None,
            step: String::new(),
            progress: 0.0,
            warnings: Vec::new(),
            auto: false,
        };
        // Only over an existing RustTM, with the choices made back then.
        if app.existing.installed && payload::has_app() && std::env::args().any(|a| a == "--update") {
            app.auto = true;
            app.start(&cc.egui_ctx);
        }
        app
    }

    fn start(&mut self, ctx: &egui::Context) {
        let (tx, rx) = channel();
        let (opts, existing, hwnd) = (self.opts.clone(), self.existing.clone(), self.hwnd);
        let ctx2 = ctx.clone();
        std::thread::spawn(move || {
            // Wake the UI for every message.
            let (itx, irx) = channel::<Progress>();
            let fwd = std::thread::spawn(move || {
                for p in irx {
                    let _ = tx.send(p);
                    ctx2.request_repaint();
                }
            });
            install::run(opts, existing, hwnd, itx);
            let _ = fwd.join();
        });
        self.rx = Some(rx);
        self.warnings.clear();
        self.step = "Starting…".into();
        self.progress = 0.0;
        self.screen = Screen::Working;
    }

    fn poll(&mut self) {
        let Some(rx) = &self.rx else { return };
        while let Ok(p) = rx.try_recv() {
            match p {
                Progress::Step(t, f) => {
                    self.step = t;
                    self.progress = f;
                }
                Progress::Warning(w) => self.warnings.push(w),
                Progress::Done { exe } => {
                    self.progress = 1.0;
                    self.screen = Screen::Done { exe };
                }
                Progress::Failed(e) => self.screen = Screen::Failed(e),
            }
        }
        if !matches!(self.screen, Screen::Working) {
            self.rx = None;
        }
    }

    fn updating(&self) -> bool {
        self.existing.installed
    }
}

impl eframe::App for App {
    fn ui(&mut self, ui: &mut Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        self.poll();
        // Don't let the window close halfway through.
        if matches!(self.screen, Screen::Working) {
            if ctx.input(|i| i.viewport().close_requested()) {
                ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
            }
            ctx.request_repaint_after(Duration::from_millis(100));
        }
        egui::CentralPanel::default()
            .frame(Frame::new().fill(BG).inner_margin(Margin::symmetric(28, 22)))
            .show(ui, |ui| match &self.screen {
                Screen::Welcome => self.welcome(ui),
                Screen::Options => self.options(ui),
                Screen::Working => self.working(ui),
                Screen::Done { exe } => {
                    let exe = exe.clone();
                    self.done(ui, &exe)
                }
                Screen::Failed(e) => {
                    let e = e.clone();
                    self.failed(ui, &e)
                }
            });
    }
}

// ---------------- screens ----------------

impl App {
    fn header(&self, ui: &mut Ui, subtitle: &str) {
        ui.horizontal(|ui| {
            ui.add(egui::Image::new((self.logo.id(), vec2(56.0, 56.0))));
            ui.add_space(6.0);
            ui.vertical(|ui| {
                ui.add_space(4.0);
                ui.label(RichText::new("RustTM").font(FontId::new(28.0, FontFamily::Name(SEMIBOLD.into()))).color(TEXT));
                ui.label(RichText::new(subtitle).color(WEAK));
            });
        });
    }

    fn welcome(&mut self, ui: &mut Ui) {
        let ctx = ui.ctx().clone();
        let subtitle = match (&self.existing.version, self.updating()) {
            (Some(v), true) if v != install::VERSION => format!("Update {v} → {}", install::VERSION),
            (_, true) => format!("Version {} · already installed", install::VERSION),
            _ => format!("Fast task manager for Windows · v{}", install::VERSION),
        };
        self.header(ui, &subtitle);
        ui.add_space(16.0);
        card(ui, |ui| {
            for line in [
                "Processes, performance, services and startup apps",
                "Dynamic Island: song, lyrics, weather and live stats",
                "Gaming Mode, file unlocker and temp cleanup",
            ] {
                ui.horizontal(|ui| {
                    check_mark(ui, ACCENT);
                    ui.label(RichText::new(line).color(TEXT));
                });
            }
        });
        ui.add_space(10.0);
        // The startup choice right here, not only under Options.
        card(ui, |ui| {
            let o = &mut self.opts;
            ui.add(egui::Checkbox::new(&mut o.startup, RichText::new("Open RustTM when Windows starts").color(TEXT)))
                .on_hover_text("Opens minimized in the taskbar when you sign in. It never takes the focus.");
            ui.add(egui::Checkbox::new(&mut o.companion, RichText::new("Show the Dynamic Island when Windows starts").color(TEXT)))
                .on_hover_text("Song, lyrics, weather and live stats at the top of the screen, plus a tray icon.");
            ui.add(egui::Checkbox::new(
                &mut o.always_admin,
                RichText::new("Always open with administrator permission (Recommended)").color(TEXT),
            ))
            .on_hover_text(ADMIN_TIP);
        });
        ui.add_space(8.0);
        ui.label(RichText::new(self.summary()).small().color(WEAK));

        ui.with_layout(Layout::bottom_up(Align::Center), |ui| {
            ui.horizontal(|ui| {
                if link(ui, "Options…").clicked() {
                    self.screen = Screen::Options;
                }
                // Already installed: offer a clean uninstall right here too.
                let installed_exe = install::install_dir().join(payload::EXE_NAME);
                if self.updating() && installed_exe.exists() {
                    ui.label(RichText::new("·").color(WEAK));
                    let r = link(ui, "Uninstall…").on_hover_text(
                        "Removes RustTM from this PC: the app, shortcuts, right-click menus, startup entries and the \
                         Task Manager redirect. Same as Settings → Apps → RustTM → Uninstall.",
                    );
                    if r.clicked() {
                        // rusttm.exe --uninstall asks for confirmation itself, then cleans everything up.
                        if std::process::Command::new(&installed_exe).arg("--uninstall").spawn().is_ok() {
                            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                        }
                    }
                }
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    ui.label(RichText::new(install::install_dir().display().to_string()).small().color(WEAK))
                        .on_hover_text("Installed for your account only — no administrator rights needed.");
                });
            });
            ui.add_space(8.0);
            let label = if self.updating() { "Update" } else { "Install" };
            if primary(ui, label, payload::has_app()).clicked() {
                self.start(&ctx);
            }
            if !payload::has_app() {
                ui.add_space(6.0);
                ui.label(
                    RichText::new("This Setup was built without RustTM inside. Build it with build.bat.").color(RED),
                );
            }
        });
    }

    /// One line describing what Install will do.
    fn summary(&self) -> String {
        let o = &self.opts;
        let mut parts = vec!["Start menu"];
        if o.desktop_shortcut {
            parts.push("desktop shortcut");
        }
        if o.desktop_menu || o.modern_menu {
            parts.push("right-click menu");
        }
        if o.startup {
            parts.push("starts minimized with Windows");
        }
        if o.companion {
            parts.push("Dynamic Island");
        }
        if o.taskmgr {
            parts.push("replaces Task Manager");
        }
        if o.always_admin {
            parts.push("opens as administrator");
        }
        format!("{}. Change this under Options.", capitalize(&parts.join(" · ")))
    }

    fn options(&mut self, ui: &mut Ui) {
        let ctx = ui.ctx().clone();
        ui.horizontal(|ui| {
            if link(ui, "‹ Back").clicked() {
                self.screen = Screen::Welcome;
            }
            ui.add_space(6.0);
            ui.label(RichText::new("Options").font(FontId::new(22.0, FontFamily::Name(SEMIBOLD.into()))).color(TEXT));
        });
        ui.add_space(8.0);
        let has_modern = install::modern_available();
        let bottom = 46.0 + 16.0;
        egui::ScrollArea::vertical()
            .max_height(ui.available_height() - bottom)
            .auto_shrink([false, false])
            .show(ui, |ui| {
                let o = &mut self.opts;
                option(ui, &mut o.startup, true, "Start RustTM when Windows starts",
                    "Opens minimized in the taskbar when you sign in — it never takes the focus.");
                option(ui, &mut o.always_admin, true, "Always open with administrator permission (Recommended)", ADMIN_TIP);
                option(ui, &mut o.companion, true, "Dynamic Island & background helper",
                    "Song, synced lyrics, weather and stats at the top of the screen, plus a tray icon.");
                option(ui, &mut o.desktop_shortcut, true, "Desktop shortcut", "A RustTM icon on your desktop.");
                let mut always = true;
                option(ui, &mut always, false, "Start menu shortcut",
                    "Always added, so you can find RustTM in Start and pin it to the taskbar.");
                option(ui, &mut o.desktop_menu, true, "Add RustTM to the desktop right-click menu",
                    "Right-click the desktop → RustTM (classic menu: under “Show more options”).");
                let modern_desc = if has_modern {
                    "Shows RustTM at the top of the Windows 11 menu, like the apps already there. Asks for \
                     administrator permission once: Windows only loads menu extensions from signed apps it \
                     trusts, so Setup adds RustTM's own certificate to this PC's “Trusted People”. \
                     Uninstalling removes it again."
                } else if !payload::has_modern_menu() {
                    "Not included in this Setup (build.bat couldn't find the Windows SDK tools)."
                } else {
                    "Windows 11 only. On Windows 10 RustTM uses the classic menu entry above."
                };
                let mut modern = o.modern_menu && has_modern;
                option(ui, &mut modern, has_modern, "Show RustTM in the Windows 11 right-click menu", modern_desc);
                o.modern_menu = modern;
                option(ui, &mut o.locks, true, "Explorer “What's locking this?”",
                    "Right-click a file or folder to see which app keeps it open.");
                option(ui, &mut o.taskmgr, true, "Replace Task Manager",
                    "Ctrl+Shift+Esc and the taskbar's Task Manager open RustTM. Needs administrator permission; \
                     reversible in RustTM → Settings.");
            });
        ui.with_layout(Layout::bottom_up(Align::Center), |ui| {
            let label = if self.updating() { "Update" } else { "Install" };
            if primary(ui, label, payload::has_app()).clicked() {
                self.start(&ctx);
            }
        });
    }

    fn working(&mut self, ui: &mut Ui) {
        self.header(ui, if self.updating() { "Updating…" } else { "Installing…" });
        ui.add_space(36.0);
        ui.label(RichText::new(&self.step).color(TEXT));
        ui.add_space(8.0);
        ui.add(
            egui::ProgressBar::new(self.progress)
                .desired_height(8.0)
                .fill(ACCENT)
                .corner_radius(CornerRadius::same(4))
                .animate(true),
        );
        ui.add_space(14.0);
        if self.step.starts_with("Waiting for administrator") {
            ui.label(
                RichText::new(
                    "Windows is asking for permission (User Account Control). If you don't see it, look for a \
                     flashing shield on the taskbar.",
                )
                .small()
                .color(WEAK),
            );
        }
        warnings(ui, &self.warnings);
    }

    fn done(&mut self, ui: &mut Ui, exe: &std::path::Path) {
        let ctx = ui.ctx().clone();
        ui.add_space(8.0);
        ui.vertical_centered(|ui| {
            let (rect, _) = ui.allocate_exact_size(vec2(64.0, 64.0), Sense::hover());
            let p = ui.painter();
            p.circle_filled(rect.center(), 30.0, GREEN.gamma_multiply(0.18));
            p.circle_stroke(rect.center(), 30.0, Stroke::new(2.0, GREEN));
            let c = rect.center();
            let tick = Stroke::new(3.5, GREEN);
            p.line_segment([c + vec2(-12.0, 1.0), c + vec2(-3.0, 10.0)], tick);
            p.line_segment([c + vec2(-3.0, 10.0), c + vec2(13.0, -9.0)], tick);
            ui.add_space(8.0);
            let title = if self.updating() { "RustTM is up to date" } else { "RustTM is installed" };
            ui.label(RichText::new(title).font(FontId::new(24.0, FontFamily::Name(SEMIBOLD.into()))).color(TEXT));
            ui.add_space(2.0);
            let mut where_ = vec!["the Start menu"];
            if self.opts.desktop_shortcut {
                where_.push("your desktop");
            }
            if self.opts.desktop_menu || self.opts.modern_menu {
                where_.push("the desktop's right-click menu");
            }
            ui.label(RichText::new(format!("Find it in {}.", join_and(&where_))).color(WEAK));
            if self.opts.startup {
                ui.label(RichText::new("It starts minimized each time you sign in.").color(WEAK));
            }
        });
        ui.add_space(8.0);
        warnings(ui, &self.warnings);
        ui.with_layout(Layout::bottom_up(Align::Center), |ui| {
            if link(ui, "Close").clicked() {
                ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            }
            ui.add_space(6.0);
            // A problem stays on screen until it was read.
            let go = std::mem::take(&mut self.auto) && self.warnings.is_empty();
            if primary(ui, "Launch RustTM", true).clicked() || go {
                let mut cmd = std::process::Command::new(exe);
                if let Some(dir) = exe.parent() {
                    cmd.current_dir(dir);
                }
                let _ = cmd.spawn();
                ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            }
        });
    }

    fn failed(&mut self, ui: &mut Ui, error: &str) {
        let ctx = ui.ctx().clone();
        ui.add_space(8.0);
        ui.vertical_centered(|ui| {
            let (rect, _) = ui.allocate_exact_size(vec2(64.0, 64.0), Sense::hover());
            let p = ui.painter();
            p.circle_filled(rect.center(), 30.0, RED.gamma_multiply(0.18));
            p.circle_stroke(rect.center(), 30.0, Stroke::new(2.0, RED));
            p.text(rect.center(), Align2::CENTER_CENTER, "✖", FontId::proportional(28.0), RED);
            ui.add_space(8.0);
            ui.label(
                RichText::new("Setup couldn't finish").font(FontId::new(24.0, FontFamily::Name(SEMIBOLD.into()))).color(TEXT),
            );
        });
        ui.add_space(10.0);
        card(ui, |ui| {
            ui.label(RichText::new(error).color(TEXT));
        });
        warnings(ui, &self.warnings);
        ui.with_layout(Layout::bottom_up(Align::Center), |ui| {
            if link(ui, "Close").clicked() {
                ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            }
            ui.add_space(6.0);
            if primary(ui, "Try again", true).clicked() {
                self.start(&ctx);
            }
        });
    }
}

// ---------------- widgets ----------------

fn card<R>(ui: &mut Ui, add: impl FnOnce(&mut Ui) -> R) -> R {
    Frame::new()
        .fill(CARD)
        .stroke(Stroke::new(1.0, BORDER))
        .corner_radius(10)
        .inner_margin(Margin::symmetric(16, 12))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            add(ui)
        })
        .inner
}

/// The big orange button.
fn primary(ui: &mut Ui, text: &str, enabled: bool) -> egui::Response {
    let sense = if enabled { Sense::click() } else { Sense::hover() };
    let (rect, resp) = ui.allocate_exact_size(vec2(ui.available_width(), 46.0), sense);
    if ui.is_rect_visible(rect) {
        let fill = if !enabled {
            BORDER
        } else if resp.is_pointer_button_down_on() {
            ACCENT.gamma_multiply(0.85)
        } else if resp.hovered() {
            ACCENT_HOVER
        } else {
            ACCENT
        };
        let p = ui.painter();
        p.rect_filled(rect, 10.0, fill);
        p.text(
            rect.center(),
            Align2::CENTER_CENTER,
            text,
            FontId::new(17.0, FontFamily::Name(SEMIBOLD.into())),
            if enabled { ON_ACCENT } else { WEAK },
        );
    }
    if enabled { resp.on_hover_cursor(egui::CursorIcon::PointingHand) } else { resp }
}

fn link(ui: &mut Ui, text: &str) -> egui::Response {
    ui.add(egui::Button::new(RichText::new(text).color(ACCENT)).frame(false))
        .on_hover_cursor(egui::CursorIcon::PointingHand)
}

const ADMIN_TIP: &str = "RustTM can then end, suspend and change every process and service without you \
    clicking “Restart as administrator”. Windows asks for permission once, during Setup, and never again \
    when RustTM opens. Turn it off any time in RustTM → Settings → Permissions.";

fn option(ui: &mut Ui, value: &mut bool, enabled: bool, title: &str, desc: &str) {
    ui.add_enabled(enabled, egui::Checkbox::new(value, RichText::new(title).color(TEXT)));
    let indent = ui.spacing().icon_width + ui.spacing().icon_spacing;
    ui.horizontal(|ui| {
        ui.add_space(indent);
        ui.add(egui::Label::new(RichText::new(desc).small().color(WEAK)).wrap());
    });
    ui.add_space(6.0);
}

fn warnings(ui: &mut Ui, list: &[String]) {
    if list.is_empty() {
        return;
    }
    egui::ScrollArea::vertical().max_height(120.0).auto_shrink([false, true]).show(ui, |ui| {
        for w in list {
            ui.horizontal_top(|ui| {
                ui.label(RichText::new("⚠").color(WARN));
                ui.add(egui::Label::new(RichText::new(w).small().color(TEXT)).wrap());
            });
        }
    });
}

fn capitalize(s: &str) -> String {
    let mut c = s.chars();
    match c.next() {
        Some(f) => f.to_uppercase().collect::<String>() + c.as_str(),
        None => String::new(),
    }
}

fn join_and(items: &[&str]) -> String {
    match items {
        [] => String::new(),
        [a] => a.to_string(),
        [rest @ .., last] => format!("{} and {last}", rest.join(", ")),
    }
}

// ---------------- look ----------------

fn style(ctx: &egui::Context) {
    let mut v = egui::Visuals::dark();
    v.panel_fill = BG;
    v.window_fill = CARD;
    v.extreme_bg_color = Color32::from_rgb(14, 15, 20);
    v.faint_bg_color = CARD;
    v.hyperlink_color = ACCENT;
    v.selection.bg_fill = ACCENT.gamma_multiply(0.6);
    v.selection.stroke = Stroke::new(1.0, ACCENT);
    v.override_text_color = Some(TEXT);
    v.widgets.inactive.bg_fill = Color32::from_rgb(38, 42, 54);
    v.widgets.inactive.weak_bg_fill = Color32::from_rgb(38, 42, 54);
    v.widgets.hovered.bg_fill = Color32::from_rgb(50, 55, 70);
    v.widgets.hovered.weak_bg_fill = Color32::from_rgb(50, 55, 70);
    v.widgets.active.bg_fill = ACCENT.gamma_multiply(0.7);
    v.widgets.noninteractive.bg_stroke = Stroke::new(1.0, BORDER);
    ctx.set_visuals(v);
    ctx.global_style_mut(|s| {
        s.spacing.item_spacing = vec2(8.0, 6.0);
        s.spacing.icon_width = 18.0;
        s.spacing.icon_width_inner = 10.0;
        s.text_styles.insert(egui::TextStyle::Body, FontId::proportional(15.0));
        s.text_styles.insert(egui::TextStyle::Button, FontId::proportional(15.0));
        s.text_styles.insert(egui::TextStyle::Small, FontId::proportional(12.5));
    });
}

/// Segoe UI Variable (Windows 11) or Segoe UI, with Segoe UI Symbol as fallback (✔ ⚠ ✖).
fn install_fonts(ctx: &egui::Context) {
    use egui::epaint::text::{Blob, VariationCoords};
    use egui::{FontData, FontDefinitions, FontTweak};
    let dir = PathBuf::from(std::env::var("windir").unwrap_or_else(|_| r"C:\Windows".into())).join("Fonts");
    let read = |file: &str| -> Option<Blob> { std::fs::read(dir.join(file)).ok().map(|b| Arc::new(b) as Blob) };
    let mut fonts = FontDefinitions::default();
    let var = |wght: f32| FontTweak { coords: VariationCoords::new([(b"wght", wght), (b"opsz", 10.5)]), ..Default::default() };
    let mut have = (false, false);
    if let Some(v) = read("SegUIVar.ttf") {
        fonts.font_data.insert("text".into(), Arc::new(FontData::from_blob(v.clone(), 0).tweak(var(400.0))));
        fonts.font_data.insert("text_sb".into(), Arc::new(FontData::from_blob(v, 0).tweak(var(600.0))));
        have = (true, true);
    } else if let Some(t) = read("segoeui.ttf") {
        fonts.font_data.insert("text".into(), Arc::new(FontData::from_blob(t, 0)));
        have.0 = true;
        if let Some(sb) = read("seguisb.ttf") {
            fonts.font_data.insert("text_sb".into(), Arc::new(FontData::from_blob(sb, 0)));
            have.1 = true;
        }
    }
    let mut base = fonts.families.get(&FontFamily::Proportional).cloned().unwrap_or_default();
    // Segoe UI has no ✔ ⚠ ✖ — Segoe UI Symbol does (present on every Windows 10/11).
    if let Some(sym) = read("seguisym.ttf") {
        fonts.font_data.insert("symbols".into(), Arc::new(FontData::from_blob(sym, 0)));
        base.push("symbols".into());
    }
    let mut text = base.clone();
    let mut strong = base;
    if have.0 {
        text.insert(0, "text".into());
        strong.insert(0, "text".into());
    }
    if have.1 {
        strong.insert(0, "text_sb".into());
    }
    fonts.families.insert(FontFamily::Proportional, text);
    fonts.families.insert(FontFamily::Name(SEMIBOLD.into()), strong);
    ctx.set_fonts(fonts);
}

/// A crisp vector check mark (no font needed).
fn check_mark(ui: &mut egui::Ui, color: egui::Color32) {
    let size = egui::vec2(16.0, 16.0);
    let (rect, _) = ui.allocate_exact_size(size, egui::Sense::hover());
    let p = |x: f32, y: f32| egui::pos2(rect.left() + x * rect.width(), rect.top() + y * rect.height());
    let stroke = egui::Stroke::new(2.2, color);
    ui.painter().line_segment([p(0.18, 0.55), p(0.42, 0.78)], stroke);
    ui.painter().line_segment([p(0.42, 0.78), p(0.84, 0.26)], stroke);
}
