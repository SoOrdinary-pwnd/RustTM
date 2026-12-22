//! Settings page (Windows 11 style cards) + small shared widgets (card, row, toggle switch).

use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Instant;

use egui::{
    Align, Color32, CornerRadius, Frame, Layout, Margin, Rect, Response, RichText, Sense, Stroke, StrokeKind, Ui,
    pos2, vec2,
};

use super::{Page, RustTm, theme, util, widgets};
use crate::settings::{Settings, ThemeChoice};
use crate::sys::taskmgr_hook::{self, Action, Hook};
use crate::sys::winutil;

fn autostart_enabled() -> bool {
    crate::sys::shell_integration::run_at_login()
}

/// Same Run entry the installer writes: `"rusttm.exe" --minimized`.
fn set_autostart(on: bool) -> Result<(), String> {
    crate::sys::shell_integration::set_run_at_login(on)
}

// ---------------- shared widgets ----------------

/// Windows 11 style on/off switch (40 × 20).
pub(super) fn toggle(ui: &mut Ui, on: &mut bool) -> Response {
    let h = 20.0;
    let (rect, mut resp) = ui.allocate_exact_size(vec2(h * 2.0, h), Sense::click());
    if resp.clicked() {
        *on = !*on;
        resp.mark_changed();
    }
    resp.widget_info(|| egui::WidgetInfo::selected(egui::Role::Switch, ui.is_enabled(), *on, ""));
    if ui.is_rect_visible(rect) {
        let t = ui.ctx().animate_bool_responsive(resp.id, *on);
        let v = ui.visuals();
        let enabled = ui.is_enabled();
        let accent = if enabled { v.hyperlink_color } else { v.weak_text_color() };
        let radius = rect.height() / 2.0;
        let off_stroke = if v.dark_mode { Color32::from_white_alpha(150) } else { Color32::from_black_alpha(140) };
        let painter = ui.painter();
        if *on {
            let fill = if resp.hovered() { accent.gamma_multiply(0.9) } else { accent };
            painter.rect_filled(rect, CornerRadius::same(radius as u8), fill);
        } else {
            let fill = if resp.hovered() { v.widgets.hovered.weak_bg_fill } else { v.widgets.inactive.weak_bg_fill };
            painter.rect(rect.shrink(0.5), CornerRadius::same(radius as u8), fill, Stroke::new(1.0, off_stroke), StrokeKind::Inside);
        }
        let x = egui::lerp((rect.left() + radius)..=(rect.right() - radius), t);
        let knob_r = if resp.is_pointer_button_down_on() {
            radius * 0.6
        } else if resp.hovered() {
            radius * 0.56
        } else {
            radius * 0.46
        };
        let knob = if *on { super::widgets::on_color(accent) } else { off_stroke };
        painter.circle_filled(pos2(x, rect.center().y), knob_r, knob);
    }
    resp.on_hover_cursor(egui::CursorIcon::PointingHand)
}

/// A rounded card with an optional heading above it.
pub(super) fn card<R>(ui: &mut Ui, title: &str, add: impl FnOnce(&mut Ui) -> R) -> R {
    card_tip(ui, title, "", add)
}

/// Heading of the card that holds the Task Manager switch.
pub(super) const TASKMGR_CARD: &str = "Task Manager replacement";
pub(super) const ISLAND_CARD: &str = "Dynamic Island, mini monitor & background";

/// A setting to scroll to: asked for when, first shown when, and the frame it was last found in
/// (some titles appear twice: the first one counts).
#[derive(Clone)]
struct Jump {
    title: &'static str,
    asked: f64,
    since: Option<f64>,
    frame: u64,
}

fn jump_id() -> egui::Id {
    egui::Id::unique("settings-jump")
}

/// Scroll to the card or setting titled `title` when its page is next shown, and point it out.
pub(super) fn jump_to(ctx: &egui::Context, title: &'static str) {
    let asked = ctx.input(|i| i.time);
    ctx.data_mut(|d| d.insert_temp(jump_id(), Jump { title, asked, since: None, frame: 0 }));
    ctx.request_repaint();
}

/// Strength (0..1) of the highlight on something that was just jumped to; also scrolls there.
/// Call right before drawing it.
pub(crate) fn jumped(ui: &mut Ui, title: &str) -> f32 {
    let Some(mut j) = ui.data(|d| d.get_temp::<Jump>(jump_id())) else { return 0.0 };
    let now = ui.input(|i| i.time);
    // Not on this page after all: forget it instead of jumping there some other day.
    if j.since.is_none() && now - j.asked > 3.0 {
        ui.data_mut(|d| d.remove::<Jump>(jump_id()));
        return 0.0;
    }
    let frame = ui.ctx().cumulative_frame_nr();
    if j.title != title || j.frame == frame {
        return 0.0;
    }
    let since = *j.since.get_or_insert(now);
    let t = now - since;
    if t > 2.2 {
        ui.data_mut(|d| d.remove::<Jump>(jump_id()));
        return 0.0;
    }
    j.frame = frame;
    ui.data_mut(|d| d.insert_temp(jump_id(), j));
    // For a moment: what's above may still be settling into its final height.
    if t < 0.35 {
        ui.scroll_to_cursor(Some(egui::Align::Center));
    }
    ui.ctx().request_repaint();
    ((2.2 - t) / 0.8).clamp(0.0, 1.0) as f32
}

/// Title of a setting, lit up when it was just jumped to.
pub(crate) fn title_label(ui: &mut Ui, title: &str) -> Response {
    let glow = jumped(ui, title);
    let back = ui.painter().add(egui::Shape::Noop);
    let r = ui.label(title);
    if glow > 0.0 {
        let c = ui.visuals().hyperlink_color.gamma_multiply(glow);
        ui.painter().set(back, egui::Shape::rect_filled(r.rect.expand2(egui::vec2(6.0, 3.0)), 6.0, c.gamma_multiply(0.3)));
        ui.painter().rect_stroke(r.rect.expand2(egui::vec2(6.0, 3.0)), 6.0, Stroke::new(1.5, c), StrokeKind::Inside);
    }
    r
}

