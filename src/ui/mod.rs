//! The window: sidebar, pages, status bar, toasts.

mod alerts;
mod gaming_page;
mod global_search;
mod history_page;
mod icons;
pub mod logo;
mod performance;
mod processes;
mod services_page;
mod settings_page;
mod sidebar;
mod tools_page;
mod startup_page;
mod theme;
pub mod util;
mod widgets;

use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::sync::mpsc::{Receiver, Sender, channel};
use std::time::{Duration, Instant};

use egui::{Color32, RichText};

use crate::collector::{self, Shared};
use crate::gaming::GamingMode;
use crate::model::Snapshot;
use crate::settings::{Settings, ThemeChoice};
use crate::sys::winutil;
use util::Ring;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Page {
    Processes,
    Performance,
    Services,
    Startup,
    Gaming,
    Tools,
    Settings,
}

#[derive(Clone, PartialEq, Eq)]
pub enum Device {
    Cpu,
    Memory,
    Disk(String),
    Net(String),
    Gpu(usize),
    /// 7-day usage log.
    History,
}

pub struct History {
    pub cpu: Ring,
    pub cores: Vec<Ring>,
    pub mem: Ring,
    pub disks: HashMap<String, (Ring, Ring)>,
    pub nets: HashMap<String, (Ring, Ring)>,
    /// (utilization %, dedicated memory %, temperature °C) per GPU.
    pub gpus: Vec<(Ring, Ring, Ring)>,
    /// Samples pushed so far.
    pub tick: u64,
    /// When the newest sample arrived (drives the chart glide).
    pub pushed_at: Instant,
    /// Seconds between the last two samples.
    pub interval: f32,
}

impl Default for History {
    fn default() -> Self {
        Self {
            cpu: Ring::default(),
            cores: Vec::new(),
            mem: Ring::default(),
            disks: HashMap::new(),
            nets: HashMap::new(),
            gpus: Vec::new(),
            tick: 0,
            pushed_at: Instant::now(),
            interval: 1.0,
        }
    }
}

impl History {
    /// Eased glide progress 0..1 for charts and value easing (1 when settled).
    /// Always 1 while animations are off (window in the background, idle, or Reduce motion).
    pub fn glide(&self) -> f32 {
        if !util::smooth() {
            return 1.0;
        }
        let dur = (self.interval * 0.5).clamp(0.12, 0.3);
        util::ease_out_cubic(self.pushed_at.elapsed().as_secs_f32() / dur)
    }

    fn push(&mut self, s: &Snapshot) {
        self.tick += 1;
        self.interval = s.dt.clamp(0.1, 10.0);
        self.pushed_at = Instant::now();
        self.cpu.push(s.cpu.total);
        if self.cores.len() != s.cpu.per_core.len() {
            self.cores = vec![Ring::default(); s.cpu.per_core.len()];
        }
        for (r, v) in self.cores.iter_mut().zip(&s.cpu.per_core) {
            r.push(*v);
        }
        self.mem.push(s.mem.percent());
        for d in &s.disks {
            let e = self.disks.entry(d.id.clone()).or_default();
            e.0.push(d.read_bps as f32);
            e.1.push(d.write_bps as f32);
        }
        for n in &s.nets {
            let e = self.nets.entry(n.name.clone()).or_default();
            e.0.push(n.rx_bps as f32);
            e.1.push(n.tx_bps as f32);
        }
        if self.gpus.len() != s.gpus.len() {
            self.gpus = vec![Default::default(); s.gpus.len()];
        }
        for (r, g) in self.gpus.iter_mut().zip(&s.gpus) {
            r.0.push(g.usage.unwrap_or(0.0));
            let vram = match (g.vram_used, g.vram_total) {
                (Some(u), Some(t)) if t > 0 => u as f32 / t as f32 * 100.0,
                _ => 0.0,
            };
            r.1.push(vram);
            r.2.push(g.temp_c.unwrap_or(0) as f32);
        }
        // Forget devices that disappeared.
        self.disks.retain(|k, _| s.disks.iter().any(|d| &d.id == k));
        self.nets.retain(|k, _| s.nets.iter().any(|n| &n.name == k));
    }
}

pub struct Toast {
    pub text: String,
    pub error: bool,
    pub at: Instant,
}

