//! Gaming Mode page, the global hotkey / countdown plumbing, and the stats overlay.

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use egui::{Color32, FontId, Frame, Margin, RichText, Ui, vec2};
use windows::Win32::Foundation::RECT;

use super::RustTm;
use super::settings_page::{card, card_tip, choice, row_below_tip, row_tip, sep, toggle, toggle_row_tip};
use super::widgets;
use crate::gaming::{self, LogKind, Trigger};
use crate::model::{ProcKind, Snapshot};
use crate::settings::{AutoScope, Corner};
use crate::sys::gamewin::{self, HOTKEY_PRESETS, Hotkey, HotkeyStatus};
use crate::sys::power::{self, PowerPlan};
use crate::sys::window_fx::{self, OverlayFx};
use crate::sys::winutil;
use crate::ui::util::{self, ic};

const OVERLAY_TITLE: &str = "RustTM Overlay";
const GREEN: Color32 = Color32::from_rgb(90, 200, 120);

#[derive(Default)]
pub struct State {
    pub target: Option<u32>,
    pub new_game: String,
    pub new_throttle: String,
    pub new_suspend: String,
    pub new_never: String,
    boost_at: Option<Instant>,
    hotkey: Option<Hotkey>,
    plans: Arc<Mutex<Option<Vec<PowerPlan>>>>,
    plans_at: Option<Instant>,
    plans_for_active: Option<Option<u32>>,
    /// Counts the game's frames; the game, and `None` when that isn't possible.
    fps: Option<(u32, Option<crate::sys::fps::Counter>)>,
    overlay_fx: OverlayFx,
    overlay_fx_at: Option<Instant>,
    overlay_monitor: Option<RECT>,
}

impl State {
    fn plans(&self) -> Option<Vec<PowerPlan>> {
        self.plans.lock().ok().and_then(|g| g.clone())
    }

    /// Reload the power plan list in the background (powercfg takes ~50 ms).
    fn refresh_plans(&mut self, ctx: &egui::Context, force: bool) {
        if !force && self.plans_at.is_some_and(|t| t.elapsed() < Duration::from_secs(15)) {
            return;
        }
        self.plans_at = Some(Instant::now());
        let slot = self.plans.clone();
        let ctx = ctx.clone();
        std::thread::spawn(move || {
            let list = power::list();
            if let Ok(mut g) = slot.lock() {
                *g = Some(list);
            }
            ctx.request_repaint();
        });
    }
}

fn load_color(pct: f32) -> Color32 {
    if pct >= 85.0 {
        Color32::from_rgb(255, 110, 110)
    } else if pct >= 60.0 {
        Color32::from_rgb(250, 200, 80)
    } else {
        Color32::from_rgb(110, 220, 140)
    }
}

fn temp_color(c: u32) -> Color32 {
    if c >= 83 {
        Color32::from_rgb(255, 110, 110)
    } else if c >= 72 {
        Color32::from_rgb(250, 200, 80)
    } else {
        Color32::from_rgb(110, 220, 140)
    }
}

fn gb(b: u64) -> f64 {
    b as f64 / 1_073_741_824.0
}

/// Start Gaming Mode for whatever is in the foreground right now.
fn boost_foreground(app: &mut RustTm, trigger: Trigger) {
    let Some(s) = app.snap.clone() else { return };
    match winutil::foreground_pid() {
        Some(fg) if fg == std::process::id() => {
            app.toast("RustTM is in front — switch to your game first.", true);
        }
        Some(fg) => {
            app.gaming.activate_with(fg, &s, &app.settings.gaming, trigger);
            if let Some(a) = &app.gaming.active {
                let msg = util::itext(ic::GAMING, &format!("Gaming Mode on for {}", a.name));
                app.toast(msg, false);
            }
        }
        None => app.toast("No foreground app found.", true),
    }
}

/// Plumbing that must run even while the window is minimized (called from `App::logic`):
/// hotkey thread and the "boost in 3 s" countdown.
pub fn logic(app: &mut RustTm, ctx: &egui::Context) {
    // Hotkey thread follows the settings.
    let want = app.settings.gaming.hotkey_enabled.then(|| app.settings.gaming.hotkey.clone());
    let matches = match (&app.gaming_ui.hotkey, &want) {
        (Some(h), Some(w)) => &h.combo == w,
        (None, None) => true,
        _ => false,
    };
    if !matches {
        app.gaming_ui.hotkey = want.map(|w| Hotkey::start(&w, ctx.clone()));
    }
    if app.gaming_ui.hotkey.as_mut().is_some_and(|h| h.take_press()) {
        if app.gaming.active.is_some() {
            app.gaming.stop_by_user();
            app.toast("Gaming Mode off", false);
        } else {
            boost_foreground(app, Trigger::Hotkey);
        }
    }

    // "Boost foreground app in 3 s"
    if let Some(t) = app.gaming_ui.boost_at {
        if t.elapsed() >= Duration::from_secs(3) {
            app.gaming_ui.boost_at = None;
            boost_foreground(app, Trigger::Manual);
        } else {
            ctx.request_repaint_after(Duration::from_millis(100));
        }
    }
}

/// The stats overlay window (drawn from `RustTm::ui`).
pub fn overlay(app: &mut RustTm, ctx: &egui::Context) {
    draw_overlay(app, ctx);
}

struct Stat {
    key: &'static str,
    value: String,
    color: Color32,
    extra: Option<(String, Color32)>,
}

