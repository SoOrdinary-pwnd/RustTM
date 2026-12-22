//! Tools page: file & folder unlocker ("What's locking this?"), temporary files, and the
//! Windows integration switches (desktop menu, Explorer menu, Start menu, jump list,
//! Task Manager replacement status).
//!
//! `tick()` runs every frame (also from other pages if the window calls it) so drag-and-drop,
//! jump list `--page` requests and Explorer's "What's locking this?" work from anywhere.

use super::util::ic;
use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::time::{Duration, Instant};

use egui::{Align, Align2, Color32, FontId, Frame, Id, LayerId, Layout, Margin, Order, RichText, Ui, vec2};

use super::settings_page::{card, sep, toggle};
use super::{Page, RustTm, util};
use crate::sys::launch_args::{self, Request};
use crate::sys::locks::{self, AppKind, Locker, ScanResult};
use crate::sys::shell_integration::{self as shell, EntryState};
use crate::sys::taskmgr_hook::{self, Hook};
use crate::sys::tempclean::{self, Usage, Which};
use crate::sys::{exeinfo, instance, proc_ops, winutil};

const GREEN: Color32 = Color32::from_rgb(90, 200, 120);
const RED: Color32 = Color32::from_rgb(196, 43, 28);

enum Work {
    Scan { id: u64, result: Result<ScanResult, String>, note: Option<(String, bool)>, done_pid: Option<u32> },
    Picked(Option<PathBuf>),
    Temp(Which, Usage),
    TempCleaned(Which, Result<String, String>),
    Integration(Result<String, String>),
    Deleted(PathBuf, Result<(), String>),
}

#[derive(Clone)]
enum Confirm {
    EndProcess { pid: u32, name: String, service: String },
    RestartExplorer,
    CleanTemp(Which),
    Delete(PathBuf),
}

struct Integration {
    desktop: EntryState,
    /// Windows 11 first-level menu (sparse package).
    modern: shell::ModernStatus,
    locks: EntryState,
    classic: bool,
    shortcut: bool,
    desktop_shortcut: bool,
    tm: taskmgr_hook::Status,
    at: Instant,
}

impl Integration {
    fn read() -> Self {
        Self {
            desktop: shell::desktop_menu(),
            modern: shell::modern_status(),
            locks: shell::locks_menu(),
            classic: shell::classic_menu(),
            shortcut: shell::shortcut_exists(),
            desktop_shortcut: shell::desktop_shortcut_exists(),
            tm: taskmgr_hook::status(),
            at: Instant::now(),
        }
    }
}

struct State {
    tx: Sender<Work>,
    rx: Receiver<Work>,
    last_pass: Option<u64>,
    started: bool,
    // unlocker
    path: String,
    scanning: Option<PathBuf>,
    scan_id: u64,
    result: Option<ScanResult>,
    /// The previous result had lockers (so an empty one means "unlocked").
    was_locked: bool,
    error: Option<String>,
    note: Option<(String, bool)>,
    busy: HashSet<u32>,
    denied: bool,
    picking: bool,
    deleting: bool,
    // temp
    temp: HashMap<Which, Option<Usage>>,
    cleaning: HashSet<Which>,
    // integration
    integ: Option<Integration>,
    integ_busy: bool,
    explorer_restart_hint: bool,
    restarting_explorer: bool,
    confirm: Option<Confirm>,
}

impl State {
    fn new() -> Self {
        let (tx, rx) = channel();
        Self {
            tx,
            rx,
            last_pass: None,
            started: false,
            path: String::new(),
            scanning: None,
            scan_id: 0,
            result: None,
            was_locked: false,
            error: None,
            note: None,
            busy: HashSet::new(),
            denied: false,
            picking: false,
            deleting: false,
            temp: HashMap::new(),
            cleaning: HashSet::new(),
            integ: None,
            integ_busy: false,
            explorer_restart_hint: false,
            restarting_explorer: false,
            confirm: None,
        }
    }
}

thread_local! {
    static STATE: RefCell<Option<State>> = const { RefCell::new(None) };
}

fn with_state<R>(f: impl FnOnce(&mut State) -> R) -> R {
    STATE.with_borrow_mut(|s| f(s.get_or_insert_with(State::new)))
}

/// Run `job` on a worker thread and post its result back.
fn work(st: &State, ctx: &egui::Context, job: impl FnOnce() -> Work + Send + 'static) {
    let tx = st.tx.clone();
    let ctx = ctx.clone();
    std::thread::spawn(move || {
        let _ = tx.send(job());
        ctx.request_repaint();
    });
}

// ---------------- every frame ----------------

/// Call once per frame from the window (before the pages are drawn). Handles requests from
/// the command line / a second launch, files dropped on the window and finished background work.
/// (Until the window calls it, `show()` runs it, so these only work while Tools is open.)
pub fn tick(app: &mut RustTm, ctx: &egui::Context) {
    with_state(|st| tick_inner(app, st, ctx));
}