/// Result of a background action.
pub enum Msg {
    Done(String),
    Failed(String),
    Services(Result<Vec<crate::sys::services::ServiceInfo>, String>),
    RefreshServices,
    /// The mini monitor is up: close this window (unless Gaming Mode runs).
    MiniOpened,
}

/// Per-process values of the previous snapshot (for easing numbers / heat).
#[derive(Clone, Copy, Default)]
pub struct PrevVals {
    pub cpu: f32,
    pub gpu: f32,
}

pub struct RustTm {
    pub shared: Arc<Shared>,
    pub snap: Option<Arc<Snapshot>>,
    pub prev: HashMap<u32, PrevVals>,
    applied_on_top: Option<bool>,
    pub icons: icons::Icons,
    pub history_ui: history_page::State,
    last_seq: u64,
    pub hist: History,
    pub settings: Settings,
    settings_dirty: Option<Instant>,
    pub page: Page,
    pub device: Device,
    /// Search box in the sidebar.
    pub find: global_search::State,
    pub procs: processes::State,
    pub services: services_page::State,
    pub startup: startup_page::State,
    pub gaming: GamingMode,
    pub gaming_ui: gaming_page::State,
    pub toasts: Vec<Toast>,
    pub tx: Sender<Msg>,
    rx: Receiver<Msg>,
    pub is_admin: bool,
    /// Hears the Windows key while a window of an administrator is in front.
    _win_key: Option<crate::sys::winkey::WinKey>,
    applied_theme: Option<(ThemeChoice, bool, bool)>,
    theme_check: Instant,
    ctx: egui::Context,
    last_frame: Option<Instant>,
    fast_frames: u32,
    /// Last mouse / keyboard input (animations pause after a while without any).
    last_input: Instant,
    was_away: bool,
    /// Sidebar logo (created on first use).
    pub logo: Option<egui::TextureHandle>,
    /// Exe icons are pruned every so often (textures of exited processes are freed).
    icons_gc: Instant,
}

/// Animations stop after this long without mouse / keyboard input.
const IDLE_AFTER: Duration = Duration::from_secs(20);

// For the settings of the island and dock, which are drawn by `companion::settings`.
pub(crate) use settings_page::{
    card_tip as settings_card, row_text as settings_row_text, row_tip as settings_row, sep as settings_sep,
    toggle_row_tip as settings_toggle,
};

impl RustTm {
    pub fn new(cc: &eframe::CreationContext<'_>) -> Self {
        install_fonts(&cc.egui_ctx);
        let settings = Settings::load();
        // Style (incl. the named text styles the pages use) is in place before the first frame.
        theme::apply(&cc.egui_ctx, &settings);
        // Start the background companion (tray / island / mini) if the user keeps it on.
        crate::companion::autostart();
        let shared = collector::spawn(cc.egui_ctx.clone(), settings.refresh_ms, settings.hide_virtual_adapters);
        let (tx, rx) = channel();
        let page = match settings.start_page.to_ascii_lowercase().as_str() {
            "performance" => Page::Performance,
            "services" => Page::Services,
            "startup" => Page::Startup,
            "gaming" => Page::Gaming,
            "tools" => Page::Tools,
            "settings" => Page::Settings,
            _ => Page::Processes,
        };
        util::set_smooth(settings.smooth_animations);
        Self {
            shared,
            snap: None,
            prev: HashMap::new(),
            applied_on_top: None,
            icons: Default::default(),
            history_ui: Default::default(),
            last_seq: 0,
            hist: History::default(),
            settings,
            settings_dirty: None,
            page,
            device: Device::Cpu,
            find: Default::default(),
            procs: Default::default(),
            services: Default::default(),
            startup: Default::default(),
            gaming: GamingMode::default(),
            gaming_ui: Default::default(),
            toasts: Vec::new(),
            tx,
            rx,
            is_admin: winutil::is_admin(),
            _win_key: winutil::is_admin().then(crate::sys::winkey::for_admin_windows).flatten(),
            applied_theme: None,
            theme_check: Instant::now(),
            ctx: cc.egui_ctx.clone(),
            last_frame: None,
            fast_frames: 0,
            last_input: Instant::now(),
            was_away: false,
            logo: None,
            icons_gc: Instant::now(),
        }
    }