fn overlay_stats(app: &RustTm, s: &Snapshot) -> Vec<Stat> {
    let o = &app.settings.gaming.overlay;
    let mut v = Vec::new();
    let quiet = Color32::from_gray(170);
    if let Some((_, Some(c))) = &app.gaming_ui.fps {
        let value = c.read().map_or("  –".to_string(), |f| format!("{f:>3.0}"));
        v.push(Stat { key: "FPS", value, color: Color32::from_gray(235), extra: None });
    }
    if o.show_net {
        let t = crate::companion::traffic::look();
        let speed = format!("↓{} ↑{}", crate::companion::traffic::speed(t.down), crate::companion::traffic::speed(t.up));
        v.push(Stat { key: "PING", value: t.ping.map_or("– ms".into(), |m| format!("{m} ms")), color: Color32::from_gray(235), extra: Some((speed, quiet)) });
    }
    if o.show_cpu {
        v.push(Stat { key: "CPU", value: format!("{:>3.0}%", s.cpu.total), color: load_color(s.cpu.total), extra: None });
    }
    if let Some(g) = s.gpus.first() {
        if o.show_gpu || o.show_gpu_temp {
            let u = g.usage.unwrap_or(0.0);
            let value = if o.show_gpu { format!("{u:>3.0}%") } else { String::new() };
            let extra = if o.show_gpu_temp { g.temp_c.map(|c| (format!("{c}°C"), temp_color(c))) } else { None };
            v.push(Stat { key: "GPU", value, color: load_color(u), extra });
        }
        if o.show_vram
            && let (Some(u), Some(t)) = (g.vram_used, g.vram_total)
            && t > 0
        {
            let pct = u as f32 / t as f32 * 100.0;
            v.push(Stat { key: "VRAM", value: format!("{:.1}/{:.0} GB", gb(u), gb(t)), color: load_color(pct), extra: None });
        }
    }
    if o.show_ram {
        let pct = s.mem.percent();
        v.push(Stat {
            key: "RAM",
            value: format!("{pct:>3.0}%"),
            color: load_color(pct),
            extra: Some((format!("{:.1} GB", gb(s.mem.used)), Color32::from_gray(170))),
        });
    }
    if o.show_game
        && let Some(a) = &app.gaming.active
        && let Some(p) = s.procs.iter().find(|p| p.pid == a.pid)
    {
        v.push(Stat {
            key: "GAME",
            value: format!("{:>3.0}%", p.cpu),
            color: load_color(p.cpu),
            extra: Some((format!("{:.1} GB", gb(p.mem)), Color32::from_gray(170))),
        });
    }
    v
}

/// Count the frames of the game Gaming Mode is on for. Gaming Mode can be turned on by hand for
/// any program: one that is no game gets no FPS.
fn follow_fps(app: &mut RustTm, s: &Snapshot, on: bool) {
    let g = &app.settings.gaming;
    let pid = app.gaming.active.as_ref().map(|a| a.pid).filter(|_| on);
    if app.gaming_ui.fps.as_ref().map(|f| f.0) == pid {
        return;
    }
    app.gaming_ui.fps = pid.map(|pid| {
        let path = s.procs.iter().find(|p| p.pid == pid).map(|p| p.exe.as_ref().map_or(p.name.clone(), |e| e.display().to_string())).unwrap_or_default();
        let game = crate::gaming::verdict(&path, &g.games, &g.never_auto) != crate::gaming::Verdict::Never;
        let c = if game { crate::sys::fps::Counter::start("RustTM FPS") } else { None };
        if let Some(c) = &c {
            c.watch(pid);
        }
        (pid, c)
    });
}