fn tick_inner(app: &mut RustTm, st: &mut State, ctx: &egui::Context) {
    let pass = ctx.cumulative_pass_nr();
    if st.last_pass == Some(pass) {
        return;
    }
    st.last_pass = Some(pass);

    let mut reqs = Vec::new();
    if !st.started {
        st.started = true;
        launch_args::set_waker(ctx);
        reqs.extend(launch_args::take_startup());
    }
    reqs.extend(launch_args::take());
    for r in reqs {
        match r {
            Request::Page(name) => {
                if let Some(p) = launch_args::page_from_name(&name) {
                    app.page = p;
                    if name == "island" {
                        super::settings_page::jump_to(ctx, super::settings_page::ISLAND_CARD);
                    } else if name == "dock" {
                        super::settings_page::jump_to(ctx, "Use the dock instead of the taskbar");
                    }
                }
            }
            Request::Locks(path) => {
                app.page = Page::Tools;
                start_scan(st, ctx, path);
            }
        }
    }

    // Drag-and-drop onto the window → scan it.
    let dropped: Option<PathBuf> = ctx.input(|i| i.raw.dropped_files.first().map(|f| f.path().to_path_buf()));
    if let Some(p) = dropped
        && !p.as_os_str().is_empty()
    {
        app.page = Page::Tools;
        start_scan(st, ctx, p);
    }
    if ctx.input(|i| !i.raw.hovered_files.is_empty()) {
        drop_overlay(ctx);
    }

    while let Ok(w) = st.rx.try_recv() {
        receive(app, st, ctx, w);
    }
}

fn receive(app: &mut RustTm, st: &mut State, ctx: &egui::Context, w: Work) {
    match w {
        Work::Scan { id, result, note, done_pid } => {
            match done_pid {
                Some(pid) => {
                    st.busy.remove(&pid);
                }
                // An action without a process: Restart Explorer.
                None if note.is_some() => st.restarting_explorer = false,
                None => {}
            }
            if note.as_ref().is_some_and(|(t, err)| *err && t.to_lowercase().contains("access denied")) {
                st.denied = true;
            }
            if id != st.scan_id {
                return;
            }
            st.scanning = None;
            match result {
                Ok(r) => {
                    let unlocked = r.lockers.is_empty() && (st.was_locked || done_pid.is_some());
                    st.was_locked = !r.lockers.is_empty();
                    st.error = None;
                    const UNLOCKED: &str = "Unlocked — you can delete, move or rename it now.";
                    st.note = match note {
                        Some((t, false)) if unlocked => Some((format!("{t} {UNLOCKED}"), false)),
                        Some(n) => Some(n),
                        None if unlocked => Some((UNLOCKED.into(), false)),
                        None => None,
                    };
                    st.result = Some(r);
                }
                Err(e) => {
                    st.error = Some(e);
                    st.result = None;
                    st.note = note;
                }
            }
        }
        Work::Picked(p) => {
            st.picking = false;
            if let Some(p) = p {
                start_scan(st, ctx, p);
            }
        }
        Work::Temp(which, u) => {
            st.temp.insert(which, Some(u));
        }
        Work::TempCleaned(which, r) => {
            st.cleaning.remove(&which);
            match r {
                Ok(s) => app.toast(s, false),
                Err(e) => app.toast(e, true),
            }
            measure_temp(st, ctx, which);
        }
        Work::Integration(r) => {
            st.integ_busy = false;
            st.restarting_explorer = false;
            st.integ = None;
            match r {
                Ok(s) => {
                    if !s.is_empty() {
                        app.toast(s, false)
                    }
                }
                Err(e) => app.toast(e, true),
            }
        }
        Work::Deleted(path, r) => {
            st.deleting = false;
            match r {
                Ok(()) => {
                    app.toast(format!("Moved {} to the Recycle Bin.", file_label(&path)), false);
                    st.result = None;
                    st.note = None;
                    st.was_locked = false;
                }
                Err(e) => app.toast(e, true),
            }
        }
    }
}

fn start_scan(st: &mut State, ctx: &egui::Context, path: PathBuf) {
    st.path = path.display().to_string();
    st.scan_id += 1;
    st.scanning = Some(path.clone());
    st.error = None;
    st.note = None;
    st.denied = false;
    st.was_locked = false;
    let id = st.scan_id;
    work(st, ctx, move || Work::Scan { id, result: locks::scan(&path), note: None, done_pid: None });
}

/// Do `action` on a worker, then re-scan the same target and show `action`'s message.
fn act_then_rescan(
    st: &mut State,
    ctx: &egui::Context,
    pid: Option<u32>,
    action: impl FnOnce() -> (String, bool) + Send + 'static,
) {
    let Some(target) = st.result.as_ref().map(|r| r.target.clone()) else { return };
    if let Some(p) = pid {
        st.busy.insert(p);
    }
    let id = st.scan_id;
    work(st, ctx, move || {
        let note = action();
        Work::Scan { id, result: locks::scan(&target), note: Some(note), done_pid: pid }
    });
}

fn drop_overlay(ctx: &egui::Context) {
    let rect = ctx.content_rect();
    let painter = ctx.layer_painter(LayerId::new(Order::Foreground, Id::unique("rusttm_drop_overlay")));
    let accent = ctx.global_style().visuals.hyperlink_color;
    painter.rect_filled(rect, 0.0, Color32::from_black_alpha(150));
    let inner = rect.shrink(24.0);
    painter.rect_stroke(inner, 12.0, egui::Stroke::new(2.0, accent), egui::StrokeKind::Inside);
    painter.text(rect.center() - vec2(0.0, 14.0), Align2::CENTER_CENTER, "Drop to see what's using it", FontId::proportional(24.0), Color32::WHITE);
    painter.text(
        rect.center() + vec2(0.0, 18.0),
        Align2::CENTER_CENTER,
        "RustTM lists the apps that keep this file or folder open",
        FontId::proportional(14.0),
        Color32::from_white_alpha(200),
    );
}