    /// "Mini monitor": hand over to the small always-on-top monitor of the background
    /// companion and close this window (which frees its memory and GPU). Starting the
    /// companion can take a moment, so it happens off the UI thread.
    pub fn open_mini_monitor(&mut self, _ctx: &egui::Context) {
        let tx = self.tx.clone();
        let ctx = self.ctx.clone();
        std::thread::spawn(move || {
            let msg = if crate::sys::companion::send(crate::sys::companion::Cmd::ShowMini) {
                Msg::MiniOpened
            } else {
                Msg::Failed("Couldn't open the mini monitor: the RustTM background companion didn't start.".into())
            };
            let _ = tx.send(msg);
            ctx.request_repaint();
        });
    }

    /// Show or hide the Dynamic Island (drawn by the background companion, started if needed).
    pub fn toggle_island(&mut self) {
        self.spawn_action(|| {
            if crate::sys::companion::send(crate::sys::companion::Cmd::ToggleIsland) {
                Ok(String::new())
            } else {
                Err("Couldn't reach the RustTM background companion for the Dynamic Island.".into())
            }
        });
    }

    /// Track focus / input and decide whether animations may run this frame.
    fn update_activity(&mut self, ctx: &egui::Context) {
        let (focused, minimized, input) = ctx.input(|i| {
            let v = i.viewport();
            (v.focused.unwrap_or(true), v.minimized.unwrap_or(false), !i.events.is_empty() || i.pointer.any_down())
        });
        if input {
            self.last_input = Instant::now();
        }
        util::set_active(focused && !minimized && self.last_input.elapsed() < IDLE_AFTER);
    }

    pub fn mark_settings_dirty(&mut self) {
        self.settings_dirty = Some(Instant::now());
        self.shared.interval_ms.store(self.settings.refresh_ms.max(250), Ordering::Relaxed);
    }

    pub fn toast(&mut self, text: impl Into<String>, error: bool) {
        self.toasts.push(Toast { text: text.into(), error, at: Instant::now() });
    }

    /// Run a blocking action off the UI thread; the result shows as a toast.
    pub fn spawn_action(&self, f: impl FnOnce() -> Result<String, String> + Send + 'static) {
        let tx = self.tx.clone();
        let ctx = self.ctx.clone();
        std::thread::spawn(move || {
            let _ = tx.send(match f() {
                Ok(s) => Msg::Done(s),
                Err(e) => Msg::Failed(e),
            });
            ctx.request_repaint();
        });
    }

    /// Re-apply the style when the theme settings or Windows' light/dark mode changed.
    /// Returns true when a new style was installed.
    fn apply_theme(&mut self, ctx: &egui::Context) -> bool {
        // A theme change cross-fades every colour for ~300 ms (repaints only while it runs).
        let fading = theme::step_transition(ctx);
        if self.theme_check.elapsed() < Duration::from_secs(2) && self.applied_theme.is_some() {
            return fading;
        }
        self.theme_check = Instant::now();
        // Windows light/dark only matters for "System" and "Mica", but it is cheap to read.
        let light = winutil::system_prefers_light();
        let key = (self.settings.theme, self.settings.use_accent, light);
        if self.applied_theme == Some(key) {
            return fading;
        }
        self.applied_theme = Some(key);
        theme::apply(ctx, &self.settings);
        true
    }

    /// Apply settings that live outside the pages (cheap; runs every frame).
    fn sync_settings(&mut self, ctx: &egui::Context) {
        util::set_smooth(self.settings.smooth_animations);
        self.shared.hide_virtual.store(self.settings.hide_virtual_adapters, Ordering::Relaxed);
        if self.applied_on_top != Some(self.settings.always_on_top) {
            self.applied_on_top = Some(self.settings.always_on_top);
            let level = if self.settings.always_on_top {
                egui::viewport::WindowLevel::AlwaysOnTop
            } else {
                egui::viewport::WindowLevel::Normal
            };
            ctx.send_viewport_cmd(egui::ViewportCommand::WindowLevel(level));
        }
    }

