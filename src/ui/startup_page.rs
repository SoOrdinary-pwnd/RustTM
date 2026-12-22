//! Startup apps page (like Windows 11 Task Manager's "Startup apps").
//!
//! Everything slow happens on a worker thread: reading the Run keys and
//! Startup folders, resolving shortcuts, reading version info (friendly name +
//! publisher), extracting icons, and finally querying Task Scheduler for logon
//! tasks (which arrive a moment later).

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::mpsc::{Receiver, Sender, channel};

use egui::{Align, Color32, ColorImage, Id, Layout, RichText, Sense, TextureHandle, TextureOptions, Ui, vec2};
use egui_extras::{Column, TableBuilder};

use super::RustTm;
use super::util::{self, ic};
use crate::sys::fileinfo;
use crate::sys::startup::{self, StartupItem};
use crate::sys::winutil;

const ROW_H: f32 = 28.0;
const ICON: f32 = 16.0;

struct Row {
    item: StartupItem,
    icon: Option<TextureHandle>,
}

enum Internal {
    Items(u64, Vec<Row>),
    Tasks(u64, Vec<Row>),
    Toggled { key: String, enabled: bool, result: Result<(), String> },
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum SortCol {
    Name,
    Publisher,
    Status,
    Kind,
    Command,
}

pub struct State {
    rows: Vec<Row>,
    loading: bool,
    tasks_loading: bool,
    loaded_once: bool,
    generation: u64,
    tx: Sender<Internal>,
    rx: Receiver<Internal>,
    busy: HashSet<String>,
    search: String,
    sort: SortCol,
    asc: bool,
    sel: Option<String>,
    details: Option<String>,
    bios: Option<f32>,
}

impl Default for State {
    fn default() -> Self {
        let (tx, rx) = channel();
        Self {
            rows: Vec::new(),
            loading: false,
            tasks_loading: false,
            loaded_once: false,
            generation: 0,
            tx,
            rx,
            busy: HashSet::new(),
            search: String::new(),
            sort: SortCol::Name,
            asc: true,
            sel: None,
            details: None,
            bios: None,
        }
    }
}

/// Read the list if that hasn't happened yet (RustTM's search needs it before the page opens).
pub(super) fn ensure_loaded(app: &mut RustTm) {
    if !app.startup.loaded_once && !app.startup.loading {
        reload(app);
    }
}

impl State {
    pub fn names(&self) -> impl Iterator<Item = &str> {
        self.rows.iter().map(|r| r.item.display.as_str())
    }

    pub fn find(&mut self, name: String) {
        self.search = name;
    }