// ---------------- small widgets ----------------

/// Setting row with a hover explanation on both the text and the control.
fn row<R>(ui: &mut Ui, title: &str, desc: &str, tip: &str, add: impl FnOnce(&mut Ui) -> R) -> R {
    let mut out = None;
    ui.horizontal(|ui| {
        let w = ui.available_width();
        ui.vertical(|ui| {
            ui.set_width((w * 0.6).max(220.0).min(w - 160.0).max(120.0));
            ui.label(title);
            if !desc.is_empty() {
                ui.label(RichText::new(desc).small().weak());
            }
        })
        .response
        .on_hover_text(tip);
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| out = Some(add(ui)));
    });
    out.expect("row content")
}

fn note_box(ui: &mut Ui, text: &str, color: Color32) {
    Frame::new().fill(color.gamma_multiply(0.14)).corner_radius(6).inner_margin(Margin::symmetric(10, 8)).show(ui, |ui| {
        ui.set_width(ui.available_width());
        ui.label(RichText::new(text).color(color));
    });
}

fn file_label(p: &Path) -> String {
    p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| p.display().to_string())
}

fn status_chip(ui: &mut Ui, text: &str, color: Color32) {
    ui.label(RichText::new(text).color(color).strong());
}

// ---------------- page ----------------

pub fn show(app: &mut RustTm, ui: &mut Ui) {
    let ctx = ui.ctx().clone();
    with_state(|st| {
        tick_inner(app, st, &ctx);
        ui.heading("Tools");
        ui.label(RichText::new("Unlock files and folders, clean temp files, and make RustTM part of Windows.").weak());
        ui.add_space(4.0);
        egui::ScrollArea::vertical().id_salt("tools").auto_shrink([false, false]).show(ui, |ui| {
            ui.set_max_width((ui.available_width() - 18.0).min(1000.0));
            card(ui, "File & folder unlocker", |ui| unlocker(app, st, ui));
            card(ui, "Temporary files", |ui| temp_card(app, st, ui));
            card(ui, "Windows integration", |ui| integration_card(app, st, ui));
            ui.add_space(12.0);
        });
        confirm_dialog(app, st, &ctx);
    });
}

// ---------------- unlocker ----------------

fn unlocker(app: &mut RustTm, st: &mut State, ui: &mut Ui) {
    let ctx = ui.ctx().clone();
    ui.label(
        RichText::new(
            "“The action can't be completed because the file is open in another program”? Pick the file or folder \
             (or drop it on this window, or right-click it in Explorer → What's locking this?) to see which apps use it, \
             then close them so you can delete, move or rename it.",
        )
        .small()
        .weak(),
    );
    ui.add_space(6.0);
    let busy_scan = st.scanning.is_some();
    ui.horizontal(|ui| {
        let w = (ui.available_width() - 330.0).max(160.0);
        let edit = ui.add(
            egui::TextEdit::singleline(&mut st.path)
                .hint_text(r"C:\path\to\file-or-folder")
                .desired_width(w),
        );
        let enter = edit.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
        let scan = ui
            .add_enabled(!busy_scan && !st.path.trim().is_empty(), egui::Button::new(util::itext(ic::SEARCH, "Check")))
            .on_hover_text("List every app that has this file or folder (or anything inside it) open.");
        if (enter || scan.clicked())
            && let Some(p) = launch_args::clean_path(&st.path)
        {
            start_scan(st, &ctx, p);
        }
        let can_pick = !st.picking;
        if ui
            .add_enabled(can_pick, egui::Button::new("Browse file…"))
            .on_hover_text("Choose a file with the standard Windows dialog.")
            .clicked()
        {
            pick(st, &ctx, false);
        }
        if ui
            .add_enabled(can_pick, egui::Button::new("Browse folder…"))
            .on_hover_text("Choose a folder. Everything inside it is checked too (up to 4,000 files).")
            .clicked()
        {
            pick(st, &ctx, true);
        }
    });
    ui.add_space(6.0);

    if let Some(p) = &st.scanning {
        ui.horizontal(|ui| {
            ui.spinner();
            ui.label(RichText::new(format!("Checking {}…", p.display())).weak());
        });
        return;
    }
    if let Some((text, err)) = st.note.clone() {
        note_box(ui, &text, if err { ui.visuals().warn_fg_color } else { GREEN });
        ui.add_space(4.0);
    }
    if let Some(e) = st.error.clone() {
        note_box(ui, &e, ui.visuals().error_fg_color);
        return;
    }
    let Some(result) = st.result.clone() else {
        return;
    };

    let what = if result.is_dir { "folder" } else { "file" };
    if result.lockers.is_empty() {
        note_box(ui, &format!("Nothing is using this {what} — you can delete, move or rename it."), GREEN);
        ui.add_space(4.0);
        ui.horizontal(|ui| {
            if ui
                .add_enabled(!st.deleting, egui::Button::new("🗑 Delete it now…"))
                .on_hover_text("Move it to the Recycle Bin (you'll be asked first).")
                .clicked()
            {
                st.confirm = Some(Confirm::Delete(result.target.clone()));
            }
            if ui.button("Open location").on_hover_text("Show it in File Explorer.").clicked() {
                winutil::open_file_location(&result.target);
            }
            if st.deleting {
                ui.spinner();
            }
        });
    } else {
        let n = result.lockers.len();
        ui.label(
            RichText::new(format!("{n} {} using this {what}", if n == 1 { "app is" } else { "apps are" }))
                .strong(),
        );
        ui.label(RichText::new(result.target.display().to_string()).small().weak());
        ui.add_space(4.0);
        for l in &result.lockers {
            locker_row(app, st, ui, l);
            ui.add_space(4.0);
        }
    }
    if result.truncated {
        ui.label(
            RichText::new(format!(
                "Big folder: the first {} files and folders were checked. Check a subfolder for a complete answer.",
                result.checked
            ))
            .small()
            .weak(),
        );
    }
    if !app.is_admin && (st.denied || result.partial || !result.lockers.is_empty()) {
        ui.add_space(4.0);
        ui.horizontal(|ui| {
            let text = if st.denied || result.partial {
                "Some apps belong to Windows or another user and need administrator rights."
            } else {
                "Can't close something? Administrator rights let RustTM end any app."
            };
            ui.label(RichText::new(text).small().weak());
            if ui
                .button(util::itext(ic::SHIELD, "Retry as administrator"))
                .on_hover_text(
                    "Closes this window and reopens RustTM as administrator (Windows asks first), \
                     on this page with the same file or folder checked.",
                )
                .clicked()
            {
                retry_as_admin(app, &result.target);
            }
        });
    }
}