fn draw_overlay(app: &mut RustTm, ctx: &egui::Context) {
    if app.gaming.active.is_none() || !app.settings.gaming.show_overlay {
        app.gaming_ui.overlay_fx.reset();
        app.gaming_ui.fps = None;
        app.gaming_ui.overlay_monitor = None;
        return;
    }
    let Some(s) = app.snap.clone() else { return };
    let o = app.settings.gaming.overlay.clone();
    follow_fps(app, &s, o.show_fps);
    let stats = overlay_stats(app, &s);
    let clock = o.show_clock.then(gamewin::local_hm);
    let game_name = app.gaming.active.as_ref().map(|a| a.name.trim_end_matches(".exe").to_string()).unwrap_or_default();

    // Size the window from the text that will be shown.
    let mono = FontId::monospace(13.0);
    let text_w = |t: &str| ctx.fonts_mut(|f| f.layout_no_wrap(t.to_string(), mono.clone(), Color32::WHITE).size().x);
    let size = if o.compact {
        let mut line = String::new();
        for st in &stats {
            line.push_str(&format!("{} {}{}   ", st.key, st.value.trim(), st.extra.as_ref().map(|e| format!(" {}", e.0)).unwrap_or_default()));
        }
        if let Some(c) = &clock {
            line.push_str(c);
        }
        vec2((text_w(line.trim_end()) + 30.0).max(120.0), 32.0)
    } else {
        let widest = stats
            .iter()
            .map(|st| text_w(&format!("{:<5}{}  {}", st.key, st.value, st.extra.as_ref().map(|e| e.0.as_str()).unwrap_or(""))))
            .fold(0.0f32, f32::max);
        let header = text_w(&format!("● {game_name}  {}", clock.clone().unwrap_or_default()));
        let rows = stats.len() as f32;
        vec2((widest.max(header) + 32.0).clamp(170.0, 360.0), 20.0 + 24.0 + rows * 19.0)
    };

    // Round up so small value changes don't resize the window every second.
    let size = vec2((size.x / 8.0).ceil() * 8.0, size.y);

    ctx.show_viewport_immediate(
        egui::ViewportId::from_hash_of("rusttm_overlay"),
        egui::ViewportBuilder::default()
            .with_title(OVERLAY_TITLE)
            .with_inner_size(size)
            .with_position(egui::pos2(24.0, 24.0))
            .with_always_on_top()
            .with_decorations(false)
            .with_resizable(false)
            .with_taskbar(false)
            .with_active(false)
            .with_mouse_passthrough(o.click_through),
        |ui, _class| {
            Frame::new().fill(Color32::from_rgb(14, 15, 19)).inner_margin(Margin::symmetric(12, 8)).show(ui, |ui| {
                ui.set_min_size(ui.available_size());
                let mono = |t: String, c: Color32| RichText::new(t).font(FontId::monospace(13.0)).color(c);
                if o.compact {
                    ui.horizontal_centered(|ui| {
                        ui.spacing_mut().item_spacing.x = 4.0;
                        for st in &stats {
                            ui.label(mono(st.key.to_string(), Color32::from_gray(140)));
                            ui.label(mono(st.value.trim().to_string(), st.color).strong());
                            if let Some((e, c)) = &st.extra {
                                ui.label(mono(e.clone(), *c));
                            }
                            ui.add_space(8.0);
                        }
                        if let Some(c) = &clock {
                            ui.label(mono(c.clone(), Color32::from_gray(170)));
                        }
                    });
                } else {
                    ui.spacing_mut().item_spacing.y = 2.0;
                    ui.horizontal(|ui| {
                        ui.label(RichText::new("●").color(GREEN).size(11.0));
                        ui.label(mono(game_name.clone(), Color32::from_gray(225)));
                        if let Some(c) = &clock {
                            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                ui.label(mono(c.clone(), Color32::from_gray(150)));
                            });
                        }
                    });
                    ui.add_space(2.0);
                    egui::Grid::new("ov_grid").num_columns(3).spacing(vec2(10.0, 2.0)).show(ui, |ui| {
                        for st in &stats {
                            ui.label(mono(st.key.to_string(), Color32::from_gray(140)));
                            ui.label(mono(st.value.clone(), st.color).strong());
                            match &st.extra {
                                Some((e, c)) => ui.label(mono(e.clone(), *c)),
                                None => ui.label(""),
                            };
                            ui.end_row();
                        }
                    });
                }
            });
        },
    );

    // Win32 side: no focus, click-through, opacity, corner placement (twice a second).
    let st = &mut app.gaming_ui;
    if st.overlay_fx_at.is_none_or(|t| t.elapsed() > Duration::from_millis(500)) {
        st.overlay_fx_at = Some(Instant::now());
        if let Some(a) = &app.gaming.active
            && let Some(m) = window_fx::monitor_of_foreground(a.pid)
        {
            st.overlay_monitor = Some(m);
        }
        let monitor = st.overlay_monitor.unwrap_or_else(window_fx::primary_monitor);
        st.overlay_fx.update(OVERLAY_TITLE, o.corner, monitor, o.opacity, o.click_through);
    }
}

// ---------------- page ----------------

pub fn show(app: &mut RustTm, ui: &mut Ui) {
    let Some(s) = app.snap.clone() else {
        ui.label("Collecting…");
        return;
    };
    let ctx = ui.ctx().clone();
    // Keep the power plan list fresh, and reload it right after Gaming Mode starts/stops.
    let active_pid = app.gaming.active.as_ref().map(|a| a.pid);
    let force = app.gaming_ui.plans_for_active != Some(active_pid);
    app.gaming_ui.plans_for_active = Some(active_pid);
    app.gaming_ui.refresh_plans(&ctx, force);

    ui.horizontal(|ui| {
        ui.label(util::subtitle(util::itext(ic::GAMING, "Gaming Mode")));
        util::info_icon(
            ui,
            "Gaming Mode frees up your PC for one game while it runs, and puts everything back afterwards. It never touches anti-cheat, drivers or Windows essentials.",
        );
    });
    ui.label(
        RichText::new(
            "Gives your game more of the PC: High priority for the game, efficiency mode or suspend for background apps \
             you choose, and a faster power plan. Everything is undone when you stop, the game closes or RustTM exits. \
             It doesn't overclock anything or promise extra FPS — it removes competition for the CPU.",
        )
        .weak(),
    );
    ui.add_space(4.0);

    egui::ScrollArea::vertical().id_salt("gaming").auto_shrink([false, false]).show(ui, |ui| {
        // Keep a right margin so cards don't touch the window edge.
        ui.set_max_width((ui.available_width() - 18.0).min(1100.0));
        status_card(app, ui, &s);
        let mut changed = false;
        changed |= auto_card(app, ui);
        changed |= boost_card(app, ui, &ctx);
        changed |= overlay_card(app, ui);
        changed |= lists_card(app, ui);
        activity_card(app, ui);
        ui.add_space(16.0);
        if changed {
            app.mark_settings_dirty();
        }
    });
}

fn tile(ui: &mut Ui, label: &str, value: String, color: Option<Color32>) {
    Frame::new()
        .fill(ui.visuals().faint_bg_color)
        .corner_radius(ui.visuals().widgets.inactive.corner_radius)
        .inner_margin(Margin::symmetric(12, 8))
        .show(ui, |ui| {
            ui.set_min_width(96.0);
            ui.vertical(|ui| {
                ui.label(RichText::new(label).small().weak());
                let mut t = util::large(value).family(util::semibold()).strong();
                if let Some(c) = color {
                    t = t.color(c);
                }
                ui.label(t);
            });
        });
}