    fn poll(&mut self) {
        if let Some(s) = self.shared.latest()
            && s.seq != self.last_seq {
                self.last_seq = s.seq;
                self.hist.push(&s);
                if let Some(old) = &self.snap {
                    self.prev = old.procs.iter().map(|p| (p.pid, PrevVals { cpu: p.cpu, gpu: p.gpu.unwrap_or(0.0) })).collect();
                }
                self.gaming.tick(&s, &self.settings.gaming);
                if self.icons_gc.elapsed() > Duration::from_secs(15) {
                    self.icons_gc = Instant::now();
                    self.icons.prune(&s);
                }
                self.snap = Some(s);
            }
        while let Ok(m) = self.rx.try_recv() {
            match m {
                Msg::Done(s) => {
                    if !s.is_empty() {
                        self.toast(s, false)
                    }
                }
                Msg::Failed(e) => self.toast(e, true),
                Msg::Services(r) => self.services.receive(r),
                Msg::RefreshServices => self.services.request_reload(),
                Msg::MiniOpened => {
                    if self.gaming.active.is_some() {
                        // Closing would end Gaming Mode, so keep the window.
                        self.toast("Mini monitor opened. RustTM stays open while Gaming Mode is running.", false);
                    } else {
                        self.ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                    }
                }
            }
        }
        if let Some(t) = self.settings_dirty
            && t.elapsed() > Duration::from_millis(500) {
                self.settings.save();
                self.settings_dirty = None;
            }
        self.toasts.retain(|t| t.at.elapsed() < Duration::from_secs(if t.error { 7 } else { 4 }));
    }

    fn status_bar(&mut self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            if let Some(s) = &self.snap {
                ui.label(RichText::new(format!(
                    "{} processes   ·   CPU {:.0}%   ·   Memory {:.0}%   ·   Up {}",
                    s.procs.len(),
                    s.cpu.total,
                    s.mem.percent(),
                    util::duration(s.uptime_s)
                )).small())
                .on_hover_text("Running processes, total CPU and memory use, and how long Windows has been running since the last restart.");
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    let age = s.taken_at.elapsed().as_secs_f32();
                    if age > 3.0 {
                        ui.label(RichText::new(util::itext(util::ic::WARNING, &format!("Data is {age:.0} s old"))).small().color(Color32::from_rgb(230, 80, 60)))
                            .on_hover_text("The numbers haven't updated for a while. The PC may be very busy, or updates are paused.");
                    }
                    ui.label(RichText::new(format!("Collected in {:.0} ms", s.collect_ms)).small().weak())
                        .on_hover_text("How long RustTM's background thread took to read all processes and sensors this time.");
                    if self.is_admin {
                        ui.label(RichText::new(util::itext(util::ic::SHIELD, "Administrator")).small().weak())
                            .on_hover_text("RustTM runs with administrator rights, so it can manage every process and service.");
                    }
                    if let Some(a) = &self.gaming.active {
                        ui.label(RichText::new(util::itext(util::ic::GAMING, &format!("Gaming Mode: {}", a.name))).small().color(Color32::from_rgb(90, 200, 120)))
                            .on_hover_text("Gaming Mode is boosting this game. Open the Gaming Mode page to see what changed or to stop it.");
                    }
                });
            } else {
                ui.label(RichText::new("Collecting…").small());
            }
        });
    }

    fn toasts_ui(&mut self, ctx: &egui::Context) {
        if self.toasts.is_empty() {
            return;
        }
        egui::Area::new(egui::Id::unique("rusttm_toasts"))
            .anchor(egui::Align2::RIGHT_BOTTOM, egui::vec2(-16.0, -40.0))
            .order(egui::Order::Foreground)
            .show(ctx, |ui| {
                for t in &self.toasts {
                    let fill = if t.error { Color32::from_rgb(120, 30, 30) } else { Color32::from_rgb(30, 70, 45) };
                    egui::Frame::new().fill(fill).corner_radius(6.0).inner_margin(10.0).show(ui, |ui| {
                        ui.set_max_width(380.0);
                        ui.label(RichText::new(&t.text).color(Color32::WHITE));
                    });
                    ui.add_space(4.0);
                }
            });
        // Wake up exactly when the next toast should disappear.
        let next = self
            .toasts
            .iter()
            .map(|t| Duration::from_secs(if t.error { 7 } else { 4 }).saturating_sub(t.at.elapsed()))
            .min()
            .unwrap_or(Duration::from_secs(1));
        ctx.request_repaint_after(next + Duration::from_millis(20));
    }
}