fn pick(st: &mut State, ctx: &egui::Context, folder: bool) {
    st.picking = true;
    let owner = instance::main_window(crate::TITLE);
    work(st, ctx, move || Work::Picked(shell::pick_path(folder, owner)));
}

fn retry_as_admin(app: &mut RustTm, target: &Path) {
    // Restore anything Gaming Mode changed before handing over (same as "Restart as administrator").
    app.gaming.deactivate();
    app.settings.save();
    let args = format!("--elevated {} {}", launch_args::LOCKS_FLAG, shell::quote_arg(target));
    let via_task = app.settings.always_admin
        && crate::sys::admin_task::launch(&[
            "--elevated".to_string(),
            launch_args::LOCKS_FLAG.to_string(),
            target.display().to_string(),
        ]);
    if via_task || shell::relaunch_elevated(&args) {
        std::process::exit(0);
    } else {
        app.toast("Elevation was cancelled.", true);
    }
}

fn locker_title(app: &RustTm, l: &Locker) -> String {
    if let Some(p) = app.snap.as_ref().and_then(|s| s.procs.iter().find(|p| p.pid == l.pid)) {
        return p.display.clone();
    }
    if let Some(Some(d)) = l.exe.as_deref().map(exeinfo::description)
        && let Some(d) = d
    {
        return d.to_string();
    }
    if !l.app_name.is_empty() {
        return l.app_name.clone();
    }
    l.name.clone()
}

fn locker_row(app: &mut RustTm, st: &mut State, ui: &mut Ui, l: &Locker) {
    let ctx = ui.ctx().clone();
    let title = locker_title(app, l);
    let v = ui.visuals().clone();
    let me = l.pid == std::process::id();
    Frame::new()
        .fill(v.extreme_bg_color.gamma_multiply(0.6))
        .stroke(v.widgets.noninteractive.bg_stroke)
        .corner_radius(8)
        .inner_margin(Margin::symmetric(12, 8))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal(|ui| {
                app.icons.show(ui, l.exe.as_deref(), 24.0);
                ui.add_space(4.0);
                ui.vertical(|ui| {
                    ui.label(RichText::new(&title).strong());
                    let mut meta = format!("{} · PID {} · {}", l.name, l.pid, l.kind.label());
                    if !l.service.is_empty() {
                        meta.push_str(&format!(" ({})", l.service));
                    }
                    ui.label(RichText::new(meta).small().weak());
                });
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if st.busy.contains(&l.pid) {
                        ui.spinner();
                        ui.label(RichText::new("Working…").weak());
                        return;
                    }
                    if me {
                        ui.label(RichText::new("This is RustTM itself — close RustTM to free it").small().weak());
                        return;
                    }
                    match l.kind {
                        AppKind::Critical => {
                            ui.label(RichText::new("Windows needs this — it can't be closed").small().weak())
                                .on_hover_text("Ending it would crash or restart Windows. Restarting the PC frees the file.");
                        }
                        AppKind::Explorer => {
                            if ui
                                .add_enabled(!st.restarting_explorer, egui::Button::new("Restart Explorer"))
                                .on_hover_text(
                                    "Explorer (taskbar, desktop, folder windows) has it open — often just a folder window \
                                     or a thumbnail. Restarting Explorer closes folder windows and frees it; the taskbar \
                                     comes back in a few seconds.",
                                )
                                .clicked()
                            {
                                st.confirm = Some(Confirm::RestartExplorer);
                            }
                        }
                        kind => {
                            let end = egui::Button::new(RichText::new("End process").color(Color32::WHITE)).fill(RED);
                            if ui
                                .add(end)
                                .on_hover_text("Force it to close right away. Unsaved work in it is lost.")
                                .clicked()
                            {
                                st.confirm = Some(Confirm::EndProcess {
                                    pid: l.pid,
                                    name: title.clone(),
                                    service: l.service.clone(),
                                });
                            }
                            if matches!(kind, AppKind::Window | AppKind::OtherWindow)
                                && ui
                                    .button("Close app")
                                    .on_hover_text(
                                        "Ask it to close normally, like clicking its X. It may ask you to save first. \
                                         RustTM waits 3 seconds, then checks again.",
                                    )
                                    .clicked()
                            {
                                let (pid, name) = (l.pid, title.clone());
                                act_then_rescan(st, &ctx, Some(pid), move || {
                                    match locks::close_gracefully(pid, Duration::from_secs(3)) {
                                        Ok(true) => (format!("Closed {name}."), false),
                                        Ok(false) => (
                                            format!(
                                                "{name} is still open — it may be asking you to save. Switch to it, or use End process."
                                            ),
                                            true,
                                        ),
                                        Err(e) => (format!("{name}: {e}"), true),
                                    }
                                });
                            }
                        }
                    }
                });
            });
            if let Some(exe) = &l.exe
                && ui
                    .link(RichText::new(exe.display().to_string()).small())
                    .on_hover_text("Show this program in File Explorer")
                    .clicked()
            {
                winutil::open_file_location(exe);
            }
            let using = if l.runs_from_inside && l.files.iter().all(|f| Some(f) == l.exe.as_ref()) {
                "The program itself is stored in this folder".to_string()
            } else if l.files.is_empty() {
                "Uses a file in it (Windows didn't say which)".to_string()
            } else {
                let mut names: Vec<String> = l.files.iter().take(3).map(|f| file_label(f)).collect();
                if l.files.len() > 3 {
                    names.push(format!("+{} more", l.files.len() - 3));
                }
                format!("Using: {}", names.join(", "))
            };
            let r = ui.label(RichText::new(using).small().weak());
            if l.files.len() > 1 {
                let all: Vec<String> = l.files.iter().take(30).map(|f| f.display().to_string()).collect();
                r.on_hover_text(all.join("\n"));
            }
        });
}