fn change_line(ui: &mut Ui, icon: &str, text: impl Into<String>) {
    ui.horizontal_wrapped(|ui| {
        ui.label(RichText::new(icon).family(util::icons()).color(ui.visuals().hyperlink_color));
        ui.label(text.into());
    });
}

fn status_card(app: &mut RustTm, ui: &mut Ui, s: &Snapshot) {
    let plans = app.gaming_ui.plans();
    if app.gaming.active.is_some() {
        card(ui, "", |ui| {
            let a = app.gaming.active.as_ref().expect("active");
            let secs = a.since.elapsed().as_secs();
            ui.horizontal(|ui| {
                ui.label(RichText::new("●").color(GREEN).heading());
                ui.label(util::subtitle(format!("ON — {}", a.name)));
                ui.label(RichText::new(format!("PID {}", a.pid)).weak());
            });
            ui.label(RichText::new(format!("{} · running for {}", a.trigger.label(), util::duration(secs))).weak());
            ui.add_space(8.0);

            // Live stats of the game.
            ui.horizontal_wrapped(|ui| {
                if let Some(p) = s.procs.iter().find(|p| p.pid == a.pid) {
                    tile(ui, "Game CPU", format!("{:.1}%", p.cpu), Some(load_color(p.cpu)));
                    tile(ui, "Game memory", util::bytes(p.mem), None);
                    if let Some(g) = p.gpu {
                        tile(ui, "Game GPU", format!("{g:.0}%"), Some(load_color(g)));
                    }
                    if let Some(m) = p.gpu_mem {
                        tile(ui, "Game VRAM", util::bytes(m), None);
                    }
                }
                if let Some(g) = s.gpus.first() {
                    if let Some(u) = g.usage {
                        tile(ui, "GPU total", format!("{u:.0}%"), Some(load_color(u)));
                    }
                    if let Some(c) = g.temp_c {
                        tile(ui, "GPU temp", format!("{c} °C"), Some(temp_color(c)));
                    }
                }
                tile(ui, "CPU total", format!("{:.0}%", s.cpu.total), Some(load_color(s.cpu.total)));
            });
            ui.add_space(8.0);
            ui.label(util::strong("What Gaming Mode changed"));
            if a.priority_set {
                change_line(ui, ic::UP, format!("Priority: {} → High", a.priority_before.map(|p| p.label()).unwrap_or("?")));
            }
            if a.eco_was_on {
                change_line(ui, ic::LIGHTNING, "Efficiency mode turned off for the game");
            }
            if let Some(pc) = &a.power {
                change_line(ui, ic::POWER, format!("Power plan: {} → {}", pc.from.name, pc.to.name));
            }
            if !a.throttled.is_empty() {
                change_line(ui, ic::LEAF, format!("Efficiency mode: {}", gaming::group_names(a.throttled.iter().map(|t| t.name.as_str()))));
            }
            if !a.suspended.is_empty() {
                change_line(ui, ic::PAUSE, format!("Suspended: {}", gaming::group_names(a.suspended.iter().map(|t| t.name.as_str()))));
            }
            if !a.priority_set && !a.eco_was_on && a.power.is_none() && a.throttled.is_empty() && a.suspended.is_empty() {
                ui.label(RichText::new("Nothing needed changing (check the options below).").weak());
            }
            ui.add_space(8.0);
            let auto_name = matches!(a.trigger, Trigger::Auto(_)).then(|| a.name.clone());
            ui.horizontal(|ui| {
                if ui
                    .add(egui::Button::new(util::strong(util::itext(ic::STOP, "Stop Gaming Mode"))).min_size(vec2(170.0, 32.0)))
                    .on_hover_text("Undo everything Gaming Mode changed: priorities, efficiency mode, suspended apps and the power plan go back to how they were.")
                    .clicked()
                {
                    app.gaming.stop_by_user();
                }
                if let Some(n) = auto_name
                    && ui
                        .button(format!("Stop and never auto-start for {n}"))
                        .on_hover_text("Stop now, and add this app to \"Never auto-start for\" so it won't switch Gaming Mode on by itself again.")
                        .clicked()
                {
                    app.gaming.stop_by_user();
                    if !app.settings.gaming.never_auto.iter().any(|x| x.eq_ignore_ascii_case(&n)) {
                        app.settings.gaming.never_auto.push(n);
                        app.mark_settings_dirty();
                    }
                }
            });
        });
        return;
    }

    card(ui, "", |ui| {
        ui.horizontal(|ui| {
            ui.label(RichText::new("●").color(ui.visuals().weak_text_color()).heading());
            ui.label(util::subtitle("Gaming Mode is off"));
        });
        if let Some(n) = app.gaming.last_dismissed_auto.clone()
            && !app.settings.gaming.never_auto.iter().any(|x| x.eq_ignore_ascii_case(&n))
        {
            ui.horizontal(|ui| {
                ui.label(RichText::new(format!("You stopped the automatic start for {n}.")).weak());
                if ui
                    .small_button(format!("Never auto-start for {n}"))
                    .on_hover_text("Add it to \"Never auto-start for\": Gaming Mode won't switch on by itself for this app again.")
                    .clicked()
                {
                    app.settings.gaming.never_auto.push(n);
                    app.gaming.last_dismissed_auto = None;
                    app.mark_settings_dirty();
                }
            });
        }
        ui.add_space(6.0);

        // Only real apps (with a window), sorted by name.
        let mut apps: Vec<_> = s.procs.iter().filter(|p| p.kind == ProcKind::App && p.pid != std::process::id()).collect();
        apps.sort_by_cached_key(|p| p.name.to_lowercase());
        apps.dedup_by_key(|p| p.pid);
        if app.gaming_ui.target.is_some_and(|t| !apps.iter().any(|p| p.pid == t)) {
            app.gaming_ui.target = None;
        }
        let title = |p: &crate::model::ProcInfo| match &p.window_title {
            Some(t) if !t.is_empty() => format!("{} — {}", p.name.trim_end_matches(".exe"), t),
            _ => p.name.clone(),
        };
        let label = app
            .gaming_ui
            .target
            .and_then(|t| apps.iter().find(|p| p.pid == t))
            .map(|p| title(p))
            .unwrap_or_else(|| "Pick a running game…".into());
        ui.horizontal_wrapped(|ui| {
            egui::ComboBox::from_id_salt("game_pick").selected_text(label).width(320.0).height(400.0).show_ui(ui, |ui| {
                for p in &apps {
                    let mut t = title(p);
                    if gaming::is_known_game(&p.name) {
                        t.push_str("  ");
                        t.push_str(ic::GAMING);
                    }
                    ui.selectable_value(&mut app.gaming_ui.target, Some(p.pid), t);
                }
            });
            if ui
                .add_enabled(app.gaming_ui.target.is_some(), egui::Button::new(util::strong(util::itext(ic::PLAY, "Start"))).min_size(vec2(96.0, 30.0)))
                .on_hover_text("Start Gaming Mode for the app picked on the left.")
                .on_disabled_hover_text("Pick a running game first.")
                .clicked()
                && let Some(pid) = app.gaming_ui.target
            {
                app.gaming.activate(pid, s, &app.settings.gaming);
            }
            match app.gaming_ui.boost_at {
                Some(t) => {
                    let left = 3.0 - t.elapsed().as_secs_f32();
                    if ui
                        .button(format!("Switch to your game… {:.0}  (cancel)", left.ceil().max(1.0)))
                        .on_hover_text("Click to cancel.")
                        .clicked()
                    {
                        app.gaming_ui.boost_at = None;
                    }
                }
                None => {
                    if ui
                        .button(util::itext(ic::TIMER, "Boost foreground app in 3 s"))
                        .on_hover_text("Click, then switch to your game. Gaming Mode starts for whatever is in front after 3 seconds.")
                        .clicked()
                    {
                        app.gaming_ui.boost_at = Some(Instant::now());
                    }
                }
            }
        });
        if let Some(t) = app.gaming_ui.target
            && let Some(p) = s.procs.iter().find(|p| p.pid == t)
            && !app.settings.gaming.games.iter().any(|g| g.eq_ignore_ascii_case(&p.name))
            && ui
                .small_button(format!("+ Auto-start whenever {} is in front", p.name))
                .on_hover_text("Add this exe to \"My games\": Gaming Mode then switches on by itself whenever it's the app in front.")
                .clicked()
        {
            app.settings.gaming.games.push(p.name.clone());
            app.mark_settings_dirty();
        }

        // Preview: exactly what would change.
        ui.add_space(8.0);
        ui.horizontal(|ui| {
            ui.label(util::strong("When it starts"));
            util::info_icon(ui, "A preview of exactly what Gaming Mode will change with your current options. Nothing changes until you press Start.");
        });
        let g = &app.settings.gaming;
        let (tpid, tname) = app
            .gaming_ui
            .target
            .and_then(|t| s.procs.iter().find(|p| p.pid == t))
            .map(|p| (p.pid, p.name.clone()))
            .unwrap_or((0, String::new()));
        let game = if tname.is_empty() { "the game".to_string() } else { tname.clone() };
        if g.game_priority_high {
            change_line(ui, ic::UP, format!("{game} → High priority"));
        }
        if g.disable_game_efficiency {
            change_line(ui, ic::LIGHTNING, format!("Efficiency mode off for {game} (if it was on)"));
        }
        if g.switch_power_plan {
            match &plans {
                Some(pl) => {
                    let cur = power::active(pl).map(|p| p.name.clone()).unwrap_or_else(|| "?".into());
                    match power::gaming_target(pl, &g.power_plan) {
                        Some(t) if power::active(pl).is_some_and(|a| a.guid == t.guid) => {
                            change_line(ui, ic::POWER, format!("Power plan stays {cur}"))
                        }
                        Some(t) => change_line(ui, ic::POWER, format!("Power plan: {cur} → {}", t.name)),
                        None => change_line(ui, ic::POWER, format!("Power plan stays {cur} (no High performance plan found)")),
                    }
                }
                None => change_line(ui, ic::POWER, "Power plan: checking…"),
            }
        }
        let (thr, sus) = gaming::planned(s, g, tpid, &tname);
        let fmt = |v: &[(String, usize)]| {
            v.iter().map(|(n, c)| if *c > 1 { format!("{n} ×{c}") } else { n.clone() }).collect::<Vec<_>>().join(", ")
        };
        if thr.is_empty() {
            change_line(ui, ic::LEAF, "Efficiency mode: none of your list is running");
        } else {
            change_line(ui, ic::LEAF, format!("Efficiency mode: {}", fmt(&thr)));
        }
        if !sus.is_empty() {
            change_line(ui, ic::PAUSE, format!("Suspend: {}", fmt(&sus)));
        }
    });
}