    fn get(&self, key: &str) -> Option<&Row> {
        self.rows.iter().find(|r| r.item.key() == key)
    }
}

// ---------- background work ----------

fn make_rows(
    ctx: &egui::Context,
    items: Vec<StartupItem>,
    icon_px: usize,
    cache: &mut HashMap<PathBuf, Option<TextureHandle>>,
) -> Vec<Row> {
    items
        .into_iter()
        .map(|mut item| {
            startup::enrich(&mut item);
            let icon = item.file_path().and_then(|p| {
                cache
                    .entry(p.clone())
                    .or_insert_with(|| {
                        let (w, h, px) = fileinfo::icon_rgba(&p, icon_px > 16)?;
                        let (w, h, px) = if icon_px < w.max(h) {
                            (icon_px, icon_px, fileinfo::downscale_rgba(w, h, &px, icon_px))
                        } else {
                            (w, h, px)
                        };
                        let img = ColorImage::from_rgba_unmultiplied([w, h], &px);
                        Some(ctx.load_texture(format!("startup-icon:{}", p.display()), img, TextureOptions::LINEAR))
                    })
                    .clone()
            });
            Row { item, icon }
        })
        .collect()
}

fn reload(app: &mut RustTm) {
    let st = &mut app.startup;
    if st.loading {
        return;
    }
    st.loading = true;
    st.tasks_loading = true;
    st.generation += 1;
    st.bios = startup::last_bios_time();
    let generation = st.generation;
    let tx = st.tx.clone();
    let ctx = app.ctx.clone();
    // Physical pixel size of a 16-pt icon, so icons stay crisp at 125 % / 150 %.
    let icon_px = ((ICON * ctx.pixels_per_point()).round() as usize).clamp(16, 32);
    std::thread::spawn(move || {
        let _com = fileinfo::ComGuard::new();
        let mut cache = HashMap::new();
        let rows = make_rows(&ctx, startup::list(), icon_px, &mut cache);
        let _ = tx.send(Internal::Items(generation, rows));
        ctx.request_repaint();
        let tasks = make_rows(&ctx, startup::logon_tasks(), icon_px, &mut cache);
        let _ = tx.send(Internal::Tasks(generation, tasks));
        ctx.request_repaint();
    });
}

fn toggle(app: &mut RustTm, key: &str) {
    let Some(row) = app.startup.get(key) else { return };
    let item = row.item.clone();
    if app.startup.busy.contains(key) {
        return;
    }
    if item.machine_wide() && !app.is_admin {
        app.toast(
            format!(
                "{} is a startup item for all users. Changing it needs administrator rights (Settings → System → Restart as administrator).",
                item.display
            ),
            true,
        );
        return;
    }
    let enabled = !item.enabled;
    app.startup.busy.insert(key.to_string());
    let key = key.to_string();
    let tx = app.startup.tx.clone();
    let ctx = app.ctx.clone();
    std::thread::spawn(move || {
        let result = startup::set_enabled(&item, enabled);
        let _ = tx.send(Internal::Toggled { key, enabled, result });
        ctx.request_repaint();
    });
}

pub(super) fn drain(app: &mut RustTm) {
    while let Ok(m) = app.startup.rx.try_recv() {
        match m {
            Internal::Items(g, rows) if g == app.startup.generation => {
                app.startup.rows = rows;
                app.startup.loading = false;
                app.startup.loaded_once = true;
            }
            Internal::Tasks(g, rows) if g == app.startup.generation => {
                app.startup.rows.extend(rows);
                app.startup.tasks_loading = false;
            }
            Internal::Items(..) | Internal::Tasks(..) => {}
            Internal::Toggled { key, enabled, result } => {
                app.startup.busy.remove(&key);
                let name = app.startup.get(&key).map(|r| r.item.display.clone()).unwrap_or_default();
                match result {
                    Ok(()) => {
                        if let Some(r) = app.startup.rows.iter_mut().find(|r| r.item.key() == key) {
                            r.item.enabled = enabled;
                        }
                        app.toast(format!("{name} {}", if enabled { "enabled" } else { "disabled" }), false);
                    }
                    Err(e) => app.toast(format!("{name}: {e}"), true),
                }
            }
        }
    }
}

// ---------- UI ----------

enum Act {
    Toggle(String),
    OpenLocation(String),
    Properties(String),
    Search(String),
    Copy(String),
    Details(String),
    Refresh,
}

fn text_cell(ui: &mut Ui, t: impl Into<egui::WidgetText>) {
    ui.add(egui::Label::new(t).selectable(false).truncate());
}

fn icon_cell(ui: &mut Ui, icon: &Option<TextureHandle>) {
    match icon {
        Some(t) => {
            ui.add(egui::Image::new(egui::load::SizedTexture::new(t.id(), vec2(ICON, ICON))));
        }
        None => {
            // Placeholder keeps names aligned.
            let (r, _) = ui.allocate_exact_size(vec2(ICON, ICON), Sense::hover());
            let c = ui.visuals().weak_text_color().gamma_multiply(0.6);
            ui.painter().rect_stroke(r.shrink(2.0), 2.0, egui::Stroke::new(1.0, c), egui::StrokeKind::Inside);
        }
    }
}

fn status_text(ui: &Ui, it: &StartupItem, busy: bool) -> RichText {
    if busy {
        return RichText::new(if it.enabled { "Disabling…" } else { "Enabling…" })
            .color(Color32::from_rgb(230, 165, 40));
    }
    if it.enabled { RichText::new("Enabled") } else { RichText::new("Disabled").color(ui.visuals().weak_text_color()) }
}

const TOGGLE_TIP: &str = "Disable stops the app from starting by itself when you sign in (exactly like Task Manager does it). \
    Nothing is uninstalled or deleted, and Enable turns it back on.";
const LOCATION_TIP: &str = "Open the folder of the program this entry starts, with the file selected.";
const PROPS_TIP: &str = "Windows' file Properties dialog for the program (version, publisher, signature).";

fn kind_tip(kind: &str) -> &'static str {
    match kind {
        "Registry (user)" => "Started from your user's Run key in the registry: only for your account.",
        "Registry (all users)" => "Started from the machine-wide Run key: for every account. Changing it needs administrator rights.",
        "Startup folder (user)" => "A shortcut in your Startup folder (shell:startup).",
        "Startup folder (all users)" => "A shortcut in the all-users Startup folder. Changing it needs administrator rights.",
        "Scheduled task" => "A Task Scheduler task that runs when you sign in.",
        _ => "",
    }
}