// ---------------- temp ----------------

fn measure_temp(st: &mut State, ctx: &egui::Context, which: Which) {
    st.temp.insert(which, None);
    work(st, ctx, move || Work::Temp(which, tempclean::measure(&which.dir())));
}

fn temp_card(app: &mut RustTm, st: &mut State, ui: &mut Ui) {
    let ctx = ui.ctx().clone();
    for w in [Which::User, Which::Windows] {
        if !st.temp.contains_key(&w) {
            measure_temp(st, &ctx, w);
        }
    }
    ui.label(
        RichText::new(
            "Apps and installers leave files here and often never remove them. “Clean up” deletes only files older than \
             24 hours; anything in use is skipped, so it's safe to run any time.",
        )
        .small()
        .weak(),
    );
    ui.add_space(6.0);
    temp_row(app, st, ui, Which::User);
    sep(ui);
    temp_row(app, st, ui, Which::Windows);
    ui.add_space(2.0);
    if ui.button(util::itext(ic::REFRESH, "Refresh sizes")).on_hover_text("Measure both folders again.").clicked() {
        measure_temp(st, &ctx, Which::User);
        measure_temp(st, &ctx, Which::Windows);
    }
}

fn temp_row(app: &mut RustTm, st: &mut State, ui: &mut Ui, which: Which) {
    let dir = which.dir();
    let (title, tip) = match which {
        Which::User => (
            "%TEMP% — your temp folder",
            "Your own temporary files (AppData\\Local\\Temp). Browsers, installers and most apps put scratch files here.",
        ),
        Which::Windows => (
            "Windows temp",
            "Temporary files of Windows itself, services and installers running as SYSTEM. \
             Looking inside and cleaning it needs administrator rights (Windows asks).",
        ),
    };
    let size = match st.temp.get(&which).copied().flatten() {
        None => "Measuring…".to_string(),
        Some(u) if u.root_denied => "Needs administrator to look inside".to_string(),
        Some(u) => format!("{} in {} files", util::bytes(u.bytes), u.files),
    };
    let desc = format!("{}  ·  {size}", dir.display());
    let cleaning = st.cleaning.contains(&which);
    let mut open = false;
    let mut clean = false;
    row(ui, title, &desc, tip, |ui| {
        if cleaning {
            ui.spinner();
            ui.label(RichText::new("Cleaning…").weak());
            return;
        }
        let label = if which == Which::Windows && !app.is_admin { util::itext(ic::SHIELD, "Clean up…") } else { "Clean up…".to_string() };
        clean = ui
            .button(label)
            .on_hover_text(if which == Which::Windows && !app.is_admin {
                "Delete files older than 24 hours. Needs administrator rights — Windows will ask."
            } else {
                "Delete files older than 24 hours that no app is using. You'll see the size first."
            })
            .clicked();
        open = ui.button("Open folder").on_hover_text("Open it in File Explorer.").clicked();
    });
    if open {
        winutil::open_target(&dir.display().to_string());
    }
    if clean {
        st.confirm = Some(Confirm::CleanTemp(which));
    }
}

// ---------------- integration ----------------

fn run_integration(st: &mut State, ctx: &egui::Context, job: impl FnOnce() -> Result<String, String> + Send + 'static) {
    st.integ_busy = true;
    work(st, ctx, move || Work::Integration(job()));
}

fn entry_desc(base: &str, e: &EntryState) -> String {
    match e {
        EntryState::Off => base.to_string(),
        EntryState::On { exe, stale: false } => format!("{base}\nOpens {}", exe.display()),
        EntryState::On { exe, stale: true } => {
            format!("{base}\n⚠ Points at {} — RustTM is now at {}", exe.display(), shell::target_exe().display())
        }
    }
}