fn auto_card(app: &mut RustTm, ui: &mut Ui) -> bool {
    let mut changed = false;
    let hk_status = app.gaming_ui.hotkey.as_ref().map(|h| h.status());
    card_tip(ui, "Automatic start", "Let Gaming Mode switch itself on when you start playing, and off when the game closes.", |ui| {
        let g = &mut app.settings.gaming;
        changed |= toggle_row_tip(
            ui,
            "Start automatically",
            "When a game comes to the foreground. Stopping it yourself won't restart it for that game session.",
            "RustTM watches which app is in front. When it's a game (see Detect), Gaming Mode turns on; when the game closes it turns off and everything is restored.",
            &mut g.auto_detect,
        );
        sep(ui);
        ui.add_enabled_ui(g.auto_detect, |ui| {
            row_below_tip(ui, "Detect", "", "Which apps count as a game for the automatic start.", |ui| {
                for sc in AutoScope::ALL.iter() {
                    let tip = match sc {
                        AutoScope::MyList => "Only the exe names you added to \"My games\".",
                        AutoScope::KnownGames => "Your games plus RustTM's built-in list of popular games.",
                        AutoScope::AnyFullscreen => "Also any app that fills the whole screen for 2 seconds (except browsers, video players, Explorer and RustTM).",
                    };
                    if choice(ui, g.auto_scope == *sc, sc.label(), tip) && g.auto_scope != *sc {
                        g.auto_scope = *sc;
                        changed = true;
                    }
                }
            });
            let hint = match g.auto_scope {
                AutoScope::MyList => "Only the exe names in “My games” below.",
                AutoScope::KnownGames => "Your games plus a built-in list of popular games (Tekken 8, Valorant, CS2, Fortnite, Apex, Overwatch, CoD, GTA V…).",
                AutoScope::AnyFullscreen => {
                    "Also any app that fills its monitor (fullscreen or borderless) for 2 seconds. Browsers, video players, Explorer and RustTM are ignored."
                }
            };
            ui.label(RichText::new(hint).small().weak());
        });
        sep(ui);
        row_below_tip(
            ui,
            "Hotkey",
            "Toggles Gaming Mode for the app in front — works while you're in the game.",
            "A global keyboard shortcut: press it while playing to start Gaming Mode for the game in front, press again to stop. Pick another combination if a game already uses it.",
            |ui| {
                changed |= toggle(ui, &mut g.hotkey_enabled).on_hover_text("Turn the Gaming Mode hotkey on or off.").changed();
                ui.add_enabled_ui(g.hotkey_enabled, |ui| {
                    egui::ComboBox::from_id_salt("hotkey_pick").selected_text(g.hotkey.clone()).width(140.0).show_ui(ui, |ui| {
                        for k in HOTKEY_PRESETS {
                            changed |= ui.selectable_value(&mut g.hotkey, (*k).to_string(), *k).changed();
                        }
                    });
                });
                match hk_status {
                    Some(HotkeyStatus::Active) => {
                        ui.label(RichText::new(util::itext(ic::CHECK, "ready")).color(GREEN)).on_hover_text("The shortcut is registered and works in any app.");
                    }
                    Some(HotkeyStatus::Failed) => {
                        ui.label(RichText::new(util::itext(ic::WARNING, "in use by another app")).color(ui.visuals().warn_fg_color))
                            .on_hover_text("Another program already registered this shortcut. Pick a different one.");
                    }
                    _ => {}
                }
            },
        );
    });
    changed
}