fn context_menu(ui: &mut Ui, it: &StartupItem, act: &mut Option<Act>) {
    util::menu_style(ui);
    let glyph = |ui: &mut Ui| {
        ui.label(RichText::new(ic::STARTUP).family(util::icons()).size(20.0).color(ui.visuals().hyperlink_color));
    };
    util::menu_head(ui, &it.display, if it.enabled { "Starts when you sign in" } else { "Turned off" }, glyph);
    let key = it.key();
    if util::menu_item(ui, true, if it.enabled { ic::STOP } else { ic::CHECK }, if it.enabled { "Disable" } else { "Enable" }, it.enabled, TOGGLE_TIP) {
        *act = Some(Act::Toggle(key.clone()));
        ui.close();
    }
    ui.separator();
    if util::menu_item(ui, true, ic::FOLDER, "Open file location", false, LOCATION_TIP) {
        *act = Some(Act::OpenLocation(key.clone()));
        ui.close();
    }
    if util::menu_item(ui, true, ic::WORLD, "Search online", false, "Search the web for what this startup app is.") {
        *act = Some(Act::Search(key.clone()));
        ui.close();
    }
    if util::menu_item(ui, true, ic::LIST, "Properties", false, PROPS_TIP) {
        *act = Some(Act::Properties(key.clone()));
        ui.close();
    }
    ui.separator();
    if util::menu_item(ui, true, ic::INFO, "Details", false, "Where this entry is stored, its full command line and publisher.") {
        *act = Some(Act::Details(key.clone()));
        ui.close();
    }
    if util::menu_item(ui, true, ic::COPY, "Copy command", false, "Copy the command line this entry runs.") {
        *act = Some(Act::Copy(it.command.clone()));
        ui.close();
    }
}

pub fn show(app: &mut RustTm, ui: &mut Ui) {
    drain(app);
    if !app.startup.loaded_once && !app.startup.loading {
        reload(app);
    }
    let mut act: Option<Act> = None;

    header(app, ui, &mut act);
    ui.add_space(6.0);

    if !app.startup.loaded_once {
        ui.add_space(60.0);
        ui.vertical_centered(|ui| {
            ui.spinner();
            ui.add_space(6.0);
            ui.label(RichText::new("Loading startup apps…").weak());
        });
    } else {
        table(app, ui, &mut act);
    }

    let ctx = ui.ctx().clone();
    details_window(app, &ctx, &mut act);

    if let Some(a) = act {
        run(app, &ctx, a);
    }
}

fn run(app: &mut RustTm, ctx: &egui::Context, a: Act) {
    let item = |app: &RustTm, k: &str| app.startup.get(k).map(|r| r.item.clone());
    match a {
        Act::Toggle(k) => toggle(app, &k),
        Act::OpenLocation(k) => match item(app, &k).and_then(|i| i.file_path()) {
            Some(p) if p.exists() => winutil::open_file_location(&p),
            _ => app.toast("Couldn't find the file for this entry.", true),
        },
        Act::Properties(k) => match item(app, &k).and_then(|i| i.file_path()) {
            Some(p) if p.exists() => {
                if !fileinfo::show_properties(&p) {
                    app.toast("Couldn't open the Properties dialog.", true);
                }
            }
            _ => app.toast("Couldn't find the file for this entry.", true),
        },
        Act::Search(k) => {
            if let Some(i) = item(app, &k) {
                let exe = i.target.as_ref().and_then(|t| t.file_name()).map(|f| f.to_string_lossy().to_string());
                let q = match exe {
                    Some(e) if !i.display.eq_ignore_ascii_case(&e) => format!("{} {e}", i.display),
                    _ => i.display.clone(),
                };
                winutil::search_online(&q);
            }
        }
        Act::Copy(t) => {
            ctx.copy_text(t);
            app.toast("Copied command line", false);
        }
        Act::Details(k) => {
            app.startup.sel = Some(k.clone());
            app.startup.details = Some(k);
        }
        Act::Refresh => reload(app),
    }
}