fn integration_card(app: &mut RustTm, st: &mut State, ui: &mut Ui) {
    let ctx = ui.ctx().clone();
    if st.integ.as_ref().is_none_or(|i| i.at.elapsed() > Duration::from_secs(3)) {
        st.integ = Some(Integration::read());
    }
    let Some(ig) = st.integ.take() else { return };
    let busy = st.integ_busy;

    // --- Task Manager replacement / taskbar ---
    let (tm_text, tm_color) = match &ig.tm.hook {
        Hook::Ours(_) => ("Active", GREEN),
        Hook::Other(_) => ("Another program replaces Task Manager", ui.visuals().warn_fg_color),
        Hook::NotSet => ("Off", ui.visuals().weak_text_color()),
    };
    row(
        ui,
        "Taskbar menu → “Task Manager” opens RustTM",
        "Right-click the taskbar → Task Manager, Ctrl+Shift+Esc and Ctrl+Alt+Del open RustTM instead of Windows Task Manager.",
        "This is the Task Manager replacement (Settings → System → Task Manager replacement). It's the only built-in item in \
         Windows 11's taskbar menu that can open another app, and it's fully reversible.",
        |ui| {
            if ui.button("Set up in Settings").on_hover_text("Turn it on or off in Settings.").clicked() {
                app.page = Page::Settings;
                super::settings_page::jump_to(ui.ctx(), super::settings_page::TASKMGR_CARD);
            }
            status_chip(ui, tm_text, tm_color);
        },
    );
    ui.add_space(2.0);
    Frame::new()
        .fill(ui.visuals().hyperlink_color.gamma_multiply(0.10))
        .corner_radius(6)
        .inner_margin(Margin::symmetric(10, 8))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.label(RichText::new("Why isn't RustTM its own item in the taskbar menu?").strong().small());
            ui.label(
                RichText::new(
                    "Windows 11 doesn't let apps add items to the taskbar's right-click menu — only code injected into \
                     Explorer can, which is unsafe and breaks with Windows updates, so RustTM doesn't do it. It uses the \
                     official routes instead: the “Task Manager” item above, RustTM's own jump list (right-click RustTM's \
                     taskbar icon: Processes, Performance, Mini monitor, Dynamic Island, Find what's locking a file…) \
                     and the Start menu.",
                )
                .small()
                .weak(),
            );
        });
    sep(ui);

    // --- Desktop menu ---
    let mut on = ig.desktop.is_on();
    let r = row(
        ui,
        "Desktop right-click menu",
        &entry_desc("Adds “RustTM” with its logo when you right-click the desktop (classic menu).", &ig.desktop),
        "On Windows 11 this classic entry appears under “Show more options” (or directly if the classic menu \
         below is on). To show RustTM in the Windows 11 menu itself, use “Windows 11 right-click menu” below. \
         Only changes your own account; no administrator rights needed.",
        |ui| {
            let t = ui.add_enabled_ui(!busy, |ui| toggle(ui, &mut on)).inner;
            if matches!(ig.desktop, EntryState::On { stale: true, .. })
                && ui
                    .add_enabled(!busy, egui::Button::new("Update"))
                    .on_hover_text("Point the menu item at where RustTM is now.")
                    .clicked()
            {
                run_integration(st, &ctx, || shell::set_desktop_menu(true).map(|_| "Desktop menu updated.".into()));
            }
            t
        },
    );
    if r.changed() {
        run_integration(st, &ctx, move || {
            shell::set_desktop_menu(on).map(|_| {
                if on { "Added RustTM to the desktop menu.".into() } else { "Removed RustTM from the desktop menu.".into() }
            })
        });
    }
    sep(ui);

    // --- Windows 11 menu (sparse package) ---
    modern_menu_row(st, &ctx, ui, &ig.modern, busy);
    sep(ui);

    // --- Classic menu ---
    let mut classic = ig.classic;
    let r = row(
        ui,
        "Use the classic right-click menu",
        "Shows the full Windows 10-style menu right away, so RustTM's items appear without “Show more options”. \
         Takes effect after Explorer restarts.",
        "Windows 11 hides older menu items behind “Show more options”. This is a well-known, per-user switch \
         (one registry key) — turn it off to get the Windows 11 menu back.",
        |ui| ui.add_enabled_ui(!busy, |ui| toggle(ui, &mut classic)).inner,
    );
    if r.changed() {
        st.explorer_restart_hint = true;
        run_integration(st, &ctx, move || {
            shell::set_classic_menu(classic).map(|_| {
                if classic {
                    "Classic menu on — restart Explorer to see it.".into()
                } else {
                    "Windows 11 menu back — restart Explorer to see it.".into()
                }
            })
        });
    }
    ui.horizontal(|ui| {
        let hint = st.explorer_restart_hint;
        let label = if hint { RichText::new(util::itext(ic::REFRESH, "Restart Explorer now")).strong() } else { RichText::new(util::itext(ic::REFRESH, "Restart Explorer")) };
        if ui
            .add_enabled(!st.restarting_explorer, egui::Button::new(label))
            .on_hover_text(
                "Restarts the Windows shell (taskbar, desktop, File Explorer windows) to apply menu changes. \
                 Open folder windows close; your apps keep running.",
            )
            .clicked()
        {
            st.confirm = Some(Confirm::RestartExplorer);
        }
        if st.restarting_explorer {
            ui.spinner();
        }
    });
    sep(ui);

    // --- Explorer "What's locking this?" ---
    let mut locks_on = ig.locks.is_on();
    let r = row(
        ui,
        "“What's locking this?” in Explorer",
        &entry_desc(
            "Right-click any file or folder → What's locking this? (RustTM) opens this page and shows which apps use it.",
            &ig.locks,
        ),
        "Adds one item with RustTM's logo to the right-click menu of files and folders (your account only). \
         Shown when a single item is selected.",
        |ui| {
            let t = ui.add_enabled_ui(!busy, |ui| toggle(ui, &mut locks_on)).inner;
            if matches!(ig.locks, EntryState::On { stale: true, .. })
                && ui
                    .add_enabled(!busy, egui::Button::new("Update"))
                    .on_hover_text("Point the menu item at where RustTM is now.")
                    .clicked()
            {
                run_integration(st, &ctx, || shell::set_locks_menu(true).map(|_| "Explorer menu updated.".into()));
            }
            t
        },
    );
    if r.changed() {
        run_integration(st, &ctx, move || {
            shell::set_locks_menu(locks_on).map(|_| {
                if locks_on {
                    "Added “What's locking this?” to Explorer.".into()
                } else {
                    "Removed “What's locking this?” from Explorer.".into()
                }
            })
        });
    }
    sep(ui);

    // --- Start menu + jump list ---
    let mut shortcut = ig.shortcut;
    let r = row(
        ui,
        "Start menu shortcut",
        "Find RustTM by searching in Start, and pin it: right-click it in Start → Pin to taskbar / Pin to Start.",
        "Creates RustTM.lnk in your Start menu (with RustTM's app ID), so the pinned taskbar icon shows RustTM's \
         jump list. If you pinned RustTM before, unpin it and pin it again from Start.",
        |ui| ui.add_enabled_ui(!busy, |ui| toggle(ui, &mut shortcut)).inner,
    );
    if r.changed() {
        run_integration(st, &ctx, move || {
            if shortcut {
                shell::create_shortcut().map(|_| "Added RustTM to the Start menu — search “RustTM” to pin it.".into())
            } else {
                shell::remove_shortcut().map(|_| "Removed the Start menu shortcut.".into())
            }
        });
    }
    let mut desk_link = ig.desktop_shortcut;
    let r = row(
        ui,
        "Desktop shortcut",
        "A RustTM icon on your desktop.",
        "Creates RustTM.lnk on your desktop (also when the desktop is in OneDrive).",
        |ui| ui.add_enabled_ui(!busy, |ui| toggle(ui, &mut desk_link)).inner,
    );
    if r.changed() {
        run_integration(st, &ctx, move || {
            if desk_link {
                shell::create_desktop_shortcut().map(|_| "Added a RustTM shortcut to the desktop.".into())
            } else {
                shell::remove_desktop_shortcut().map(|_| "Removed the desktop shortcut.".into())
            }
        });
    }
    ui.horizontal(|ui| {
        if ui
            .add_enabled(!busy, egui::Button::new("Rebuild jump list"))
            .on_hover_text(
                "Right-clicking RustTM's taskbar icon shows: Processes, Performance, Mini monitor, Dynamic Island \
                 and Find what's locking a file…  It's set up automatically; use this if the items are missing.",
            )
            .clicked()
        {
            run_integration(st, &ctx, || shell::refresh_jump_list().map(|_| "Jump list rebuilt.".into()));
        }
        if ig.shortcut
            && ui
                .add_enabled(!busy, egui::Button::new("Refresh shortcut"))
                .on_hover_text("Re-create the Start menu shortcut so it points at where RustTM is now.")
                .clicked()
        {
            run_integration(st, &ctx, || shell::create_shortcut().map(|_| "Start menu shortcut refreshed.".into()));
        }
        if busy {
            ui.spinner();
        }
    });
    st.integ = Some(ig);
}