fn boost_card(app: &mut RustTm, ui: &mut Ui, ctx: &egui::Context) -> bool {
    let mut changed = false;
    let plans = app.gaming_ui.plans();
    let mut refresh = false;
    let mut toast: Option<(String, bool)> = None;
    card_tip(ui, "Boost", "What Gaming Mode does for the game itself and for Windows' power settings.", |ui| {
        let g = &mut app.settings.gaming;
        changed |= toggle_row_tip(
            ui,
            "Set the game to High priority",
            "Windows gives the game's threads the CPU first. Restored afterwards.",
            "Priority decides who gets the CPU first when several programs want it. High makes Windows run the game before normal apps. It's put back to what it was when Gaming Mode stops.",
            &mut g.game_priority_high,
        );
        sep(ui);
        changed |= toggle_row_tip(
            ui,
            "Turn off efficiency mode for the game",
            "If Windows (or you) put the game in efficiency mode, switch it off while playing.",
            "Efficiency mode (EcoQoS) runs a program slowly on power-saving cores. Games should never be in it; this makes sure they aren't.",
            &mut g.disable_game_efficiency,
        );
        sep(ui);
        changed |= toggle_row_tip(
            ui,
            "Switch power plan while gaming",
            "Your current plan is restored when Gaming Mode stops.",
            "Switches Windows to a faster power plan (High performance or Ultimate Performance) while you play: the CPU ramps up faster and saves less power. Your own plan comes back afterwards.",
            &mut g.switch_power_plan,
        );
        ui.add_enabled_ui(g.switch_power_plan, |ui| {
            row_tip(ui, "Plan to use", "", "Which Windows power plan to use while gaming. Best available picks Ultimate Performance if it exists, else High performance.", |ui| {
                let list = plans.clone().unwrap_or_default();
                let sel = if g.power_plan.is_empty() {
                    match power::gaming_target(&list, "") {
                        Some(p) => format!("Best available ({})", p.name),
                        None => "Best available".into(),
                    }
                } else {
                    list.iter().find(|p| p.guid == g.power_plan).map(|p| p.name.clone()).unwrap_or_else(|| "Best available".into())
                };
                egui::ComboBox::from_id_salt("plan_pick").selected_text(sel).width(240.0).show_ui(ui, |ui| {
                    changed |= ui.selectable_value(&mut g.power_plan, String::new(), "Best available (Ultimate → High performance)").changed();
                    for p in &list {
                        changed |= ui.selectable_value(&mut g.power_plan, p.guid.clone(), &p.name).changed();
                    }
                });
            });
            if let Some(list) = &plans {
                let cur = power::active(list).map(|p| p.name.as_str()).unwrap_or("unknown");
                ui.horizontal_wrapped(|ui| {
                    ui.label(RichText::new(format!("Active now: {cur}")).small().weak());
                    if !list.iter().any(power::is_ultimate)
                        && ui
                            .small_button("Add “Ultimate Performance” plan")
                            .on_hover_text("Adds Windows' hidden Ultimate Performance plan (powercfg -duplicatescheme e9a42b02-…). It only adds the plan; it doesn't switch to it.")
                            .clicked()
                    {
                        toast = Some(match power::add_ultimate() {
                            Ok(n) => (format!("Added power plan: {n}"), false),
                            Err(e) => (format!("Couldn't add the plan: {e}"), true),
                        });
                        refresh = true;
                    }
                });
            }
            ui.label(
                RichText::new(
                    "Tip: on AMD Ryzen with AMD's chipset driver, Balanced is usually just as fast in games; the gain from High/Ultimate is mostly lower latency when clocks ramp up.",
                )
                .small()
                .weak(),
            );
        });
    });
    if let Some((t, e)) = toast {
        app.toast(t, e);
    }
    if refresh {
        app.gaming_ui.refresh_plans(ctx, true);
    }
    changed
}