fn header(app: &mut RustTm, ui: &mut Ui, act: &mut Option<Act>) {
    let sel = app.startup.sel.as_deref().and_then(|k| app.startup.get(k)).map(|r| r.item.clone());
    ui.horizontal(|ui| {
        ui.set_min_height(30.0);
        util::page_title(
            ui,
            "Startup apps",
            "Programs that start by themselves when you sign in. Each one makes sign-in a little slower and may run in the background all day.",
        );
        ui.add_space(10.0);
        let w = (ui.available_width() - 20.0).clamp(150.0, 280.0);
        let r = ui
            .add(
                egui::TextEdit::singleline(&mut app.startup.search)
                    .hint_text(util::itext(ic::SEARCH, "Search name, publisher or command"))
                    .desired_width(w),
            )
            .on_hover_text("Filter by name, publisher or command line. Esc clears it.");
        if r.has_focus() && ui.input(|i| i.key_pressed(egui::Key::Escape)) {
            app.startup.search.clear();
        }
    });
    // Second row: actions, left-aligned so nothing overlaps at narrow widths.
    ui.horizontal_wrapped(|ui| {
        let has = sel.is_some();
        let busy = sel.as_ref().is_some_and(|s| app.startup.busy.contains(&s.key()));
        let label = match &sel {
            Some(s) if s.enabled => "Disable",
            Some(_) => "Enable",
            None => "Enable / Disable",
        };
        if ui
            .add_enabled(has && !busy, egui::Button::new(util::strong(label)))
            .on_hover_text(TOGGLE_TIP)
            .on_disabled_hover_text("Select an app first.")
            .clicked()
            && let Some(s) = &sel
        {
            *act = Some(Act::Toggle(s.key()));
        }
        if ui
            .add_enabled(has, egui::Button::new(util::itext(ic::FOLDER, "Open file location")))
            .on_hover_text(LOCATION_TIP)
            .clicked()
            && let Some(s) = &sel
        {
            *act = Some(Act::OpenLocation(s.key()));
        }
        if ui.add_enabled(has, egui::Button::new(util::itext(ic::LIST, "Properties"))).on_hover_text(PROPS_TIP).clicked()
            && let Some(s) = &sel
        {
            *act = Some(Act::Properties(s.key()));
        }
        ui.separator();
        if ui
            .add_enabled(!app.startup.loading, egui::Button::new(util::itext(ic::REFRESH, "Refresh")))
            .on_hover_text("Read the startup entries again (registry, Startup folders and logon tasks).")
            .clicked()
        {
            *act = Some(Act::Refresh);
        }
        let (r, _) = ui.allocate_exact_size(vec2(18.0, 18.0), Sense::hover());
        if app.startup.loaded_once && (app.startup.loading || app.startup.tasks_loading) {
            egui::Spinner::new().size(14.0).paint_at(ui, r);
        }
    });
    let total = app.startup.rows.len();
    let enabled = app.startup.rows.iter().filter(|r| r.item.enabled).count();
    ui.horizontal(|ui| {
        ui.label(RichText::new(format!("{total} apps  ·  {enabled} enabled  ·  {} disabled", total - enabled)).weak());
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            if let Some(b) = app.startup.bios {
                ui.label(RichText::new(format!("Last BIOS time: {b:.1} seconds")).weak())
                    .on_hover_text("How long your PC's firmware (BIOS/UEFI) took before Windows started loading, at the last boot. Startup apps don't affect it.");
            }
        });
    });
    ui.label(
        RichText::new(
            "Disabling an app stops it from starting automatically when you sign in. It doesn't uninstall anything and can be re-enabled anytime.",
        )
        .small()
        .weak(),
    );
}