/// "Windows 11 right-click menu": status + Register / Unregister for the sparse package.
fn modern_menu_row(st: &mut State, ctx: &egui::Context, ui: &mut Ui, m: &shell::ModernStatus, busy: bool) {
    let (text, color) = if m.registered {
        ("Registered", GREEN)
    } else if m.files.is_some() {
        ("Not registered", ui.visuals().weak_text_color())
    } else {
        ("Not installed", ui.visuals().weak_text_color())
    };
    let desc = if m.registered {
        "RustTM is in the Windows 11 menu: desktop / folder background → RustTM (Open, Performance, Mini monitor, \
         Dynamic Island); files and folders → What's locking this?"
            .to_string()
    } else if m.files.is_some() {
        let admin = if m.trusted { "" } else { " Windows asks for administrator permission once." };
        format!("Show RustTM at the top of the Windows 11 menu, like the other apps there (not only under “Show more options”).{admin}")
    } else {
        "Needs the files RustTM-Setup.exe installs (build.bat puts the installer in the dist folder). Until then, \
         use the classic entry above or the classic menu switch below."
            .to_string()
    };
    let mut register = false;
    let mut unregister = false;
    row(
        ui,
        "Windows 11 right-click menu",
        &desc,
        "Windows 11 only shows extensions from packaged apps in its first-level menu. RustTM installs a tiny signed \
         package (RustTM.ContextMenu) whose files stay in RustTM's folder. Windows only loads it when it trusts the \
         package's signer, so RustTM's own certificate (CN=RustTM) is added to this PC's “Trusted People” — that \
         part needs administrator permission once. Unregister removes the menu entry; uninstalling RustTM also \
         removes the certificate. If the entry doesn't appear right away, restart Explorer.",
        |ui| {
            if m.registered {
                unregister = ui
                    .add_enabled(!busy, egui::Button::new("Unregister"))
                    .on_hover_text("Remove RustTM from the Windows 11 menu (the classic entries stay).")
                    .clicked();
                // Re-register after an update or if the entry is missing.
                register = m.files.is_some()
                    && ui
                        .add_enabled(!busy, egui::Button::new("Repair"))
                        .on_hover_text("Register the package again (after moving RustTM or if the entry is missing).")
                        .clicked();
            } else {
                register = ui
                    .add_enabled(!busy && m.files.is_some(), egui::Button::new("Register"))
                    .on_hover_text("Add RustTM to the Windows 11 menu.")
                    .on_disabled_hover_text("Install RustTM with RustTM-Setup.exe first.")
                    .clicked();
            }
            status_chip(ui, text, color);
        },
    );
    if register {
        run_integration(st, ctx, || shell::register_modern_menu(true));
    }
    if unregister {
        run_integration(st, ctx, shell::unregister_modern_menu);
    }
}

