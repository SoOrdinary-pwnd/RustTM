//! Services page.
//!
//! Full details (config, description, dependencies…) are loaded once on a
//! worker thread (and again on manual Refresh). While the page is visible only
//! the cheap status/PID enumeration runs on a timer — every 3 s normally,
//! every 0.5 s while something is starting/stopping after an action.

use std::collections::HashMap;
use std::sync::mpsc::{Receiver, Sender, channel};
use std::time::{Duration, Instant};

use egui::{Align, Color32, Id, Layout, RichText, Sense, Ui, vec2};
use egui_extras::{Column, TableBuilder};

use super::util::{self, ic};
use super::{Msg, RustTm};
use crate::sys::services::{self, ServiceInfo, StartType, SvcState};
use crate::sys::winutil;

const ROW_H: f32 = 26.0;
const SLOW_POLL: Duration = Duration::from_secs(3);
const FAST_POLL: Duration = Duration::from_millis(500);

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum SortCol {
    Name,
    Pid,
    Display,
    Status,
    Startup,
    Group,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Filter {
    All,
    Running,
    Stopped,
}

enum Internal {
    Status { seq: u64, result: Result<Vec<services::Status>, String> },
    Detail(Box<ServiceInfo>),
}

/// Optimistic state shown right after an action, until the real status moves.
struct Override {
    shown: SvcState,
    pre: SvcState,
    clear_after: Option<u64>,
}

#[derive(Clone, PartialEq)]
struct ViewKey {
    generation: u64,
    search: String,
    filter: Filter,
    sort: SortCol,
    asc: bool,
}

pub struct State {
    list: Vec<ServiceInfo>,
    index: HashMap<String, usize>,
    error: Option<String>,
    loading: bool,
    loaded_once: bool,
    want_full: bool,
    want_status: bool,
    status_busy: bool,
    status_seq: u64,
    last_status: Option<Instant>,
    fast_until: Option<Instant>,
    overrides: HashMap<String, Override>,
    in_tx: Sender<Internal>,
    in_rx: Receiver<Internal>,
    search: String,
    filter: Filter,
    sort: SortCol,
    asc: bool,
    sel: Option<String>,
    details: Option<String>,
    generation: u64,
    view: Vec<usize>,
    view_key: Option<ViewKey>,
    counts: (usize, usize, usize),
}

impl Default for State {
    fn default() -> Self {
        let (in_tx, in_rx) = channel();
        Self {
            list: Vec::new(),
            index: HashMap::new(),
            error: None,
            loading: false,
            loaded_once: false,
            want_full: false,
            want_status: false,
            status_busy: false,
            status_seq: 0,
            last_status: None,
            fast_until: None,
            overrides: HashMap::new(),
            in_tx,
            in_rx,
            search: String::new(),
            filter: Filter::All,
            sort: SortCol::Name,
            asc: true,
            sel: None,
            details: None,
            generation: 0,
            view: Vec::new(),
            view_key: None,
            counts: (0, 0, 0),
        }
    }
}

impl State {
    pub fn loaded(&self) -> bool {
        self.loaded_once
    }

    /// (display name, service name) of every service read so far.
    pub fn names(&self) -> impl Iterator<Item = (&str, &str)> {
        self.list.iter().map(|s| (s.display.as_str(), s.name.as_str()))
    }

    /// Show just this service and select it.
    pub fn find(&mut self, name: String) {
        self.filter = Filter::All;
        self.search = name.clone();
        self.sel = Some(name);
    }

    /// Full list arrived (Msg::Services).
    pub fn receive(&mut self, r: Result<Vec<ServiceInfo>, String>) {
        self.loading = false;
        match r {
            Ok(l) => {
                self.list = l;
                self.rebuild_index();
                self.error = None;
                self.loaded_once = true;
                self.last_status = Some(Instant::now());
                self.generation += 1;
            }
            Err(e) => {
                self.error = Some(e);
                self.loaded_once = true;
            }
        }
    }

    /// An action finished (Msg::RefreshServices): refresh statuses soon and
    /// let optimistic states expire once a fresh status arrives.
    pub fn request_reload(&mut self) {
        self.want_status = true;
        self.fast_until = Some(Instant::now() + Duration::from_secs(20));
        let next = self.status_seq;
        for o in self.overrides.values_mut() {
            o.clear_after.get_or_insert(next);
        }
    }

    fn rebuild_index(&mut self) {
        self.index = self.list.iter().enumerate().map(|(i, s)| (s.name.clone(), i)).collect();
    }

    fn effective(&self, s: &ServiceInfo) -> SvcState {
        self.overrides.get(&s.name).map(|o| o.shown).unwrap_or(s.state)
    }

    fn get(&self, name: &str) -> Option<&ServiceInfo> {
        self.index.get(name).and_then(|&i| self.list.get(i))
    }

    fn drain(&mut self) {
        while let Ok(m) = self.in_rx.try_recv() {
            match m {
                Internal::Status { seq, result } => {
                    self.status_busy = false;
                    self.last_status = Some(Instant::now());
                    let Ok(v) = result else { continue };
                    let mut changed = false;
                    let mut unknown = 0usize;
                    for st in &v {
                        match self.index.get(&st.name) {
                            Some(&i) => {
                                let s = &mut self.list[i];
                                if s.state != st.state || s.pid != st.pid {
                                    s.state = st.state;
                                    s.pid = st.pid;
                                    changed = true;
                                }
                            }
                            None => unknown += 1,
                        }
                    }
                    // Services were installed / removed: reload details quietly.
                    if unknown > 0 || v.len() != self.list.len() {
                        self.want_full = true;
                    }
                    let list = &self.list;
                    let index = &self.index;
                    let before = self.overrides.len();
                    self.overrides.retain(|name, o| {
                        let real = index.get(name).map(|&i| list[i].state).unwrap_or(SvcState::Unknown);
                        real == o.pre && o.clear_after.is_none_or(|c| seq < c)
                    });
                    if changed || before != self.overrides.len() {
                        self.generation += 1;
                    }
                }
                Internal::Detail(info) => {
                    match self.index.get(&info.name) {
                        Some(&i) => self.list[i] = *info,
                        None => {
                            self.list.push(*info);
                            self.rebuild_index();
                        }
                    }
                    self.generation += 1;
                }
            }
        }
    }

    fn rebuild_view(&mut self) {
        let key = ViewKey {
            generation: self.generation,
            search: self.search.clone(),
            filter: self.filter,
            sort: self.sort,
            asc: self.asc,
        };
        if self.view_key.as_ref() == Some(&key) {
            return;
        }
        let q = self.search.trim().to_lowercase();
        let eff: Vec<SvcState> = self.list.iter().map(|s| self.effective(s)).collect();
        let mut running = 0;
        let mut stopped = 0;
        let mut view = Vec::with_capacity(self.list.len());
        for (i, s) in self.list.iter().enumerate() {
            let st = eff[i];
            if st.is_active() {
                running += 1;
            } else {
                stopped += 1;
            }
            let pass_filter = match self.filter {
                Filter::All => true,
                Filter::Running => st.is_active(),
                Filter::Stopped => !st.is_active(),
            };
            if !pass_filter {
                continue;
            }
            if !q.is_empty() {
                let hit = s.name.to_lowercase().contains(&q)
                    || s.display.to_lowercase().contains(&q)
                    || s.description.to_lowercase().contains(&q)
                    || s.group.to_lowercase().contains(&q)
                    || (s.pid != 0 && s.pid.to_string() == q);
                if !hit {
                    continue;
                }
            }
            view.push(i);
        }
        let list = &self.list;
        let lname = |i: usize| list[i].name.to_lowercase();
        match self.sort {
            SortCol::Name => view.sort_by_cached_key(|&i| lname(i)),
            SortCol::Pid => view.sort_by_cached_key(|&i| (list[i].pid == 0, list[i].pid, lname(i))),
            SortCol::Display => view.sort_by_cached_key(|&i| (list[i].display.to_lowercase(), lname(i))),
            SortCol::Status => view.sort_by_cached_key(|&i| (eff[i], lname(i))),
            SortCol::Startup => view.sort_by_cached_key(|&i| (list[i].start_type, lname(i))),
            SortCol::Group => {
                view.sort_by_cached_key(|&i| (list[i].group.is_empty(), list[i].group.to_lowercase(), lname(i)))
            }
        }
        if !self.asc {
            view.reverse();
        }
        self.view = view;
        self.counts = (self.list.len(), running, stopped);
        self.view_key = Some(key);
    }
}

// ---------- background work ----------

fn start_full_load(app: &mut RustTm) {
    if app.services.loading {
        return;
    }
    app.services.loading = true;
    app.services.want_full = false;
    let tx = app.tx.clone();
    let ctx = app.ctx.clone();
    std::thread::spawn(move || {
        let _ = tx.send(Msg::Services(services::list()));
        ctx.request_repaint();
    });
}

fn start_status_poll(app: &mut RustTm) {
    let st = &mut app.services;
    st.status_busy = true;
    st.want_status = false;
    let seq = st.status_seq;
    st.status_seq += 1;
    let tx = st.in_tx.clone();
    let ctx = app.ctx.clone();
    std::thread::spawn(move || {
        let _ = tx.send(Internal::Status { seq, result: services::statuses() });
        ctx.request_repaint();
    });
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Ctl {
    Start,
    Stop,
    Restart,
}

fn display_name(s: &ServiceInfo) -> String {
    if s.display.is_empty() { s.name.clone() } else { s.display.clone() }
}

fn control(app: &mut RustTm, name: &str, what: Ctl) {
    let Some(s) = app.services.get(name) else { return };
    let display = display_name(s);
    let pre = s.state;
    let shown = match what {
        Ctl::Start => SvcState::Starting,
        Ctl::Stop | Ctl::Restart => SvcState::Stopping,
    };
    app.services.overrides.insert(name.to_string(), Override { shown, pre, clear_after: None });
    app.services.fast_until = Some(Instant::now() + Duration::from_secs(30));
    app.services.generation += 1;

    let name = name.to_string();
    let tx = app.tx.clone();
    let ctx = app.ctx.clone();
    std::thread::spawn(move || {
        let (r, verb) = match what {
            Ctl::Start => (services::start(&name), "started"),
            Ctl::Stop => (services::stop(&name), "stop requested"),
            Ctl::Restart => (services::restart(&name), "restarted"),
        };
        let _ = tx.send(match r {
            Ok(()) => Msg::Done(format!("{display}: {verb}")),
            Err(e) => Msg::Failed(format!("{display}: {e}")),
        });
        let _ = tx.send(Msg::RefreshServices);
        ctx.request_repaint();
    });
}

fn set_start_type(app: &mut RustTm, name: &str, t: StartType) {
    let Some(s) = app.services.get(name) else { return };
    if s.start_type == t {
        return;
    }
    let display = display_name(s);
    if !app.is_admin {
        app.toast(
            format!(
                "Changing the startup type of {display} needs administrator rights. Use Settings → System → Restart as administrator."
            ),
            true,
        );
        return;
    }
    let name = name.to_string();
    let tx = app.tx.clone();
    let itx = app.services.in_tx.clone();
    let ctx = app.ctx.clone();
    std::thread::spawn(move || {
        let _ = tx.send(match services::set_start_type(&name, t) {
            Ok(()) => Msg::Done(format!("{display}: startup type set to {}", t.label())),
            Err(e) => Msg::Failed(format!("{display}: {e}")),
        });
        if let Ok(info) = services::details(&name) {
            let _ = itx.send(Internal::Detail(Box::new(info)));
        }
        ctx.request_repaint();
    });
}

// ---------- UI ----------

enum Act {
    Ctl(String, Ctl),
    SetStart(String, StartType),
    OpenServices,
    Search(String),
    Copy(String),
    Details(String),
    Refresh,
}

fn state_color(ui: &Ui, s: SvcState) -> Color32 {
    match s {
        SvcState::Running => Color32::from_rgb(70, 185, 105),
        SvcState::Paused => Color32::from_rgb(90, 150, 230),
        s if s.is_pending() => Color32::from_rgb(230, 165, 40),
        _ => ui.visuals().weak_text_color(),
    }
}

/// What a startup type means (hover text).
fn start_tip(t: StartType) -> &'static str {
    match t {
        StartType::Auto => "Starts by itself while Windows boots.",
        StartType::AutoDelayed => "Starts by itself shortly (about 2 minutes) after Windows has booted, so sign-in is faster.",
        StartType::Manual => "Starts only when a program or Windows needs it (or you start it).",
        StartType::Disabled => "Can't start at all, not even when something needs it. Disabling the wrong service can break Windows features.",
        StartType::Boot | StartType::System => "A driver loaded by Windows itself during boot. Can't be changed here.",
        StartType::Unknown => "",
    }
}

const TRIGGER_TIP: &str = "Trigger start: Windows also starts this service when a specific event happens (a device is plugged in, the network changes, …).";
const START_TIP: &str = "Start the selected service now.";
const STOP_TIP: &str = "Stop the selected service. Programs or Windows features that need it may stop working until it runs again.";
const RESTART_TIP: &str = "Stop the service and start it again. Fixes many stuck services (e.g. Print Spooler, Windows Audio).";

fn status_cell(ui: &mut Ui, s: SvcState) {
    let c = state_color(ui, s);
    let (r, _) = ui.allocate_exact_size(vec2(10.0, 10.0), Sense::hover());
    ui.painter().circle_filled(r.center(), 3.5, c);
    let text = if s.is_pending() { format!("{}…", s.label()) } else { s.label().to_string() };
    let tip = match s {
        SvcState::Running => "Running right now.",
        SvcState::Stopped => "Not running.",
        SvcState::Paused => "Paused: loaded but not doing its work.",
        _ => "Changing state (starting / stopping)…",
    };
    ui.add(egui::Label::new(RichText::new(text).color(c)).selectable(false).truncate().sense(Sense::hover())).on_hover_text(tip);
}

fn text_cell(ui: &mut Ui, t: impl Into<egui::WidgetText>) {
    ui.add(egui::Label::new(t).selectable(false).truncate());
}

fn context_menu(ui: &mut Ui, s: &ServiceInfo, st: SvcState, act: &mut Option<Act>) {
    util::menu_style(ui);
    let glyph = |ui: &mut Ui| {
        ui.label(RichText::new(ic::SERVICES).family(util::icons()).size(20.0).color(ui.visuals().hyperlink_color));
    };
    util::menu_head(ui, &display_name(s), &s.name, glyph);
    let busy = st.is_pending();
    if util::menu_item(ui, !st.is_active() && !busy, ic::PLAY, "Start", false, START_TIP) {
        *act = Some(Act::Ctl(s.name.clone(), Ctl::Start));
        ui.close();
    }
    if util::menu_item(ui, st.is_active() && !busy, ic::STOP, "Stop", true, STOP_TIP) {
        *act = Some(Act::Ctl(s.name.clone(), Ctl::Stop));
        ui.close();
    }
    if util::menu_item(ui, st == SvcState::Running, ic::REFRESH, "Restart", false, RESTART_TIP) {
        *act = Some(Act::Ctl(s.name.clone(), Ctl::Restart));
        ui.close();
    }
    ui.separator();
    ui.menu_button(util::menu_text(ui, ic::STARTUP, "Startup type", false), |ui| {
        for t in StartType::CHOICES {
            if ui.radio(s.start_type == t, t.label()).on_hover_text(start_tip(t)).clicked() {
                *act = Some(Act::SetStart(s.name.clone(), t));
                ui.close();
            }
        }
    });
    ui.separator();
    if util::menu_item(ui, true, ic::LIST, "Properties", false, "Everything about this service: path, account, dependencies, startup type.") {
        *act = Some(Act::Details(s.name.clone()));
        ui.close();
    }
    if util::menu_item(ui, true, ic::OPEN, "Open Services", false, "Open Windows' own Services console (services.msc).") {
        *act = Some(Act::OpenServices);
        ui.close();
    }
    if util::menu_item(ui, true, ic::WORLD, "Search online", false, "Search the web for what this service does.") {
        *act = Some(Act::Search(format!("{} {} service", s.name, s.display)));
        ui.close();
    }
    if util::menu_item(ui, true, ic::COPY, "Copy name", false, "Copy the service's short name (used by sc.exe and PowerShell).") {
        *act = Some(Act::Copy(s.name.clone()));
        ui.close();
    }
}

pub fn show(app: &mut RustTm, ui: &mut Ui) {
    app.services.drain();

    // Loading / polling (only while this page is visible).
    if (!app.services.loaded_once || app.services.want_full) && !app.services.loading {
        start_full_load(app);
    }
    let now = Instant::now();
    let pending = !app.services.overrides.is_empty()
        || app.services.fast_until.is_some_and(|t| t > now)
        || app.services.list.iter().any(|s| s.state.is_pending());
    let interval = if pending { FAST_POLL } else { SLOW_POLL };
    if app.services.loaded_once
        && !app.services.loading
        && !app.services.status_busy
        && (app.services.want_status || app.services.last_status.is_none_or(|t| t.elapsed() >= interval))
    {
        start_status_poll(app);
    }
    ui.ctx().request_repaint_after(interval);

    app.services.rebuild_view();
    let mut act: Option<Act> = None;

    toolbar(app, ui, &mut act);
    ui.add_space(6.0);

    if !app.services.loaded_once {
        ui.add_space(60.0);
        ui.vertical_centered(|ui| {
            ui.spinner();
            ui.add_space(6.0);
            ui.label(RichText::new("Loading services…").weak());
        });
    } else if app.services.list.is_empty() {
        ui.add_space(40.0);
        ui.vertical_centered(|ui| {
            let msg = app.services.error.clone().unwrap_or_else(|| "No services found.".into());
            ui.label(RichText::new(msg).color(Color32::from_rgb(230, 80, 60)));
        });
    } else {
        table(app, ui, &mut act);
    }

    let ctx = ui.ctx().clone();
    details_window(app, &ctx, &mut act);

    if let Some(a) = act {
        match a {
            Act::Ctl(name, c) => control(app, &name, c),
            Act::SetStart(name, t) => set_start_type(app, &name, t),
            Act::OpenServices => winutil::open_target("services.msc"),
            Act::Search(q) => winutil::search_online(&q),
            Act::Copy(t) => {
                ctx.copy_text(t.clone());
                app.toast(format!("Copied \"{t}\""), false);
            }
            Act::Details(name) => {
                app.services.sel = Some(name.clone());
                app.services.details = Some(name);
            }
            Act::Refresh => {
                app.services.want_full = true;
                app.services.want_status = true;
            }
        }
    }
}

fn toolbar(app: &mut RustTm, ui: &mut Ui, act: &mut Option<Act>) {
    let sel = app.services.sel.as_deref().and_then(|n| app.services.get(n)).cloned();
    let sel_state = sel.as_ref().map(|s| app.services.effective(s));
    ui.horizontal(|ui| {
        ui.set_min_height(30.0);
        util::page_title(
            ui,
            "Services",
            "Services are programs Windows runs in the background without a window (updates, audio, printing, networking…). Most should be left alone.",
        );
        ui.add_space(10.0);
        let w = (ui.available_width() - 330.0).clamp(150.0, 250.0);
        let r = ui
            .add(
                egui::TextEdit::singleline(&mut app.services.search)
                    .hint_text(util::itext(ic::SEARCH, "Search name, description or PID"))
                    .desired_width(w),
            )
            .on_hover_text("Filter services by name, description or PID. Esc clears it.");
        if r.has_focus() && ui.input(|i| i.key_pressed(egui::Key::Escape)) {
            app.services.search.clear();
        }
        ui.add_space(6.0);
        let (all, running, stopped) = app.services.counts;
        for (f, label, tip) in [
            (Filter::All, format!("All {all}"), "Show every service."),
            (Filter::Running, format!("Running {running}"), "Only services that are running."),
            (Filter::Stopped, format!("Stopped {stopped}"), "Only services that are stopped."),
        ] {
            if ui.selectable_label(app.services.filter == f, label).on_hover_text(tip).clicked() {
                app.services.filter = f;
            }
        }

    });
    // Second row: actions, left-aligned so nothing overlaps at narrow widths.
    ui.horizontal_wrapped(|ui| {
        let busy = sel_state.is_some_and(|s| s.is_pending());
        let can_restart = sel_state == Some(SvcState::Running);
        let can_stop = sel_state.is_some_and(|s| s.is_active()) && !busy;
        let can_start = sel_state.is_some_and(|s| !s.is_active()) && !busy;
        if ui
            .add_enabled(can_start, egui::Button::new(util::itext(ic::PLAY, "Start")))
            .on_hover_text(START_TIP)
            .on_disabled_hover_text("Select a stopped service first.")
            .clicked()
            && let Some(s) = &sel
        {
            *act = Some(Act::Ctl(s.name.clone(), Ctl::Start));
        }
        if ui
            .add_enabled(can_stop, egui::Button::new(util::itext(ic::STOP, "Stop")))
            .on_hover_text(STOP_TIP)
            .on_disabled_hover_text("Select a running service first.")
            .clicked()
            && let Some(s) = &sel
        {
            *act = Some(Act::Ctl(s.name.clone(), Ctl::Stop));
        }
        if ui
            .add_enabled(can_restart, egui::Button::new(util::itext(ic::REFRESH, "Restart")))
            .on_hover_text(RESTART_TIP)
            .on_disabled_hover_text("Select a running service first.")
            .clicked()
            && let Some(s) = &sel
        {
            *act = Some(Act::Ctl(s.name.clone(), Ctl::Restart));
        }
        ui.separator();
        let refresh = ui.add_enabled(!app.services.loading, egui::Button::new(util::itext(ic::REFRESH, "Refresh")));
        if refresh.on_hover_text("Reload the full list with descriptions and startup types (status updates by itself).").clicked() {
            *act = Some(Act::Refresh);
        }
        if ui.button(util::itext(ic::OPEN, "Open Services")).on_hover_text("Open Windows' own Services console (services.msc).").clicked() {
            *act = Some(Act::OpenServices);
        }
        // Fixed-size slot so the toolbar never shifts when the spinner appears.
        let (r, _) = ui.allocate_exact_size(vec2(18.0, 18.0), Sense::hover());
        if app.services.loading && app.services.loaded_once {
            egui::Spinner::new().size(14.0).paint_at(ui, r);
        }
    });
    let hint = if app.is_admin {
        "Right-click a service for more options. Double-click for details."
    } else {
        "Right-click a service for more options. Double-click for details. Starting, stopping or changing most services needs administrator rights (Settings → System → Restart as administrator)."
    };
    ui.label(RichText::new(hint).small().weak());
    if let Some(e) = &app.services.error
        && !app.services.list.is_empty()
    {
        ui.colored_label(Color32::from_rgb(230, 80, 60), format!("Last refresh failed: {e}"));
    }
}

fn table(app: &mut RustTm, ui: &mut Ui, act: &mut Option<Act>) {
    let st = &app.services;
    if st.view.is_empty() {
        ui.add_space(40.0);
        ui.vertical_centered(|ui| {
            ui.label(RichText::new("No services match the current filter.").weak());
        });
        return;
    }
    let mut new_sort: Option<SortCol> = None;
    let mut clicked: Option<String> = None;
    let (sort, asc) = (st.sort, st.asc);

    TableBuilder::new(ui)
        .id_salt("services_table")
        .striped(false)
        .resizable(true)
        .sense(Sense::click())
        .cell_layout(Layout::left_to_right(Align::Center))
        .column(Column::initial(190.0).at_least(110.0).clip(true))
        .column(Column::initial(64.0).at_least(48.0))
        .column(Column::remainder().at_least(180.0).clip(true))
        .column(Column::initial(105.0).at_least(80.0).clip(true))
        .column(Column::initial(175.0).at_least(90.0).clip(true))
        .column(Column::initial(170.0).at_least(80.0).clip(true))
        .header(28.0, |mut h| {
            for (col, title, right, tip) in [
                (SortCol::Name, "Name", false, "The service's short name (what sc.exe and PowerShell use)."),
                (SortCol::Pid, "PID", true, "Process ID of the process hosting the service (often a shared svchost.exe). Empty when stopped."),
                (SortCol::Display, "Description", false, "The friendly name. Hover a row for the full description."),
                (SortCol::Status, "Status", false, "Running, Stopped or Paused."),
                (SortCol::Startup, "Startup type", false, "When Windows starts the service: Automatic (at boot), Automatic (Delayed) (shortly after boot), Manual (when needed), Disabled (never). \"Trigger Start\" = also started by an event."),
                (SortCol::Group, "Group", false, "The svchost group the service shares a process with (like Task Manager shows)."),
            ] {
                let (_, resp) = h.col(|ui| {
                    let arrow = if sort == col { if asc { format!("  {}", ic::CHEVRON_UP) } else { format!("  {}", ic::CHEVRON_DOWN) } } else { String::new() };
                    let text = util::strong(format!("{title}{arrow}"));
                    if right {
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            ui.add(egui::Label::new(text).selectable(false));
                        });
                    } else {
                        ui.add(egui::Label::new(text).selectable(false).truncate());
                    }
                });
                if resp.on_hover_text(format!("{tip} Click to sort.")).clicked() {
                    new_sort = Some(col);
                }
            }
        })
        .body(|body| {
            body.rows(ROW_H, st.view.len(), |mut row| {
                let s = &st.list[st.view[row.index()]];
                let state = st.effective(s);
                row.set_selected(st.sel.as_deref() == Some(s.name.as_str()));
                row.col(|ui| text_cell(ui, &s.name));
                row.col(|ui| {
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if s.pid != 0 {
                            ui.add(egui::Label::new(s.pid.to_string()).selectable(false));
                        }
                    });
                });
                row.col(|ui| {
                    let r = ui
                        .add(egui::Label::new(&s.display).selectable(false).truncate().show_tooltip_when_elided(false));
                    if !s.description.is_empty() {
                        r.on_hover_ui(|ui| {
                            ui.set_max_width(420.0);
                            ui.strong(&s.display);
                            ui.label(&s.description);
                        });
                    }
                });
                row.col(|ui| status_cell(ui, state));
                row.col(|ui| {
                    let t = s.start_label();
                    let rt = if s.start_type == StartType::Disabled { RichText::new(t).color(ui.visuals().weak_text_color()) } else { RichText::new(t) };
                    let tip = if s.trigger { format!("{}\n{TRIGGER_TIP}", start_tip(s.start_type)) } else { start_tip(s.start_type).to_string() };
                    let r = ui.add(egui::Label::new(rt).selectable(false).truncate().show_tooltip_when_elided(false).sense(Sense::hover()));
                    if !tip.is_empty() {
                        r.on_hover_text(tip);
                    }
                });
                row.col(|ui| text_cell(ui, &s.group));

                let resp = row.response();
                if resp.clicked() || resp.secondary_clicked() {
                    clicked = Some(s.name.clone());
                }
                if resp.double_clicked() {
                    *act = Some(Act::Details(s.name.clone()));
                }
                resp.context_menu(|ui| context_menu(ui, s, state, act));
            });
        });

    if let Some(c) = clicked {
        app.services.sel = Some(c);
    }
    if let Some(c) = new_sort {
        let st = &mut app.services;
        if st.sort == c {
            st.asc = !st.asc;
        } else {
            st.sort = c;
            st.asc = true;
        }
    }
}