/// A card whose heading has an ⓘ explanation.
pub(super) fn card_tip<R>(ui: &mut Ui, title: &str, tip: &str, add: impl FnOnce(&mut Ui) -> R) -> R {
    let glow = jumped(ui, title);
    ui.add_space(8.0);
    if !title.is_empty() {
        ui.horizontal(|ui| {
            ui.label(util::strong(title));
            if !tip.is_empty() {
                util::info_icon(ui, tip);
            }
        });
        ui.add_space(2.0);
    }
    let v = ui.visuals().clone();
    Frame::new()
        .fill(v.faint_bg_color)
        .stroke(if glow > 0.0 {
            Stroke::new(2.0, v.hyperlink_color.gamma_multiply(glow))
        } else {
            v.widgets.noninteractive.bg_stroke
        })
        .corner_radius(v.window_corner_radius)
        .inner_margin(Margin::symmetric(16, 12))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            add(ui)
        })
        .inner
}

/// Title (with its explanation on hover and an ⓘ) + optional grey description.
fn row_text(ui: &mut Ui, title: &str, desc: &str, tip: &str) {
    ui.horizontal(|ui| {
        let r = title_label(ui, title);
        if !tip.is_empty() {
            r.on_hover_text(tip);
            util::info_icon(ui, tip);
        }
    });
    if !desc.is_empty() {
        ui.label(RichText::new(desc).small().weak());
    }
}

/// Setting row: title + description on the left, the control on the right.
pub(super) fn row<R>(ui: &mut Ui, title: &str, desc: &str, add: impl FnOnce(&mut Ui) -> R) -> R {
    row_tip(ui, title, desc, "", add)
}

/// `row` with a hover explanation.
pub(super) fn row_tip<R>(ui: &mut Ui, title: &str, desc: &str, tip: &str, add: impl FnOnce(&mut Ui) -> R) -> R {
    let mut out = None;
    ui.horizontal(|ui| {
        let w = ui.available_width();
        ui.vertical(|ui| {
            ui.set_width((w * 0.55).max(200.0).min(w - 160.0).max(120.0));
            row_text(ui, title, desc, tip);
        });
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| out = Some(add(ui)));
    });
    out.expect("row content")
}

/// Setting with its controls on their own line (for wide controls).
#[allow(dead_code)] // shared helper for the other pages
pub(super) fn row_below<R>(ui: &mut Ui, title: &str, desc: &str, add: impl FnOnce(&mut Ui) -> R) -> R {
    row_below_tip(ui, title, desc, "", add)
}

/// `row_below` with a hover explanation.
pub(super) fn row_below_tip<R>(ui: &mut Ui, title: &str, desc: &str, tip: &str, add: impl FnOnce(&mut Ui) -> R) -> R {
    row_text(ui, title, desc, tip);
    ui.add_space(2.0);
    ui.horizontal_wrapped(add).inner
}

pub(super) fn sep(ui: &mut Ui) {
    ui.add_space(3.0);
    let r = ui.available_rect_before_wrap();
    let y = r.top();
    ui.painter().hline(r.x_range(), y, ui.visuals().widgets.noninteractive.bg_stroke);
    ui.add_space(4.0);
}

/// Row with a toggle switch; returns true if it changed.
#[allow(dead_code)] // shared helper for the other pages
pub(super) fn toggle_row(ui: &mut Ui, title: &str, desc: &str, value: &mut bool) -> bool {
    toggle_row_tip(ui, title, desc, "", value)
}

/// `toggle_row` with a hover explanation (on the title, the ⓘ and the switch).
pub(super) fn toggle_row_tip(ui: &mut Ui, title: &str, desc: &str, tip: &str, value: &mut bool) -> bool {
    row_tip(ui, title, desc, tip, |ui| {
        let r = toggle(ui, value);
        let changed = r.changed();
        if !tip.is_empty() {
            r.on_hover_text(tip);
        }
        changed
    })
}

/// Option button for a small set of choices (Fluent "selectable" pill) with a tooltip.
pub(super) fn choice(ui: &mut Ui, selected: bool, label: &str, tip: &str) -> bool {
    let r = ui.selectable_label(selected, label);
    let r = if tip.is_empty() { r } else { r.on_hover_text(tip) };
    r.clicked()
}

// ---------------- page ----------------

const ACCENTS: &[(&str, [u8; 3])] = &[
    ("Blue", [0, 120, 212]),
    ("Purple", [140, 90, 240]),
    ("Pink", [227, 0, 140]),
    ("Red", [232, 40, 50]),
    ("Orange", [247, 99, 12]),
    ("Gold", [255, 185, 0]),
    ("Green", [16, 170, 80]),
    ("Teal", [0, 178, 148]),
    ("Cyan", [0, 183, 195]),
];

const START_PAGES: &[(&str, &str)] = &[
    ("processes", "Processes"),
    ("performance", "Performance"),
    ("services", "Services"),
    ("startup", "Startup apps"),
    ("gaming", "Gaming Mode"),
    ("tools", "Tools"),
    ("settings", "Settings"),
];

// ---------- "Always open as administrator" (scheduled task, one UAC prompt) ----------

static ADMIN_BUSY: AtomicBool = AtomicBool::new(false);
/// (wanted on, result) of the last change, picked up by the next frame.
static ADMIN_RESULT: Mutex<Option<(bool, Result<(), String>)>> = Mutex::new(None);