fn table(app: &mut RustTm, ui: &mut Ui, act: &mut Option<Act>) {
    let st = &app.startup;
    let q = st.search.trim().to_lowercase();
    let mut view: Vec<usize> = (0..st.rows.len())
        .filter(|&i| {
            let it = &st.rows[i].item;
            q.is_empty()
                || it.display.to_lowercase().contains(&q)
                || it.name.to_lowercase().contains(&q)
                || it.publisher.to_lowercase().contains(&q)
                || it.command.to_lowercase().contains(&q)
        })
        .collect();
    let rows = &st.rows;
    let lname = |i: usize| rows[i].item.display.to_lowercase();
    match st.sort {
        SortCol::Name => view.sort_by_cached_key(|&i| lname(i)),
        SortCol::Publisher => view.sort_by_cached_key(|&i| {
            let p = rows[i].item.publisher.to_lowercase();
            (p.is_empty(), p, lname(i))
        }),
        SortCol::Status => view.sort_by_cached_key(|&i| (!rows[i].item.enabled, lname(i))),
        SortCol::Kind => view.sort_by_cached_key(|&i| (rows[i].item.kind_label(), lname(i))),
        SortCol::Command => view.sort_by_cached_key(|&i| rows[i].item.command.to_lowercase()),
    }
    if !st.asc {
        view.reverse();
    }

    if view.is_empty() {
        ui.add_space(40.0);
        ui.vertical_centered(|ui| {
            let msg = if st.rows.is_empty() { "No startup apps found." } else { "No startup apps match your search." };
            ui.label(RichText::new(msg).weak());
        });
        return;
    }

    let (sort, asc) = (st.sort, st.asc);
    let mut new_sort = None;
    let mut clicked: Option<String> = None;
    TableBuilder::new(ui)
        .id_salt("startup_table")
        .striped(false)
        .resizable(true)
        .sense(Sense::click())
        .cell_layout(Layout::left_to_right(Align::Center))
        .column(Column::initial(270.0).at_least(140.0).clip(true))
        .column(Column::initial(200.0).at_least(90.0).clip(true))
        .column(Column::initial(95.0).at_least(80.0).clip(true))
        .column(Column::initial(170.0).at_least(90.0).clip(true))
        .column(Column::remainder().at_least(160.0).clip(true))
        .header(28.0, |mut h| {
            for (col, title, tip) in [
                (SortCol::Name, "Name", "The app's name (from the program file, else the entry name)."),
                (SortCol::Publisher, "Publisher", "Company that made the program, from its file information."),
                (SortCol::Status, "Status", "Enabled = starts when you sign in. Disabled = doesn't (it's still installed)."),
                (SortCol::Kind, "Startup type", "Where Windows finds this entry: a registry Run key, a Startup folder, or a logon scheduled task."),
                (SortCol::Command, "Command line", "The exact program and arguments Windows runs at sign-in."),
            ] {
                let (_, resp) = h.col(|ui| {
                    let arrow = if sort == col { if asc { format!("  {}", ic::CHEVRON_UP) } else { format!("  {}", ic::CHEVRON_DOWN) } } else { String::new() };
                    ui.add(
                        egui::Label::new(util::strong(format!("{title}{arrow}")))
                            .selectable(false)
                            .truncate(),
                    );
                });
                if resp.on_hover_text(format!("{tip} Click to sort.")).clicked() {
                    new_sort = Some(col);
                }
            }
        })
        .body(|body| {
            body.rows(ROW_H, view.len(), |mut row| {
                let r = &st.rows[view[row.index()]];
                let it = &r.item;
                let key = it.key();
                let busy = st.busy.contains(&key);
                row.set_selected(st.sel.as_deref() == Some(key.as_str()));
                row.col(|ui| {
                    ui.add_space(2.0);
                    icon_cell(ui, &r.icon);
                    ui.add_space(2.0);
                    if it.missing() {
                        ui.label(RichText::new(ic::WARNING).family(util::icons()).color(Color32::from_rgb(230, 165, 40)))
                            .on_hover_text("The file this entry starts can't be found.");
                    }
                    let t = if it.enabled {
                        RichText::new(&it.display)
                    } else {
                        RichText::new(&it.display).color(ui.visuals().weak_text_color())
                    };
                    let resp = ui.add(egui::Label::new(t).selectable(false).truncate().show_tooltip_when_elided(false));
                    if it.display != it.name {
                        resp.on_hover_text(format!("{}\nEntry: {}", it.display, it.name));
                    } else {
                        resp.on_hover_text(&it.display);
                    }
                });
                row.col(|ui| text_cell(ui, &it.publisher));
                row.col(|ui| {
                    let t = status_text(ui, it, busy);
                    let tip = if it.enabled { "Starts automatically when you sign in." } else { "Won't start automatically. Enable it to start it at sign-in again." };
                    ui.add(egui::Label::new(t).selectable(false).truncate().sense(Sense::hover())).on_hover_text(tip);
                });
                row.col(|ui| {
                    let k = it.kind_label();
                    ui.add(egui::Label::new(RichText::new(k).weak()).selectable(false).truncate().show_tooltip_when_elided(false).sense(Sense::hover()))
                        .on_hover_text(kind_tip(k));
                });
                row.col(|ui| {
                    let r = ui.add(
                        egui::Label::new(RichText::new(&it.command).weak())
                            .selectable(false)
                            .truncate()
                            .show_tooltip_when_elided(false),
                    );
                    r.on_hover_text(&it.command);
                });
                let resp = row.response();
                if resp.clicked() || resp.secondary_clicked() {
                    clicked = Some(key.clone());
                }
                if resp.double_clicked() {
                    *act = Some(Act::Details(key.clone()));
                }
                resp.context_menu(|ui| context_menu(ui, it, act));
            });
        });

    if let Some(c) = clicked {
        app.startup.sel = Some(c);
    }
    if let Some(c) = new_sort {
        let st = &mut app.startup;
        if st.sort == c {
            st.asc = !st.asc;
        } else {
            st.sort = c;
            st.asc = true;
        }
    }
}