fn details_window(app: &mut RustTm, ctx: &egui::Context, act: &mut Option<Act>) {
    let Some(name) = app.services.details.clone() else { return };
    let Some(s) = app.services.get(&name).cloned() else {
        app.services.details = None;
        return;
    };
    let state = app.services.effective(&s);
    let deps: Vec<String> = s
        .dependencies
        .iter()
        .map(|d| match app.services.get(d) {
            Some(x) if !x.display.is_empty() => format!("{d}  ({})", x.display),
            _ => d.clone(),
        })
        .collect();
    let mut open = true;
    egui::Window::new(util::strong(format!("{} — properties", display_name(&s))))
        .id(Id::unique("rusttm_service_details"))
        .open(&mut open)
        .collapsible(false)
        .resizable(true)
        .default_width(560.0)
        .pivot(egui::Align2::CENTER_CENTER)
        .default_pos(ctx.content_rect().center())
        .show(ctx, |ui| {
            egui::Grid::new("svc_details_grid").num_columns(2).spacing(vec2(16.0, 8.0)).show(ui, |ui| {
                let key = |ui: &mut Ui, k: &str| {
                    ui.label(RichText::new(k).weak());
                };
                let wrap = |ui: &mut Ui, t: RichText| {
                    ui.scope(|ui| {
                        ui.set_max_width(400.0);
                        ui.add(egui::Label::new(t).selectable(true).wrap());
                    });
                };
                key(ui, "Service name");
                wrap(ui, RichText::new(&s.name));
                ui.end_row();

                key(ui, "Display name");
                wrap(ui, RichText::new(&s.display));
                ui.end_row();

                key(ui, "Description");
                wrap(ui, RichText::new(if s.description.is_empty() { "—" } else { s.description.as_str() }));
                ui.end_row();

                key(ui, "Status");
                ui.horizontal(|ui| status_cell(ui, state));
                ui.end_row();

                key(ui, "PID");
                ui.label(if s.pid != 0 { s.pid.to_string() } else { "—".into() });
                ui.end_row();

                key(ui, "Startup type");
                let cur = s.start_type;
                egui::ComboBox::from_id_salt("svc_start_type").width(230.0).selected_text(s.start_label()).show_ui(
                    ui,
                    |ui| {
                        for t in StartType::CHOICES {
                            if ui.selectable_label(cur == t, t.label()).on_hover_text(start_tip(t)).clicked() {
                                *act = Some(Act::SetStart(s.name.clone(), t));
                            }
                        }
                    },
                );
                ui.end_row();

                key(ui, "Log on as");
                ui.label(if s.account.is_empty() { "—" } else { s.account.as_str() });
                ui.end_row();

                key(ui, "Path to executable");
                wrap(
                    ui,
                    RichText::new(if s.binary_path.is_empty() { "—" } else { s.binary_path.as_str() }).monospace(),
                );
                ui.end_row();

                key(ui, "Group");
                ui.label(if s.group.is_empty() { "—" } else { s.group.as_str() });
                ui.end_row();

                key(ui, "Depends on");
                if deps.is_empty() {
                    ui.label("—");
                } else {
                    ui.vertical(|ui| {
                        for d in &deps {
                            ui.label(d);
                        }
                    });
                }
                ui.end_row();
            });
            ui.add_space(8.0);
            ui.separator();
            ui.horizontal(|ui| {
                let busy = state.is_pending();
                if ui.add_enabled(!state.is_active() && !busy, egui::Button::new(util::itext(ic::PLAY, "Start"))).on_hover_text(START_TIP).clicked() {
                    *act = Some(Act::Ctl(s.name.clone(), Ctl::Start));
                }
                if ui.add_enabled(state.is_active() && !busy, egui::Button::new(util::itext(ic::STOP, "Stop"))).on_hover_text(STOP_TIP).clicked() {
                    *act = Some(Act::Ctl(s.name.clone(), Ctl::Stop));
                }
                if ui.add_enabled(state == SvcState::Running, egui::Button::new(util::itext(ic::REFRESH, "Restart"))).on_hover_text(RESTART_TIP).clicked() {
                    *act = Some(Act::Ctl(s.name.clone(), Ctl::Restart));
                }
                ui.separator();
                if ui.button(util::itext(ic::COPY, "Copy name")).on_hover_text("Copy the service's short name.").clicked() {
                    *act = Some(Act::Copy(s.name.clone()));
                }
                if ui.button(util::itext(ic::WORLD, "Search online")).on_hover_text("Search the web for what this service does.").clicked() {
                    *act = Some(Act::Search(format!("{} {} service", s.name, s.display)));
                }
            });
        });
    if !open || util::esc_closes(ctx) {
        app.services.details = None;
    }
}