/// Use Windows' own fonts, loaded once (nothing else is bundled or parsed):
/// - text: Segoe UI Variable (Windows 11) at weight 400, else Segoe UI;
/// - "semibold": the same variable font at weight 600 (shares the bytes), else Segoe UI Semibold;
/// - "icons": Segoe Fluent Icons (Windows 11), else Segoe MDL2 Assets — also a fallback of the
///   text fonts, so icon code points can sit inline in labels;
/// - Segoe UI Symbol as the last fallback (arrows, ▲▼ ● ✔ …); Consolas for monospace.
///
/// Segoe UI Emoji (15+ MB, colour glyphs) is deliberately not loaded: RustTM uses icon glyphs.
fn install_fonts(ctx: &egui::Context) {
    use egui::epaint::text::{Blob, VariationCoords};
    use egui::{FontData, FontDefinitions, FontFamily, FontTweak};
    let dir = std::path::PathBuf::from(std::env::var("windir").unwrap_or_else(|_| r"C:\Windows".into())).join("Fonts");
    let read = |file: &str| -> Option<Blob> { crate::sys::winutil::map_file(&dir.join(file)).map(|b| Arc::new(b) as Blob) };
    let mut fonts = FontDefinitions::empty();
    let mut put = |key: &str, data: FontData| {
        fonts.font_data.insert(key.to_owned(), Arc::new(data));
    };
    let var = |wght: f32| FontTweak { coords: VariationCoords::new([(b"wght", wght), (b"opsz", 10.5)]), ..Default::default() };

    let mut strong = "text";
    if let Some(v) = read("SegUIVar.ttf") {
        put("text", FontData::from_blob(v.clone(), 0).tweak(var(400.0)));
        put("text_sb", FontData::from_blob(v, 0).tweak(var(600.0)));
        strong = "text_sb";
    } else if let Some(t) = read("segoeui.ttf") {
        put("text", FontData::from_blob(t, 0));
        if let Some(sb) = read("seguisb.ttf") {
            put("text_sb", FontData::from_blob(sb, 0));
            strong = "text_sb";
        }
    } else {
        // Not on Windows' fonts (shouldn't happen): egui's built-in fonts.
        ctx.set_fonts(FontDefinitions::default());
        return;
    }
    let icons = read("SegoeIcons.ttf").or_else(|| read("segmdl2.ttf"));
    let has_icons = icons.is_some();
    if let Some(b) = icons {
        put("icons", FontData::from_blob(b.clone(), 0));
        // Inline in text: icon glyphs sit on a 1 em box above the baseline; nudge them down
        // so they line up with the middle of capital letters.
        put("icons_inline", FontData::from_blob(b, 0).tweak(FontTweak { y_offset_factor: 0.14, ..Default::default() }));
    }
    let has_sym = read("seguisym.ttf").map(|b| put("symbols", FontData::from_blob(b, 0))).is_some();
    let has_cjk = [
        "msyh.ttc",
        "msyhbd.ttc",
        "msjh.ttc",
        "msjhbd.ttc",
        "YuGothM.ttc",
        "malgun.ttf",
    ].iter().any(|file| {
        if let Some(b) = read(file) {
            put("cjk", FontData::from_blob(b, 0));
            true
        } else {
            false
        }
    });
    let mono = match read("consola.ttf") {
        Some(b) => {
            put("mono", FontData::from_blob(b, 0));
            "mono"
        }
        None => {
            let d = FontDefinitions::default();
            match d.font_data.get("Hack") {
                Some(h) => {
                    fonts.font_data.insert("mono".into(), h.clone());
                    "mono"
                }
                None => "text",
            }
        }
    };

    let chain = |first: &[&str]| -> Vec<String> {
        let mut v: Vec<String> = first.iter().map(|s| (*s).to_owned()).collect();
        if has_icons {
            v.push("icons_inline".into());
        }
        if has_sym {
            v.push("symbols".into());
        }
        if has_cjk {
            v.push("cjk".into());
        }
        v.dedup();
        v
    };
    fonts.families.insert(FontFamily::Proportional, chain(&["text"]));
    fonts.families.insert(FontFamily::Name(util::SEMIBOLD.into()), chain(&[strong, "text"]));
    fonts.families.insert(FontFamily::Monospace, chain(&[mono, "text"]));
    let mut icon_family: Vec<String> = Vec::new();
    if has_icons {
        icon_family.push("icons".into());
    }
    icon_family.push("text".into());
    if has_sym {
        icon_family.push("symbols".into());
    }
    fonts.families.insert(FontFamily::Name(util::ICONS.into()), icon_family);
    ctx.set_fonts(fonts);
}