fn admin_task_set(app: &RustTm, on: bool) {
    if ADMIN_BUSY.swap(true, Ordering::AcqRel) {
        return;
    }
    let ctx = app.ctx_clone();
    std::thread::spawn(move || {
        use crate::sys::admin_task;
        let r = if winutil::is_admin() {
            if on { admin_task::create() } else { admin_task::delete() }
        } else {
            let job = if on { "admin-task" } else { "admin-task-off" };
            crate::sys::shell_integration::run_elevated_and_wait(
                &format!("{} {job}", crate::setup::SETUP_ADMIN_FLAG),
                std::time::Duration::from_secs(120),
            )
            .and_then(|code| if code == 0 { Ok(()) } else { Err(format!("The helper reported error {code}.")) })
        };
        *ADMIN_RESULT.lock().unwrap_or_else(|e| e.into_inner()) = Some((on, r));
        ADMIN_BUSY.store(false, Ordering::Release);
        ctx.request_repaint();
    });
}

fn admin_card(app: &mut RustTm, ui: &mut Ui) {
    if let Some((on, r)) = ADMIN_RESULT.lock().unwrap_or_else(|e| e.into_inner()).take() {
        match r {
            Ok(()) => {
                app.settings.always_admin = on;
                app.settings.save();
                // Switch to the elevated copy right away (no prompt: the task does it).
                if on && !app.is_admin {
                    app.gaming.deactivate();
                    if crate::sys::admin_task::launch(&["--elevated".to_string()]) {
                        std::process::exit(0);
                    }
                }
                app.toast(
                    if on {
                        "RustTM will open as administrator from now on, without asking."
                    } else {
                        "RustTM will open as a normal user again."
                    },
                    false,
                );
            }
            Err(e) => app.toast(format!("Couldn't change it: {e}"), true),
        }
    }
    let busy = ADMIN_BUSY.load(Ordering::Acquire);
    let mut on = app.settings.always_admin;
    let r = row_tip(
        ui,
        "Always open as administrator (Recommended)",
        "No more “Restart as administrator”, and no permission prompt each time",
        "RustTM opens with administrator rights every time: from Start, the desktop, the taskbar, the Dynamic Island \
         and when Windows starts. Windows asks for permission once, now, to set this up (a task named \
         “RustTM (Administrator)” in Task Scheduler). Turning it off or uninstalling RustTM removes it.",
        |ui| ui.add_enabled_ui(!busy, |ui| toggle(ui, &mut on)).inner,
    );
    if r.changed() {
        admin_task_set(app, on);
    }
    if busy {
        ui.horizontal(|ui| {
            ui.spinner();
            ui.label(RichText::new("Waiting for administrator permission…").weak());
        });
    }
}

/// Returns true when the setting changed.
fn updates_card(app: &mut RustTm, ui: &mut Ui) -> bool {
    use crate::sys::update::{self, State};
    let ctx = ui.ctx().clone();
    let changed = toggle_row_tip(
        ui,
        "Update RustTM automatically",
        "Off unless you turn it on. Looks on GitHub once a day.",
        "RustTM asks github.com once a day whether there is a new version, downloads its installer, checks that it is \
         exactly the file GitHub lists, and installs it the next time you open RustTM. Your settings stay. Windows may \
         ask for permission, like when you install it by hand. While this is off, RustTM never contacts GitHub by itself.",
        &mut app.settings.auto_update,
    );
    sep(ui);
    let st = update::state();
    let desc = match &st {
        State::Idle => "Check whether there is a newer one.".to_string(),
        State::Checking => "Asking GitHub…".into(),
        State::Newest => "This is the newest version.".into(),
        State::Available(r) => format!("Version {} is available.", r.version),
        State::Downloading(v, p) => format!("Downloading version {v}… {:.0} %", p * 100.0),
        State::Ready(v) => format!("Version {v} is ready. RustTM closes, updates and opens again."),
        State::Failed(e) => e.clone(),
    };
    row(ui, &format!("Version {}", update::CURRENT), &desc, |ui| match &st {
        State::Checking | State::Downloading(..) => {
            ui.spinner();
        }
        State::Available(_) => {
            if ui.button(util::itext(util::ic::REFRESH, "Update now")).on_hover_text("Download it, check it and install it.").clicked() {
                update::fetch(&ctx);
            }
        }
        State::Ready(_) => {
            if ui.button(util::itext(util::ic::REFRESH, "Install now")).clicked() {
                // Put back what Gaming Mode changed before closing.
                app.gaming.deactivate();
                app.settings.save();
                if update::install() {
                    std::process::exit(0);
                }
                app.toast("The update couldn't be started. Download it from the releases page.", true);
            }
        }
        _ => {
            if ui.button(util::itext(util::ic::REFRESH, "Check now")).on_hover_text("Asks GitHub once, now.").clicked() {
                update::check(&ctx);
            }
            if matches!(st, State::Failed(_)) && ui.button(util::itext(util::ic::WORLD, "Releases page")).clicked() {
                winutil::open_url(update::RELEASES);
            }
        }
    });
    changed
}

static TM_BUSY: AtomicBool = AtomicBool::new(false);
static TM_STATUS: Mutex<Option<(Instant, taskmgr_hook::Status)>> = Mutex::new(None);

fn tm_status() -> taskmgr_hook::Status {
    let mut g = TM_STATUS.lock().unwrap_or_else(|e| e.into_inner());
    match &*g {
        Some((t, s)) if t.elapsed().as_secs_f32() < 3.0 => s.clone(),
        _ => {
            let s = taskmgr_hook::status();
            *g = Some((Instant::now(), s.clone()));
            s
        }
    }
}

fn tm_invalidate() {
    *TM_STATUS.lock().unwrap_or_else(|e| e.into_inner()) = None;
}

fn tm_run(app: &RustTm, action: Action) {
    if TM_BUSY.swap(true, Ordering::AcqRel) {
        return;
    }
    let ctx = app.ctx_clone();
    app.spawn_action(move || {
        let r = taskmgr_hook::request(action);
        TM_BUSY.store(false, Ordering::Release);
        tm_invalidate();
        ctx.request_repaint();
        r
    });
}