fn details_window(app: &mut RustTm, ctx: &egui::Context, act: &mut Option<Act>) {
    let Some(key) = app.startup.details.clone() else { return };
    let Some(row) = app.startup.get(&key) else {
        app.startup.details = None;
        return;
    };
    let it = row.item.clone();
    let icon = row.icon.clone();
    let busy = app.startup.busy.contains(&key);
    let mut open = true;
    egui::Window::new(RichText::new(format!("{} — startup entry", it.display)).strong())
        .id(Id::unique("rusttm_startup_details"))
        .open(&mut open)
        .collapsible(false)
        .resizable(true)
        .default_width(540.0)
        .pivot(egui::Align2::CENTER_CENTER)
        .default_pos(ctx.content_rect().center())
        .show(ctx, |ui| {
            ui.horizontal(|ui| {
                icon_cell(ui, &icon);
                ui.heading(&it.display);
            });
            ui.add_space(6.0);
            egui::Grid::new("startup_details_grid").num_columns(2).spacing(vec2(16.0, 8.0)).show(ui, |ui| {
                let key_l = |ui: &mut Ui, k: &str| {
                    ui.label(RichText::new(k).weak());
                };
                let val = |ui: &mut Ui, v: &str, mono: bool| {
                    let v = if v.is_empty() { "—" } else { v };
                    let t = if mono { RichText::new(v).monospace() } else { RichText::new(v) };
                    ui.scope(|ui| {
                        ui.set_max_width(400.0);
                        ui.add(egui::Label::new(t).selectable(true).wrap());
                    });
                };
                key_l(ui, "Entry name");
                val(ui, &it.name, false);
                ui.end_row();
                key_l(ui, "Publisher");
                val(ui, &it.publisher, false);
                ui.end_row();
                key_l(ui, "Status");
                ui.label(status_text(ui, &it, busy));
                ui.end_row();
                key_l(ui, "Startup type");
                val(ui, it.kind_label(), false);
                ui.end_row();
                key_l(ui, "Location");
                val(ui, &it.location, true);
                ui.end_row();
                key_l(ui, "Command line");
                val(ui, &it.command, true);
                ui.end_row();
                key_l(ui, "File");
                let f = it.target.as_ref().map(|p| p.display().to_string()).unwrap_or_default();
                val(ui, &f, true);
                ui.end_row();
                key_l(ui, "Startup impact");
                ui.label(RichText::new("Not measured").weak());
                ui.end_row();
            });
            if it.missing() {
                ui.colored_label(Color32::from_rgb(230, 165, 40), util::itext(ic::WARNING, "The file this entry starts can't be found."));
            }
            ui.add_space(8.0);
            ui.separator();
            ui.horizontal(|ui| {
                if ui.add_enabled(!busy, egui::Button::new(if it.enabled { "Disable" } else { "Enable" })).on_hover_text(TOGGLE_TIP).clicked() {
                    *act = Some(Act::Toggle(key.clone()));
                }
                if ui.button(util::itext(ic::FOLDER, "Open file location")).on_hover_text(LOCATION_TIP).clicked() {
                    *act = Some(Act::OpenLocation(key.clone()));
                }
                if ui.button(util::itext(ic::LIST, "Properties")).on_hover_text(PROPS_TIP).clicked() {
                    *act = Some(Act::Properties(key.clone()));
                }
                if ui.button(util::itext(ic::WORLD, "Search online")).on_hover_text("Search the web for what this startup app is.").clicked() {
                    *act = Some(Act::Search(key.clone()));
                }
                if ui.button(util::itext(ic::COPY, "Copy command")).on_hover_text("Copy the command line this entry runs.").clicked() {
                    *act = Some(Act::Copy(it.command.clone()));
                }
            });
        });
    if !open || util::esc_closes(ctx) {
        app.startup.details = None;
    }
}