impl eframe::App for RustTm {
    /// Runs before every frame and also while the window is minimized / hidden (then once per
    /// new data sample): data, Gaming Mode, settings and the hotkey keep working without drawing.
    fn logic(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        if let Some(v) = crate::sys::update::tick(ctx, self.settings.auto_update) {
            self.toast(format!("RustTM {v} is ready. It is installed the next time you open RustTM (or now, in Settings → System → Updates)."), false);
        }
        // Minimised: nothing of the window is needed until it comes back.
        let away = ctx.input(|i| i.viewport().minimized.unwrap_or(false));
        if away && !std::mem::replace(&mut self.was_away, away) {
            crate::sys::winutil::trim_memory();
        }
        self.was_away = away;
        self.poll();
        self.sync_settings(ctx);
        gaming_page::logic(self, ctx);
    }

    /// The font atlas is as wide as the GPU's biggest texture (16384 px on NVIDIA OpenGL),
    /// which wastes several MB of RAM and VRAM. 2048 px is plenty for a few font sizes.
    fn raw_input_hook(&mut self, _ctx: &egui::Context, raw_input: &mut egui::RawInput) {
        raw_input.max_texture_side = Some(raw_input.max_texture_side.unwrap_or(2048).min(2048));
    }

    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        self.update_activity(&ctx);
        if self.apply_theme(&ctx) {
            // This frame's root Ui was made with the old style: give it the new one, so the
            // pages see the new text styles (title / large) right away.
            ui.set_style(ctx.global_style());
        }
        tools_page::tick(self, &ctx);
        theme::paint_background(ui, &self.settings);

        egui::Panel::bottom("status").exact_size(28.0).show(ui, |ui| self.status_bar(ui));
        egui::Panel::left("sidebar")
            .exact_size(232.0)
            .resizable(false)
            .show(ui, |ui| sidebar::show(self, ui));
        egui::CentralPanel::default().show(ui, |ui| match self.page {
            Page::Processes => processes::show(self, ui),
            Page::Performance => performance::show(self, ui),
            Page::Services => services_page::show(self, ui),
            Page::Startup => startup_page::show(self, ui),
            Page::Gaming => gaming_page::show(self, ui),
            Page::Tools => tools_page::show(self, ui),
            Page::Settings => settings_page::show(self, ui),
        });

        processes::dialogs(self, &ctx);
        gaming_page::overlay(self, &ctx);
        self.toasts_ui(&ctx);
        alerts::show(self, &ctx);

        // Chart glide / flowing rainbows / animated background: at most ~30 fps, only while
        // something animated is actually on screen and the window is in front and in use.
        // Otherwise the next frame comes with the next data sample (once per second).
        if util::take_anim() && util::smooth() {
            ctx.request_repaint_after(Duration::from_millis(33));
        }

        self.frame_guard(&ctx);
    }
}

impl RustTm {
    /// Safety net against runaway redraw loops (a layout that never settles, a widget that
    /// keeps asking for repaints…): if frames arrive faster than ~60 fps without the user
    /// doing anything, pace them. Normal use is ~1 frame/s idle, ≤30 fps animating, so
    /// this never kicks in unless something is wrong — and then it caps GPU use instead of
    /// letting it climb to 100%.
    fn frame_guard(&mut self, ctx: &egui::Context) {
        // Safety net against a runaway redraw loop (a layout that never settles): only when
        // the window keeps drawing far above the screen's refresh with nobody touching it
        // for over a second does it slow down. Scrolling, dragging, typing and the scroll /
        // theme animations that follow them (up to 1.5 s) are never throttled.
        let now = Instant::now();
        let active = ctx.input(|i| {
            i.pointer.is_decidedly_dragging()
                || !i.events.is_empty()
                || i.smooth_scroll_delta != egui::Vec2::ZERO
                || i.time_since_last_scroll() < 1.5
                || i.pointer.time_since_last_movement() < 1.5
        });
        if let Some(prev) = self.last_frame {
            let dt = now.duration_since(prev);
            // RustTM's own idle animations repaint at most every 33 ms, so a long run of
            // frames under 25 ms with nobody touching the window is a runaway loop.
            const FAST: Duration = Duration::from_millis(25);
            const CAP: Duration = Duration::from_millis(33);
            if active || dt >= FAST {
                self.fast_frames = 0;
            } else {
                self.fast_frames = self.fast_frames.saturating_add(1);
                // Over ~1 s of that: cap at 30 fps until the user does something.
                if self.fast_frames > 120 {
                    std::thread::sleep(CAP - dt);
                }
            }
        }
        self.last_frame = Some(Instant::now());
    }
}