pub fn show(app: &mut RustTm, ui: &mut Ui) {
    ui.horizontal(|ui| util::page_title(ui, "Settings", "Everything here is saved automatically to %APPDATA%\\RustTM\\settings.toml. Hover any option to see what it does."));
    ui.label(RichText::new("Changes are saved automatically.").small().weak());
    ui.add_space(4.0);
    egui::ScrollArea::vertical().id_salt("settings").auto_shrink([false, false]).show(ui, |ui| {
        // Keep a right margin so cards don't touch the window edge.
        ui.set_max_width((ui.available_width() - 18.0).min(1000.0));
        let mut theme_changed = false;
        let mut changed = false;

        // ---------- Appearance ----------
        card_tip(ui, "Appearance", "How RustTM looks. None of these change how much CPU or GPU RustTM uses, except Animated background.", |ui| {
            row_text(
                ui,
                "Theme",
                "Pick a look. Gradient themes show through the panels (see Transparency).",
                "Colours of the whole window. System follows Windows' light / dark mode. Windows Mica lets the real Windows 11 backdrop show through (needs a restart of RustTM).",
            );
            ui.add_space(6.0);
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing = vec2(10.0, 10.0);
                for t in ThemeChoice::ALL {
                    if theme_tile(ui, t, app.settings.theme == t).clicked() && app.settings.theme != t {
                        app.settings.theme = t;
                        theme_changed = true;
                    }
                }
            });
            ui.add_space(6.0);
            sep(ui);
            row_below_tip(
                ui,
                "Accent colour",
                "Used for selections, switches and highlights.",
                "The highlight colour for selected rows, switches, sliders and links. Changing it costs nothing: it's just a different colour, it doesn't make RustTM use more GPU.",
                |ui| {
                    theme_changed |= accent_picker(ui, &mut app.settings);
                },
            );
            sep(ui);
            row_tip(ui, "Corner roundness", "", "How rounded cards, buttons and menus are. 0 px = square corners like classic Windows; 8 px = Windows 11.", |ui| {
                theme_changed |= widgets::slider_f32(ui, &mut app.settings.corner_radius, 0.0..=14.0, 1.0, &|v| format!("{v:.0} px")).changed();
            });
            sep(ui);
            row_tip(
                ui,
                "Transparency",
                "How much of the theme background shows through panels.",
                "0 % = solid panels. Higher values let the theme's gradient colours shine through the sidebar and cards (a glass look). Pure Black and Graphite stay mostly solid.",
                |ui| {
                    let mut pct = app.settings.transparency * 100.0;
                    if widgets::slider_f32(ui, &mut pct, 0.0..=100.0, 5.0, &|v| format!("{v:.0} %")).changed() {
                        app.settings.transparency = pct / 100.0;
                        theme_changed = true;
                    }
                },
            );
            sep(ui);
            row_tip(
                ui,
                "UI scale",
                "Applied when you release the slider.",
                "Zooms the whole RustTM window (text, icons and spacing) on top of Windows' display scaling. 100 % = Windows' own size.",
                |ui| {
                    let mut pct = app.settings.ui_scale * 100.0;
                    let r = widgets::slider_f32(ui, &mut pct, 80.0..=160.0, 5.0, &|v| format!("{v:.0} %"));
                    if r.changed() {
                        app.settings.ui_scale = pct / 100.0;
                        changed = true;
                    }
                    if r.drag_stopped() || (r.changed() && !r.dragged()) {
                        theme_changed = true;
                    }
                },
            );
            sep(ui);
            row_tip(
                ui,
                "Text size",
                "Applied when you release the slider.",
                "Size of normal text. 14 pt is the Windows 11 default; captions, headings and titles scale with it.",
                |ui| {
                    let r = widgets::slider_f32(ui, &mut app.settings.font_size, 11.0..=17.0, 0.5, &|v| format!("{v:.1} pt"));
                    changed |= r.changed();
                    if r.drag_stopped() || (r.changed() && !r.dragged()) {
                        theme_changed = true;
                    }
                },
            );
            sep(ui);
            theme_changed |= toggle_row_tip(
                ui,
                "Compact layout",
                "Smaller rows and spacing, fits more on screen.",
                "Shorter table rows and tighter spacing everywhere, so more processes fit on screen.",
                &mut app.settings.compact,
            );
            sep(ui);
            theme_changed |= toggle_row_tip(
                ui,
                "Animated background",
                "Slowly moving colours on gradient themes.",
                "The coloured blobs of gradient themes drift slowly. This redraws the window up to 30 times a second while RustTM is in front and you're using it, so it uses a little GPU. It stops by itself when RustTM is in the background.",
                &mut app.settings.animated_background,
            );
        });

        // ---------- Behaviour ----------
        card_tip(ui, "Behaviour", "How RustTM behaves while you use it.", |ui| {
            row_tip(ui, "Start page", "Page shown when RustTM opens.", "The page RustTM shows first when you open it.", |ui| {
                let cur = START_PAGES.iter().find(|(k, _)| *k == app.settings.start_page).map(|p| p.1).unwrap_or("Processes");
                egui::ComboBox::from_id_salt("start_page").selected_text(cur).width(160.0).show_ui(ui, |ui| {
                    for (k, label) in START_PAGES {
                        if ui.selectable_label(app.settings.start_page == *k, *label).clicked() {
                            app.settings.start_page = (*k).to_string();
                            changed = true;
                        }
                    }
                });
            });
            sep(ui);
            changed |= toggle_row_tip(
                ui,
                "Ask before ending a task",
                "Show a confirmation before ending a single process.",
                "Ending a task closes the program immediately; anything unsaved in it is lost. With this on, RustTM asks first. Ending a whole app group or a process tree always asks.",
                &mut app.settings.confirm_end_task,
            );
            sep(ui);
            changed |= toggle_row_tip(
                ui,
                "Always on top",
                "Keep the RustTM window above other windows.",
                "RustTM stays visible above every other window, even when you click somewhere else.",
                &mut app.settings.always_on_top,
            );
            sep(ui);
            changed |= toggle_row_tip(
                ui,
                "Warn me when CPU or memory stays overloaded",
                "Shows an alert with the apps responsible when usage stays very high.",
                "If the CPU stays at 90 % or more, or memory at 95 % or more, for 10 seconds, RustTM pops up a small alert listing the apps using the most, with buttons to end them or put them in efficiency mode.",
                &mut app.settings.overload_alerts,
            );
            sep(ui);
            let mut reduce = !app.settings.smooth_animations;
            if toggle_row_tip(
                ui,
                "Reduce motion",
                "Turn off smooth chart scrolling and UI animations.",
                "Charts jump to each new value instead of gliding, rainbows stop flowing and menus appear instantly. RustTM then only redraws once per update, which uses the least GPU.",
                &mut reduce,
            ) {
                app.settings.smooth_animations = !reduce;
                theme_changed = true;
            }
            sep(ui);
            let mut auto = autostart_enabled();
            if toggle_row_tip(
                ui,
                "Start with Windows",
                "Open RustTM minimized when you sign in.",
                "Adds RustTM to your startup apps (HKCU\\...\\Run), so it starts every time you sign in — minimized to the taskbar, without taking the focus. You can also turn this off on the Startup apps page.",
                &mut auto,
            ) && let Err(e) = set_autostart(auto)
            {
                app.toast(e, true);
            }
        });

        // ---------- Dynamic Island, mini monitor & background ----------
        card_tip(
            ui,
            ISLAND_CARD,
            "These run in a separate, light RustTM background process (tray icon), so they keep working after you close this window — and closing this window frees its memory and GPU.",
            |ui| {
                row_tip(
                    ui,
                    "Mini monitor",
                    "Small always-on-top CPU / GPU / RAM monitor.",
                    "Shrink RustTM to a small always-on-top CPU/GPU/RAM monitor. This window closes; reopen it from the mini monitor or the tray icon.",
                    |ui| {
                        if ui.button(util::itext(util::ic::MINI, "Open mini monitor")).clicked() {
                            let ctx = ui.ctx().clone();
                            app.open_mini_monitor(&ctx);
                        }
                    },
                );
                sep(ui);
                row_tip(
                    ui,
                    "Dynamic Island",
                    "Pill at the top centre of the screen: music, lyrics, time, weather, CPU / GPU.",
                    "A small transparent pill at the top middle of your screen with the song playing in Spotify (album art and lyrics when available), the time, weather and CPU / GPU usage, plus buttons to open RustTM and Claude.",
                    |ui| {
                        if ui
                            .button(util::itext(util::ic::ISLAND, "Show / hide now"))
                            .on_hover_text("Show the Dynamic Island, or hide it if it's showing.")
                            .clicked()
                        {
                            app.toggle_island();
                        }
                    },
                );
                sep(ui);
                crate::companion::settings_ui(ui);
            },
        );

        // ---------- Performance ----------
        card_tip(ui, "Performance", "How hard RustTM itself works to keep the numbers fresh.", |ui| {
            row_below_tip(
                ui,
                "Update speed",
                "How often data is refreshed. Faster uses more CPU.",
                "How often RustTM reads all processes and sensors. Every reading costs a little CPU, so Slow (2 s) is the lightest and Fast (0.5 s) the most responsive. Normal (1 s) matches Task Manager.",
                |ui| {
                    for (label, ms, tip) in [
                        ("Slow", 2000u64, "Update every 2 seconds: lightest on the CPU."),
                        ("Normal", 1000, "Update every second, like Task Manager."),
                        ("Fast", 500, "Update twice a second: snappier charts, a bit more CPU."),
                    ] {
                        if choice(ui, app.settings.refresh_ms == ms, label, tip) {
                            app.settings.refresh_ms = ms;
                            changed = true;
                        }
                    }
                    ui.add_space(8.0);
                    let mut ms = app.settings.refresh_ms as f64;
                    if widgets::slider(ui, &mut ms, 250.0..=5000.0, 50.0, true, &|v| format!("{v:.0} ms"))
                        .on_hover_text("Exact update interval, from 250 ms to 5 s.")
                        .changed()
                    {
                        app.settings.refresh_ms = ms.round() as u64;
                        changed = true;
                    }
                },
            );
            sep(ui);
            changed |= toggle_row_tip(
                ui,
                "Hide virtual network adapters",
                "Hyper-V, VirtualBox, VPN and similar adapters are hidden on the Performance page.",
                "Virtual adapters belong to VPNs, virtual machines and WSL. They rarely carry your real traffic, so hiding them keeps the Performance page tidy. Nothing is disabled.",
                &mut app.settings.hide_virtual_adapters,
            );
        });

        // ---------- Gaming ----------
        card_tip(ui, "Gaming", "Shortcuts to the most used Gaming Mode options. Everything else is on the Gaming Mode page.", |ui| {
            let g = &mut app.settings.gaming;
            changed |= toggle_row_tip(
                ui,
                "Start Gaming Mode automatically",
                "When a game is in the foreground.",
                "When a game from your list (or a popular game RustTM knows) comes to the front, Gaming Mode switches on by itself and switches off when the game closes.",
                &mut g.auto_detect,
            );
            sep(ui);
            changed |= toggle_row_tip(
                ui,
                "Stats overlay while gaming",
                "Small always-on-top window with CPU / GPU / RAM.",
                "While Gaming Mode runs, a small box in a corner of the screen shows CPU, GPU, temperature and memory, on top of borderless / windowed games.",
                &mut g.show_overlay,
            );
            sep(ui);
            let hk_desc = format!("Press {} in a game to toggle Gaming Mode for it.", g.hotkey);
            changed |= toggle_row_tip(
                ui,
                "Gaming Mode hotkey",
                &hk_desc,
                "A keyboard shortcut that works even while you're in the game: it starts Gaming Mode for the app in front, or stops it.",
                &mut g.hotkey_enabled,
            );
            sep(ui);
            row(ui, "More Gaming Mode options", "", |ui| {
                if ui.button(util::itext(util::ic::GAMING, "Open Gaming Mode")).on_hover_text("Go to the Gaming Mode page.").clicked() {
                    app.page = Page::Gaming;
                }
            });
        });

        // ---------- Tools ----------
        card_tip(ui, "Tools", "Extra utilities: find out which app is locking a file or folder, open or clean temp folders, and Windows integration (taskbar and desktop right-click menus).", |ui| {
            row(ui, "File locks, temp folders and Windows integration", "", |ui| {
                if ui
                    .button(util::itext(util::ic::TOOLS, "Open Tools"))
                    .on_hover_text("Go to the Tools page: find what's locking a file, open %TEMP%, add RustTM to the desktop and taskbar menus.")
                    .clicked()
                {
                    app.page = Page::Tools;
                }
            });
        });

        // ---------- Task Manager replacement ----------
        card_tip(
            ui,
            TASKMGR_CARD,
            "Makes Windows open RustTM wherever it would open Task Manager. Fully reversible.",
            |ui| taskmgr_card(app, ui),
        );

        // ---------- Updates ----------
        card_tip(ui, "Updates", "New versions come from RustTM's own page on GitHub.", |ui| changed |= updates_card(app, ui));

        // ---------- Permissions ----------
        card_tip(ui, "Permissions", "Windows protects system processes and services. Managing them needs administrator rights.", |ui| {
            admin_card(app, ui);
            sep(ui);
            if app.is_admin {
                row(ui, "Running as administrator", "Every process and service can be managed.", |ui| {
                    ui.label(RichText::new(util::itext(util::ic::SHIELD, "Elevated")).color(ui.visuals().hyperlink_color));
                });
            } else {
                row(ui, "Running as a normal user", "Some system processes and services can't be changed.", |ui| {
                    if ui
                        .button(util::itext(util::ic::SHIELD, "Restart as administrator"))
                        .on_hover_text("Restarts RustTM with administrator rights (Windows asks for permission). Needed to end, suspend or change system processes and to start / stop most services.")
                        .clicked()
                    {
                        // Restore anything Gaming Mode changed before handing over.
                        app.gaming.deactivate();
                        app.settings.save();
                        // With the "always as administrator" task this needs no prompt.
                        let via_task = app.settings.always_admin
                            && crate::sys::admin_task::launch(&["--elevated".to_string()]);
                        if via_task || winutil::relaunch_as_admin() {
                            std::process::exit(0);
                        } else {
                            app.toast("Elevation was cancelled.", true);
                        }
                    }
                });
            }
        });

        // ---------- About ----------
        card(ui, "About", |ui| {
            row(
                ui,
                &format!("RustTM {}", env!("CARGO_PKG_VERSION")),
                "Built from source, MIT licensed. No telemetry.",
                |_| {},
            );
            sep(ui);
            row(ui, "Settings folder", "%APPDATA%\\RustTM", |ui| {
                if ui
                    .button(util::itext(util::ic::FOLDER, "Open folder"))
                    .on_hover_text("Opens the folder with settings.toml and the 7-day usage history in Explorer.")
                    .clicked()
                    && let Some(d) = crate::settings::dir()
                {
                    let _ = std::fs::create_dir_all(&d);
                    winutil::open_target(&d.to_string_lossy());
                }
            });
            sep(ui);
            let confirm_id = egui::Id::unique("settings_reset_confirm");
            let confirming = ui.data(|d| d.get_temp::<bool>(confirm_id).unwrap_or(false));
            row(ui, "Reset to defaults", "Appearance and behaviour go back to default. Your game lists are kept.", |ui| {
                if confirming {
                    if ui.button("Cancel").clicked() {
                        ui.data_mut(|d| d.insert_temp(confirm_id, false));
                    }
                    if ui.button(RichText::new("Reset").color(ui.visuals().error_fg_color)).clicked() {
                        let old = app.settings.gaming.clone();
                        app.settings = Settings::default();
                        let g = &mut app.settings.gaming;
                        g.games = old.games;
                        g.throttle = old.throttle;
                        g.suspend = old.suspend;
                        g.never_auto = old.never_auto;
                        ui.data_mut(|d| d.insert_temp(confirm_id, false));
                        theme_changed = true;
                        app.toast("Settings reset to defaults.", false);
                    }
                } else if ui.button("Reset…").on_hover_text("Puts every setting back to its default (asks again first). Your game lists are kept.").clicked() {
                    ui.data_mut(|d| d.insert_temp(confirm_id, true));
                }
            });
            sep(ui);
            row(ui, "Delete RustTM", "Removes the app and everything it set up on this PC. A window asks you to confirm first.", |ui| {
                let red = ui.visuals().error_fg_color;
                if ui
                    .button(RichText::new("Delete everything…").color(red))
                    .on_hover_text("Shows what will be removed and asks again before anything happens.")
                    .clicked()
                {
                    let now = ui.input(|i| i.time);
                    ui.data_mut(|d| d.insert_temp(remove_id(), Remove { asked: now, keep: false }));
                }
            });
        });
        ui.add_space(16.0);

        if changed || theme_changed {
            app.mark_settings_dirty();
        }
        if theme_changed {
            app.force_theme();
        }
    });
    let ctx = ui.ctx().clone();
    remove_dialog(app, &ctx);
}