fn overlay_card(app: &mut RustTm, ui: &mut Ui) -> bool {
    let mut changed = false;
    card_tip(ui, "Stats overlay", "A small always-on-top box with live stats, shown while Gaming Mode runs.", |ui| {
        let g = &mut app.settings.gaming;
        changed |= toggle_row_tip(
            ui,
            "Show overlay while gaming",
            "Small always-on-top box over borderless / windowed games. Exclusive-fullscreen games draw over everything, so it may not show there.",
            "Shows CPU, GPU, temperature and memory in a corner of the screen while Gaming Mode is on.",
            &mut g.show_overlay,
        );
        let o = &mut g.overlay;
        ui.add_enabled_ui(g.show_overlay, |ui| {
            sep(ui);
            row_below_tip(ui, "Position", "", "Which corner of the game's monitor the overlay sits in.", |ui| {
                for c in Corner::ALL.iter() {
                    if choice(ui, o.corner == *c, c.label(), "Put the overlay in this corner.") && o.corner != *c {
                        o.corner = *c;
                        changed = true;
                    }
                }
            });
            sep(ui);
            row_tip(ui, "Opacity", "Below 100% the overlay is see-through.", "How solid the overlay is. Lower values let the game show through it.", |ui| {
                let mut pct = o.opacity * 100.0;
                if widgets::slider_f32(ui, &mut pct, 30.0..=100.0, 5.0, &|v| format!("{v:.0} %")).changed() {
                    o.opacity = pct / 100.0;
                    changed = true;
                }
            });
            sep(ui);
            changed |= toggle_row_tip(ui, "Compact", "One line instead of a small table.", "Shows all values on a single line, taking less room on screen.", &mut o.compact);
            sep(ui);
            changed |= toggle_row_tip(
                ui,
                "Click-through",
                "Mouse clicks pass through the overlay to the game.",
                "When on, the overlay ignores the mouse: clicks land in the game underneath. Turn off if you want to drag or click the overlay.",
                &mut o.click_through,
            );
            sep(ui);
            ui.horizontal(|ui| {
                ui.label("Show");
                util::info_icon(ui, "Which values the overlay shows.");
            });
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing.x = 16.0;
                let items: [(&mut bool, &str, &str); 9] = [
                    (&mut o.show_fps, "FPS", "Frames per second of the game. Needs RustTM to run as administrator; never shown for apps that aren't games."),
                    (&mut o.show_net, "Ping & network", "How fast the internet answers (measured to Cloudflare's 1.1.1.1), download and upload speed."),
                    (&mut o.show_cpu, "CPU", "Total CPU usage of the PC."),
                    (&mut o.show_gpu, "GPU", "How busy the graphics card is."),
                    (&mut o.show_gpu_temp, "GPU temperature", "Graphics card temperature (NVIDIA cards)."),
                    (&mut o.show_vram, "VRAM", "Graphics card memory in use."),
                    (&mut o.show_ram, "RAM", "System memory in use."),
                    (&mut o.show_game, "Game CPU / RAM", "CPU and memory used by the game itself."),
                    (&mut o.show_clock, "Clock", "The current time."),
                ];
                for (v, label, tip) in items {
                    changed |= widgets::checkbox(ui, v, label).on_hover_text(tip).changed();
                }
            });
        });
    });
    changed
}