// ---------------- confirmations ----------------

fn confirm_dialog(app: &mut RustTm, st: &mut State, ctx: &egui::Context) {
    let Some(c) = st.confirm.clone() else { return };
    let (title, body, ok, danger) = match &c {
        Confirm::EndProcess { pid, name, service } => (
            "End process?".to_string(),
            if service.is_empty() {
                format!("End {name} (PID {pid}) right away? Unsaved work in it will be lost.")
            } else {
                format!(
                    "End {name} (PID {pid})? It runs the Windows service “{service}”, so that feature stops until \
                     the service restarts (or you restart the PC)."
                )
            },
            "End process",
            true,
        ),
        Confirm::RestartExplorer => (
            "Restart Explorer?".to_string(),
            "The taskbar and desktop disappear for a few seconds and open File Explorer windows close. \
             Your apps keep running."
                .to_string(),
            "Restart Explorer",
            false,
        ),
        Confirm::CleanTemp(w) => {
            let size = match st.temp.get(w).copied().flatten() {
                Some(u) if !u.root_denied => format!("It holds {} in {} files. ", util::bytes(u.bytes), u.files),
                _ => String::new(),
            };
            let admin = if *w == Which::Windows && !app.is_admin { "\n\nWindows will ask for administrator permission." } else { "" };
            (
                format!("Clean up {}?", w.dir().display()),
                format!("{size}Files older than 24 hours are deleted; newer files and files in use are kept.{admin}"),
                "Clean up",
                false,
            )
        }
        Confirm::Delete(p) => (
            "Delete it?".to_string(),
            format!("Move {} to the Recycle Bin?", p.display()),
            "Delete",
            true,
        ),
    };
    let mut go = false;
    let mut close = false;
    egui::Modal::new(Id::unique("tools_confirm")).show(ctx, |ui| {
        ui.set_max_width(440.0);
        ui.label(RichText::new(title).size(17.0).strong());
        ui.add_space(6.0);
        ui.label(body);
        ui.add_space(12.0);
        ui.horizontal(|ui| {
            let mut b = egui::Button::new(RichText::new(ok).strong().color(if danger { Color32::WHITE } else { ui.visuals().text_color() }))
                .min_size(vec2(96.0, 28.0));
            if danger {
                b = b.fill(RED);
            }
            if ui.add(b).clicked() || ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                go = true;
            }
            if ui.add(egui::Button::new("Cancel").min_size(vec2(80.0, 28.0))).clicked()
                || ui.input(|i| i.key_pressed(egui::Key::Escape))
            {
                close = true;
            }
        });
    });
    if go {
        close = true;
        match c {
            Confirm::EndProcess { pid, name, .. } => {
                if proc_ops::is_protected(pid, &name) {
                    app.toast("Windows needs this process; it can't be ended.", true);
                } else {
                    act_then_rescan(st, ctx, Some(pid), move || match proc_ops::kill(pid) {
                        Ok(()) => {
                            // Its files are released once it has fully exited.
                            locks::wait_exit(pid, Duration::from_secs(3));
                            (format!("Ended {name}."), false)
                        }
                        Err(e) => (e, true),
                    });
                }
            }
            Confirm::RestartExplorer => {
                st.restarting_explorer = true;
                st.explorer_restart_hint = false;
                if st.result.as_ref().is_some_and(|r| r.lockers.iter().any(|l| l.kind == AppKind::Explorer)) {
                    act_then_rescan(st, ctx, None, || match shell::restart_explorer() {
                        Ok(s) => (s, false),
                        Err(e) => (e, true),
                    });
                } else {
                    run_integration(st, ctx, shell::restart_explorer);
                }
            }
            Confirm::CleanTemp(w) => {
                st.cleaning.insert(w);
                work(st, ctx, move || Work::TempCleaned(w, tempclean::request_clean(w)));
            }
            Confirm::Delete(p) => {
                st.deleting = true;
                work(st, ctx, move || {
                    let r = shell::recycle(&p);
                    Work::Deleted(p, r)
                });
            }
        }
    }
    if close {
        st.confirm = None;
    }
}