/// The open "Delete RustTM?" window.
#[derive(Clone, Copy)]
struct Remove {
    asked: f64,
    /// Leave the settings folder for a later reinstall.
    keep: bool,
}

fn remove_id() -> egui::Id {
    egui::Id::unique("settings-remove-app")
}

/// Seconds before the red button works: a double click must not go through both questions.
const REMOVE_WAIT: f64 = 3.0;

fn remove_dialog(app: &mut RustTm, ctx: &egui::Context) {
    let Some(mut st) = ctx.data(|d| d.get_temp::<Remove>(remove_id())) else { return };
    let mut close = false;
    let mut go = false;
    let m = egui::Modal::new(egui::Id::unique("remove-app"))
        .frame(egui::Frame::window(&ctx.global_style()).inner_margin(20.0))
        .show(ctx, |ui| {
        ui.set_width(480.0);
        ui.label(RichText::new("Delete RustTM from this PC?").size(18.0).strong());
        ui.add_space(4.0);
        ui.label("This can't be undone. These go away:");
        ui.add_space(6.0);
        let mut item = |t: &str, on: bool| {
            let c = if on { ui.visuals().text_color() } else { ui.visuals().weak_text_color() };
            let t = RichText::new(format!("•  {t}")).color(c);
            ui.label(if on { t } else { t.strikethrough() });
        };
        item("The app, its shortcuts and its entry in Windows' list of apps", true);
        item("Dynamic Island, mini monitor, dock and RustTM's Start menu", true);
        item("Right-click menu entries and start with Windows", true);
        item("The Task Manager replacement, if it is on (Windows asks for permission)", true);
        item("Your settings, reminders, pinned clips, game lists and usage history", !st.keep);
        ui.add_space(8.0);
        ui.checkbox(&mut st.keep, "Keep my settings and reminders in case I install it again");
        ui.add_space(4.0);
        ui.label(RichText::new("Windows' own taskbar, Start menu and Task Manager come back. Your files and apps are not touched.").weak());
        ui.add_space(14.0);
        let left = REMOVE_WAIT - (ui.input(|i| i.time) - st.asked);
        if left > 0.0 {
            ui.ctx().request_repaint_after(std::time::Duration::from_millis(100));
        }
        ui.horizontal(|ui| {
            // Cancel comes first and has the focus: Enter and Esc both leave everything as it is.
            let cancel = ui.add(egui::Button::new("Cancel").min_size(vec2(96.0, 30.0)));
            if left > REMOVE_WAIT - 0.2 {
                cancel.request_focus();
            }
            close |= cancel.clicked();
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let text = match left {
                    l if l > 0.0 => format!("Delete everything ({})", l.ceil()),
                    _ if st.keep => "Delete RustTM".into(),
                    _ => "Delete everything".into(),
                };
                let red = Color32::from_rgb(196, 43, 28);
                let b = egui::Button::new(RichText::new(text).strong().color(Color32::WHITE)).fill(red).min_size(vec2(170.0, 30.0));
                let b = ui.add_enabled(left <= 0.0, b);
                // Only a click: no key press deletes.
                go = b.clicked_by(egui::PointerButton::Primary) && ui.input(|i| i.pointer.any_released());
            });
        });
    });
    close |= m.should_close();
    if go {
        close = true;
        match crate::setup::remove_app(!st.keep) {
            Ok(()) => ctx.send_viewport_cmd(egui::ViewportCommand::Close),
            Err(e) => app.toast(e, true),
        }
    }
    ctx.data_mut(|d| {
        if close {
            d.remove::<Remove>(remove_id());
        } else {
            d.insert_temp(remove_id(), st);
        }
    });
}