/// Exe-name list as removable chips + an add box. Returns true if the list changed.
fn chips(ui: &mut Ui, id: &str, list: &mut Vec<String>, new: &mut String, hint: &str) -> bool {
    let mut changed = false;
    let mut remove = None;
    ui.horizontal_wrapped(|ui| {
        ui.spacing_mut().item_spacing = vec2(6.0, 6.0);
        if list.is_empty() {
            ui.label(RichText::new("Empty").weak().italics());
        }
        for (i, item) in list.iter().enumerate() {
            let v = ui.visuals().clone();
            // A frame doesn't wrap to the next line by itself.
            let text = ui.painter().layout_no_wrap(item.clone(), egui::TextStyle::Body.resolve(ui.style()), Color32::WHITE).size().x;
            if i > 0 && ui.available_size_before_wrap().x < text + 60.0 {
                ui.end_row();
            }
            Frame::new()
                .fill(v.widgets.inactive.weak_bg_fill)
                .stroke(v.widgets.inactive.bg_stroke)
                .corner_radius(egui::CornerRadius::same(12))
                .inner_margin(Margin { left: 10, right: 4, top: 2, bottom: 2 })
                .show(ui, |ui| {
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = 4.0;
                        ui.label(item);
                        if ui
                            .add(egui::Button::new(RichText::new(ic::CLOSE).family(util::icons()).small()).frame(false))
                            .on_hover_text("Remove from this list")
                            .clicked()
                        {
                            remove = Some(i);
                        }
                    });
                });
        }
    });
    if let Some(i) = remove {
        list.remove(i);
        changed = true;
    }
    ui.horizontal(|ui| {
        let r = ui.add(
            egui::TextEdit::singleline(new).id_salt(id).hint_text(hint).desired_width((ui.available_width() - 60.0).max(120.0)),
        );
        let enter = r.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
        if (ui.button("Add").on_hover_text("Add this exe name to the list (\".exe\" is added if missing).").clicked() || enter)
            && !new.trim().is_empty()
        {
            let mut v = new.trim().trim_matches('"').to_string();
            if let Some(file) = std::path::Path::new(&v).file_name() {
                v = file.to_string_lossy().into_owned();
            }
            if !v.to_lowercase().ends_with(".exe") {
                v.push_str(".exe");
            }
            if !list.iter().any(|x| x.eq_ignore_ascii_case(&v)) {
                list.push(v);
                changed = true;
            }
            new.clear();
        }
    });
    changed
}

fn lists_card(app: &mut RustTm, ui: &mut Ui) -> bool {
    let mut changed = false;
    card_tip(ui, "Lists", "Exe names (like Spotify.exe) that Gaming Mode treats specially. Find an app's exe name on the Processes page (hover its name).", |ui| {
        let g = &mut app.settings.gaming;
        let st = &mut app.gaming_ui;
        ui.columns(2, |cols| {
            cols[0].label(util::strong("My games"));
            cols[0].label(RichText::new("Auto-start when one of these is in front.").small().weak());
            changed |= chips(&mut cols[0], "add_game", &mut g.games, &mut st.new_game, "e.g. TekkenGame-Win64-Shipping.exe");
            cols[1].label(util::strong("Efficiency mode while gaming"));
            cols[1].label(RichText::new("Background apps slowed down (EcoQoS + low priority).").small().weak());
            changed |= chips(&mut cols[1], "add_thr", &mut g.throttle, &mut st.new_throttle, "e.g. OneDrive.exe");
        });
        sep(ui);
        ui.columns(2, |cols| {
            cols[0].label(util::strong("Suspend while gaming"));
            cols[0].label(
                RichText::new("Frozen completely until Gaming Mode stops. Don't add voice chat or launchers your game needs.")
                    .small()
                    .color(cols[0].visuals().warn_fg_color),
            );
            changed |= chips(&mut cols[0], "add_sus", &mut g.suspend, &mut st.new_suspend, "e.g. Spotify.exe");
            cols[1].label(util::strong("Never auto-start for"));
            cols[1].label(RichText::new("Fullscreen apps that aren't games.").small().weak());
            changed |= chips(&mut cols[1], "add_never", &mut g.never_auto, &mut st.new_never, "e.g. Photoshop.exe");
        });
        sep(ui);
        egui::CollapsingHeader::new(format!("Built-in popular games ({})", gaming::KNOWN_GAMES.len())).show(ui, |ui| {
            ui.label(RichText::new(gaming::KNOWN_GAMES.join(" · ")).small().weak());
            ui.label(RichText::new("Minecraft Java runs as javaw.exe — add it to My games if you want it.").small().weak());
        });
        ui.label(
            RichText::new("Never touched, whatever the lists say: Windows essentials, GPU/audio drivers and anti-cheat (Vanguard, EasyAntiCheat, BattlEye, FACEIT).")
                .small()
                .weak(),
        );
    });
    changed
}

fn activity_card(app: &mut RustTm, ui: &mut Ui) {
    card_tip(ui, "Activity", "A log of what Gaming Mode did and why, newest first. It's kept only while RustTM runs.", |ui| {
        ui.horizontal(|ui| {
            ui.label(RichText::new(format!("{} entries", app.gaming.log.len())).small().weak());
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if ui.small_button("Clear").on_hover_text("Empty the activity log.").clicked() {
                    app.gaming.log.clear();
                }
            });
        });
        Frame::new()
            .fill(ui.visuals().extreme_bg_color)
            .corner_radius(ui.visuals().widgets.inactive.corner_radius)
            .inner_margin(8)
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                egui::ScrollArea::vertical().max_height(220.0).auto_shrink([false, true]).show(ui, |ui| {
                    if app.gaming.log.is_empty() {
                        ui.label(RichText::new("Nothing yet.").weak());
                    }
                    let warn = ui.visuals().warn_fg_color;
                    let weak = ui.visuals().weak_text_color();
                    let accent = ui.visuals().hyperlink_color;
                    for l in app.gaming.log.iter().rev().take(150) {
                        let (icon, color) = match l.kind {
                            LogKind::On => (ic::PLAY, GREEN),
                            LogKind::Off => (ic::STOP, accent),
                            LogKind::Good => (ic::CHECK, GREEN),
                            LogKind::Warn => (ic::WARNING, warn),
                            LogKind::Info => ("•", weak),
                        };
                        ui.horizontal_wrapped(|ui| {
                            ui.label(RichText::new(&l.time).monospace().small().color(weak));
                            ui.label(RichText::new(icon).color(color));
                            let t = RichText::new(&l.text);
                            ui.label(if matches!(l.kind, LogKind::On | LogKind::Off) { t.family(util::semibold()).strong() } else { t });
                        });
                    }
                });
            });
    });
}