fn theme_tile(ui: &mut Ui, t: ThemeChoice, selected: bool) -> Response {
    let size = vec2(118.0, 88.0);
    let (rect, resp) = ui.allocate_exact_size(size, Sense::click());
    if ui.is_rect_visible(rect) {
        let v = ui.visuals();
        let sw = Rect::from_min_size(rect.min, vec2(size.x, 62.0));
        theme::paint_swatch(ui.painter(), sw.shrink(2.0), t);
        let r = CornerRadius::same(6);
        let stroke = if selected {
            Stroke::new(2.5, v.hyperlink_color)
        } else if resp.hovered() {
            Stroke::new(1.5, v.weak_text_color())
        } else {
            v.widgets.noninteractive.bg_stroke
        };
        ui.painter().rect_stroke(sw, r, stroke, StrokeKind::Inside);
        let text_col = if selected { v.hyperlink_color } else { v.text_color() };
        ui.painter().text(
            pos2(rect.center().x, sw.bottom() + 13.0),
            egui::Align2::CENTER_CENTER,
            t.label(),
            util::caption_font(ui),
            text_col,
        );
    }
    let tip = match t {
        ThemeChoice::System => "Follows Windows' light / dark mode: Light when Windows is light, Graphite when it's dark.",
        ThemeChoice::Mica => {
            "Real Windows 11 Mica: your wallpaper's colours softly show through the window. Takes effect after restarting RustTM (it switches to a different, DirectX-based renderer that uses a bit more memory)."
        }
        ThemeChoice::Black => "Pure black panels: best for OLED screens and the darkest look.",
        ThemeChoice::Light | ThemeChoice::Frost | ThemeChoice::Sand => "A light theme.",
        _ => "A dark theme with soft gradient colours behind the panels (see Transparency).",
    };
    resp.on_hover_text(tip)
}

/// Theme default / Windows / preset dots / custom. Returns true if changed.
fn accent_picker(ui: &mut Ui, s: &mut Settings) -> bool {
    let mut changed = false;
    let preset = theme::preset(s.theme, theme::system_light()).accent;
    let theme_sel = !s.use_accent && s.custom_accent.is_none();
    if dot(ui, Color32::from_rgb(preset[0], preset[1], preset[2]), theme_sel).on_hover_text("The theme's own accent colour.").clicked() {
        s.use_accent = false;
        s.custom_accent = None;
        changed = true;
    }
    let win = winutil::accent_color().map(|(r, g, b)| Color32::from_rgb(r, g, b)).unwrap_or(Color32::from_rgb(0, 120, 212));
    if dot(ui, win, s.use_accent).on_hover_text("Use the accent colour from Windows Settings → Personalization → Colors (follows it when you change it).").clicked() {
        s.use_accent = true;
        changed = true;
    }
    ui.add_space(6.0);
    for (name, c) in ACCENTS {
        let sel = !s.use_accent && s.custom_accent == Some(*c);
        if dot(ui, Color32::from_rgb(c[0], c[1], c[2]), sel).on_hover_text(*name).clicked() {
            s.custom_accent = Some(*c);
            s.use_accent = false;
            changed = true;
        }
    }
    ui.add_space(6.0);
    let mut custom = s.custom_accent.unwrap_or([0, 120, 212]);
    if egui::color_picker::color_edit_button_srgb(ui, &mut custom).on_hover_text("Pick any colour.").changed() {
        s.custom_accent = Some(custom);
        s.use_accent = false;
        changed = true;
    }
    ui.label(RichText::new("Theme · Windows · presets · custom").small().weak());
    changed
}

fn dot(ui: &mut Ui, c: Color32, selected: bool) -> Response {
    let (rect, resp) = ui.allocate_exact_size(vec2(22.0, 22.0), Sense::click());
    let p = ui.painter();
    p.circle_filled(rect.center(), if resp.hovered() { 9.5 } else { 8.5 }, c);
    if selected {
        p.circle_stroke(rect.center(), 10.5, Stroke::new(2.0, ui.visuals().strong_text_color()));
    }
    resp
}

fn taskmgr_card(app: &mut RustTm, ui: &mut Ui) {
    let st = tm_status();
    let busy = TM_BUSY.load(Ordering::Acquire);
    let (status_text, color) = match (&st.hook, st.outdated) {
        (Hook::Ours(_), true) => ("Active — installed copy is older than this build", ui.visuals().warn_fg_color),
        (Hook::Ours(_), false) => ("Active", Color32::from_rgb(90, 200, 120)),
        (Hook::Other(_), _) => ("Another program replaces Task Manager", ui.visuals().warn_fg_color),
        (Hook::NotSet, _) => ("Not active", ui.visuals().weak_text_color()),
    };
    ui.label(
        RichText::new(
            "Opens RustTM instead of Windows Task Manager from Ctrl+Shift+Esc, the taskbar right-click menu and Ctrl+Alt+Del. \
             It's a machine-wide setting, needs administrator permission (a UAC prompt), and is fully reversible. \
             RustTM is copied to Program Files first, so only administrators can change what opens.",
        )
        .small()
        .weak(),
    );
    ui.add_space(6.0);
    row(ui, "Status", &format!("Installed copy: {}", taskmgr_hook::installed_exe().display()), |ui| {
        ui.label(RichText::new(status_text).color(color).strong());
    });
    sep(ui);

    let confirm_id = egui::Id::unique("tm_overwrite_confirm");
    let mut on = matches!(st.hook, Hook::Ours(_));
    let r = row_tip(
        ui,
        "Open RustTM instead of Task Manager",
        "Ctrl+Shift+Esc, taskbar menu, Ctrl+Alt+Del",
        "When on, everything that would open Windows Task Manager opens RustTM instead. Turn it off to get the normal Task Manager back. Windows asks for administrator permission each time.",
        |ui| ui.add_enabled_ui(!busy, |ui| toggle(ui, &mut on)).inner,
    );
    if r.changed() {
        if on {
            if matches!(st.hook, Hook::Other(_)) {
                ui.data_mut(|d| d.insert_temp(confirm_id, true));
            } else {
                tm_run(app, Action::Install);
            }
        } else {
            tm_run(app, Action::Uninstall);
        }
    }
    if let Hook::Other(v) = &st.hook
        && ui.data(|d| d.get_temp::<bool>(confirm_id).unwrap_or(false))
    {
        Frame::new().fill(ui.visuals().warn_fg_color.gamma_multiply(0.15)).corner_radius(6).inner_margin(10).show(ui, |ui| {
            ui.label(format!("Task Manager is currently replaced by:\n{v}"));
            ui.label(RichText::new("Replacing it means that program won't open from Ctrl+Shift+Esc any more.").small().weak());
            ui.horizontal(|ui| {
                if ui.button("Replace with RustTM").clicked() {
                    ui.data_mut(|d| d.insert_temp(confirm_id, false));
                    tm_run(app, Action::InstallForce);
                }
                if ui.button("Cancel").clicked() {
                    ui.data_mut(|d| d.insert_temp(confirm_id, false));
                }
            });
        });
    }
    sep(ui);
    ui.horizontal(|ui| {
        let can_update = st.installed && !st.running_installed;
        if ui
            .add_enabled(can_update && !busy, egui::Button::new("Update installed copy"))
            .on_hover_text("Copy this build to Program Files (do this after rebuilding RustTM).")
            .clicked()
        {
            tm_run(app, Action::Update);
        }
        if ui
            .add_enabled(matches!(st.hook, Hook::Ours(_)) && !busy, egui::Button::new("Restore Windows Task Manager"))
            .on_hover_text("Undo the replacement: Ctrl+Shift+Esc opens Windows Task Manager again.")
            .clicked()
        {
            tm_run(app, Action::Uninstall);
        }
        if busy {
            ui.spinner();
            ui.label(RichText::new("Waiting for administrator permission…").weak());
        }
    });
}

impl RustTm {
    pub fn force_theme(&mut self) {
        self.applied_theme = None;
    }

    fn ctx_clone(&self) -> egui::Context {
        self.ctx.clone()
    }
}
