//! One search box for all of RustTM (Ctrl+K): pages, settings, tools, running processes,
//! services, startup apps and hardware. Choosing a result opens its page and goes to it.

use egui::{Align2, Key, Modifiers, Rect, Sense, Stroke, Ui, pos2, vec2};

use super::util::{self, ic};
use super::{Device, Msg, Page, RustTm, settings_page, startup_page};
use crate::companion::index::{name_score, words};

const MAX: usize = 40;
const ROW_H: f32 = 40.0;

#[derive(Clone)]
enum Go {
    Page(Page),
    /// Scroll to the setting (or card) with this title on that page.
    Setting(Page, &'static str),
    Process(String),
    Service(String),
    Startup(String),
    Device(Device),
}

#[derive(Clone)]
struct Hit {
    icon: &'static str,
    title: String,
    /// Where it is ("Settings", "Process · 214 MB").
    place: String,
    go: Go,
    score: f32,
}

#[derive(Default)]
pub struct State {
    query: String,
    hits: Vec<Hit>,
    /// What `hits` was made for: query and data sample.
    key: (String, u64),
    selected: usize,
    focus: bool,
    asked_services: bool,
}

/// (title exactly as on the page, other words for it, page).
const SETTINGS: &[(&str, &str, Page)] = &[
    ("Behaviour", "behavior general options", Page::Settings),
    ("Start page", "first page open", Page::Settings),
    ("Ask before ending a task", "confirm kill", Page::Settings),
    ("Always on top", "above windows", Page::Settings),
    ("Startup & background", "autostart boot tray", Page::Settings),
    ("Start RustTM with Windows", "autostart boot sign in startup", Page::Settings),
    ("Start the island and dock with Windows", "autostart boot sign in startup tray", Page::Settings),
    ("Keep running in the background", "tray companion", Page::Settings),
    ("Monitoring", "performance refresh sensors", Page::Settings),
    ("Update speed", "refresh rate interval", Page::Settings),
    ("Hide virtual network adapters", "vpn ethernet", Page::Settings),
    ("Warn me when CPU or memory stays overloaded", "alert notification", Page::Settings),
    ("Theme & colours", "appearance look color", Page::Settings),
    ("Theme", "dark light mica black gradient glass", Page::Settings),
    ("Accent colour", "color highlight", Page::Settings),
    ("Transparency", "glass opacity see through", Page::Settings),
    ("Corner roundness", "round radius", Page::Settings),
    ("Layout & motion", "spacing animations", Page::Settings),
    ("Compact layout", "small rows dense", Page::Settings),
    ("Animated background", "moving colours", Page::Settings),
    ("Reduce motion", "animations smooth off", Page::Settings),
    (settings_page::ISLAND_CARD, "pill notch", Page::Settings),
    ("Show the Dynamic Island", "hide pill notch", Page::Settings),
    ("Attach to the screen edge", "island notch iphone", Page::Settings),
    ("Vertical when docked to a side", "island left right", Page::Settings),
    ("Show CPU / GPU usage", "island stats", Page::Settings),
    ("Show the power button", "shut down restart sleep lock island", Page::Settings),
    ("Games & full screen", "island fullscreen overlay", Page::Settings),
    ("Show FPS in games", "frames per second counter island", Page::Settings),
    ("Stay on top of games", "island overlay fullscreen", Page::Settings),
    ("Time & date", "clock calendar", Page::Settings),
    ("Clock format", "24 hour 12 hour am pm time", Page::Settings),
    ("Date format", "dd mm yyyy day month", Page::Settings),
    ("Show the date", "calendar today", Page::Settings),
    ("Show seconds", "clock time", Page::Settings),
    ("Weather", "temperature forecast", Page::Settings),
    ("Show weather", "temperature", Page::Settings),
    ("City", "weather location", Page::Settings),
    ("Units", "celsius fahrenheit", Page::Settings),
    ("Music & lyrics", "spotify song", Page::Settings),
    ("Show lyrics", "music spotify song", Page::Settings),
    ("Lines shown", "lyrics", Page::Settings),
    ("Search & clipboard", "island tabs", Page::Settings),
    ("Search shortcut", "alt space hotkey island", Page::Settings),
    ("Clipboard history", "copy paste", Page::Settings),
    ("App shortcuts", "island apps add app website", Page::Settings),
    ("Dock", "taskbar mac bar glass", Page::Settings),
    ("Use the dock instead of the taskbar", "glass dock mac bar", Page::Settings),
    ("Hide the dock automatically", "auto hide", Page::Settings),
    ("Icon size", "dock small big", Page::Settings),
    ("Apps & buttons", "dock parts", Page::Settings),
    ("Show in the dock", "date time clock start search remove", Page::Settings),
    ("Pinned apps", "dock pins", Page::Settings),
    ("Start menu", "windows key", Page::Settings),
    ("RustTM's Start menu", "dock start button windows", Page::Settings),
    ("The Windows key opens it", "win key start menu", Page::Settings),
    ("In full-screen games too", "win key windows key start menu fullscreen game", Page::Settings),
    ("Dock animations", "effects", Page::Settings),
    ("Window previews", "dock thumbnails hover", Page::Settings),
    ("Magnify icons", "dock zoom", Page::Settings),
    ("Genie animation", "dock minimise effect", Page::Settings),
    ("Mini monitor", "small overlay resources", Page::Settings),
    ("Network speed and ping", "latency download upload mini monitor", Page::Settings),
    ("Show the mini monitor", "small overlay resources", Page::Settings),
    ("Gaming Mode", "game boost options", Page::Settings),
    ("Start Gaming Mode automatically", "auto game", Page::Settings),
    ("Stats overlay while gaming", "fps cpu gpu overlay", Page::Settings),
    ("Gaming Mode hotkey", "shortcut key", Page::Settings),
    ("Administrator rights", "permissions admin elevated", Page::Settings),
    ("Always open as administrator (Recommended)", "permissions admin elevated uac", Page::Settings),
    (settings_page::TASKMGR_CARD, "ctrl shift esc taskbar replace default", Page::Settings),
    ("Open RustTM instead of Task Manager", "ctrl shift esc taskbar replace default", Page::Settings),
    ("Updates", "new version github upgrade automatic", Page::Settings),
    ("Update RustTM automatically", "new version github upgrade", Page::Settings),
    ("About", "version licence", Page::Settings),
    ("Settings folder", "config file appdata", Page::Settings),
    ("Reset & delete", "uninstall remove factory", Page::Settings),
    ("Reset to defaults", "restore factory", Page::Settings),
    ("Delete RustTM", "uninstall remove delete everything app erase", Page::Settings),
    ("File & folder unlocker", "locked in use delete what is locking", Page::Tools),
    ("Temporary files", "clean temp junk cleanup space", Page::Tools),
    ("Windows integration", "taskbar right click menu", Page::Tools),
    ("Desktop right-click menu", "context menu", Page::Tools),
    ("Use the classic right-click menu", "context menu windows 10", Page::Tools),
    ("Windows 11 right-click menu", "context menu", Page::Tools),
    ("Start menu shortcut", "", Page::Tools),
    ("Desktop shortcut", "icon", Page::Tools),
    ("Automatic start", "gaming mode detect games", Page::Gaming),
    ("Boost", "priority power plan faster fps", Page::Gaming),
    ("Plan to use", "power plan ultimate high performance", Page::Gaming),
    ("Stats overlay", "fps cpu gpu", Page::Gaming),
    ("Lists", "never slow down games", Page::Gaming),
    ("Activity", "gaming mode log", Page::Gaming),
];

const PAGES: &[(&str, &str, &str, Page)] = &[
    ("Processes", "apps tasks running end kill", ic::PROCESSES, Page::Processes),
    ("Performance", "charts graphs usage", ic::PERFORMANCE, Page::Performance),
    ("Services", "background windows", ic::SERVICES, Page::Services),
    ("Startup apps", "boot autostart sign in", ic::STARTUP, Page::Startup),
    ("Gaming Mode", "boost game fps", ic::GAMING, Page::Gaming),
    ("Tools", "unlock temp", ic::TOOLS, Page::Tools),
    ("Settings", "options preferences", ic::SETTINGS, Page::Settings),
];

/// Titles this search knows on the Settings page.
#[cfg(test)]
pub(super) fn settings_titles() -> impl Iterator<Item = &'static str> {
    SETTINGS.iter().filter(|s| s.2 == Page::Settings).map(|s| s.0)
}

fn page_name(p: Page) -> &'static str {
    PAGES.iter().find(|x| x.3 == p).map_or("", |x| x.0)
}

fn find(app: &RustTm, q: &str) -> Vec<Hit> {
    let ws = words(q);
    if ws.is_empty() {
        return Vec::new();
    }
    let mut v: Vec<Hit> = Vec::new();
    let mut add = |icon, title: &str, place: String, extra: &str, go: Go, bonus: f32| {
        if let Some(s) = name_score(title, extra, &ws) {
            v.push(Hit { icon, title: title.to_string(), place, go, score: s + bonus });
        }
    };
    for (t, extra, icon, p) in PAGES {
        add(icon, t, "Page".into(), extra, Go::Page(*p), 20.0);
    }
    for (t, extra, p) in SETTINGS {
        let icon = PAGES.iter().find(|x| x.3 == *p).map_or(ic::SETTINGS, |x| x.2);
        let place = match settings_page::tab_of(t).filter(|_| *p == Page::Settings) {
            Some(tab) => format!("Settings · {}", tab.name()),
            None => page_name(*p).into(),
        };
        add(icon, t, place, extra, Go::Setting(*p, t), 12.0);
    }
    if let Some(s) = &app.snap {
        let mut seen = std::collections::HashMap::<&str, (u64, &str)>::new();
        for p in &s.procs {
            let e = seen.entry(&p.display).or_insert((0, &p.name));
            e.0 += p.mem;
        }
        for (display, (mem, exe)) in seen {
            add(ic::PROCESSES, display, format!("Process · {}", util::bytes(mem)), exe, Go::Process(display.to_string()), 8.0);
        }
        let mut dev = |t: &str, extra: &str, d: Device| add(ic::PERFORMANCE, t, "Performance".into(), extra, Go::Device(d), 14.0);
        dev("CPU", "processor cores", Device::Cpu);
        dev("Memory", "ram", Device::Memory);
        dev("7-day history", "usage log week", Device::History);
        for d in &s.disks {
            dev(&format!("Disk {}", d.id), "drive storage ssd", Device::Disk(d.id.clone()));
        }
        for n in &s.nets {
            dev(&n.name, "network internet wifi ethernet", Device::Net(n.name.clone()));
        }
        for i in 0..s.gpus.len() {
            dev(&if s.gpus.len() > 1 { format!("GPU {i}") } else { "GPU".into() }, "graphics card video", Device::Gpu(i));
        }
    }
    for (display, name) in app.services.names() {
        add(ic::SERVICES, display, "Service".into(), name, Go::Service(name.to_string()), 0.0);
    }
    for n in app.startup.names() {
        add(ic::STARTUP, n, "Startup app".into(), "", Go::Startup(n.to_string()), 6.0);
    }
    v.sort_by(|a, b| b.score.total_cmp(&a.score).then_with(|| a.title.cmp(&b.title)));
    v.truncate(MAX);
    v
}

fn go(app: &mut RustTm, ctx: &egui::Context, g: Go) {
    match g {
        Go::Page(p) => app.page = p,
        Go::Setting(p, title) => {
            app.page = p;
            settings_page::jump_to(ctx, title);
        }
        Go::Process(name) => {
            app.page = Page::Processes;
            app.procs.search = name;
            app.procs.filter = Default::default();
        }
        Go::Service(name) => {
            app.page = Page::Services;
            app.services.find(name);
        }
        Go::Startup(name) => {
            app.page = Page::Startup;
            app.startup.find(name);
        }
        Go::Device(d) => {
            app.page = Page::Performance;
            app.device = d;
        }
    }
}

/// The search box at the top of the sidebar, with its results in front of the page.
pub fn show(app: &mut RustTm, ui: &mut Ui) {
    let ctx = ui.ctx().clone();
    if ctx.input_mut(|i| i.consume_key(Modifiers::CTRL, Key::K)) {
        app.find.focus = true;
    }
    let id = egui::Id::unique("rusttm-search");
    // Taken before the box sees them, so the arrows move through the results.
    let focused = ctx.memory(|m| m.has_focus(id));
    let (mut up, mut down, mut enter, mut esc) = (false, false, false, false);
    if focused {
        ctx.input_mut(|i| {
            up = i.consume_key(Modifiers::NONE, Key::ArrowUp);
            down = i.consume_key(Modifiers::NONE, Key::ArrowDown);
            enter = i.consume_key(Modifiers::NONE, Key::Enter);
            esc = i.consume_key(Modifiers::NONE, Key::Escape);
        });
    }
    let r = ui
        .horizontal(|ui| {
            ui.add_space(6.0);
            let w = ui.available_width() - 6.0;
            ui.add(
                egui::TextEdit::singleline(&mut app.find.query)
                    .id(id)
                    .hint_text(util::itext(ic::SEARCH, "Search RustTM"))
                    .desired_width(w),
            )
        })
        .inner
        .on_hover_text("Search everything in RustTM: pages, settings, tools, processes, services, startup apps and hardware. Shortcut: Ctrl+K.");
    if std::mem::take(&mut app.find.focus) {
        r.request_focus();
    }
    if r.gained_focus() {
        // Lists that are normally read when their page is opened.
        if !app.services.loaded() && !std::mem::replace(&mut app.find.asked_services, true) {
            let (tx, ctx) = (app.tx.clone(), ctx.clone());
            std::thread::spawn(move || {
                let _ = tx.send(Msg::Services(crate::sys::services::list()));
                ctx.request_repaint();
            });
        }
        startup_page::ensure_loaded(app);
    }
    if esc {
        app.find.query.clear();
        ctx.memory_mut(|m| m.surrender_focus(id));
    }
    if app.find.query.trim().is_empty() {
        app.find.hits.clear();
        app.find.key = Default::default();
        return;
    }
    startup_page::drain(app);

    // Again only for new text or new data.
    let key = (app.find.query.clone(), app.snap.as_ref().map_or(0, |s| s.seq));
    if key != app.find.key {
        if key.0 != app.find.key.0 {
            app.find.selected = 0;
        }
        app.find.hits = find(app, &key.0);
        app.find.key = key;
    }
    let n = app.find.hits.len();
    app.find.selected = app.find.selected.min(n.saturating_sub(1));
    if n > 0 {
        if down {
            app.find.selected = (app.find.selected + 1) % n;
        }
        if up {
            app.find.selected = (app.find.selected + n - 1) % n;
        }
    }

    let mut chosen = (enter && n > 0).then_some(app.find.selected);
    let area = egui::Area::new(egui::Id::unique("rusttm-search-results"))
        .order(egui::Order::Foreground)
        .fixed_pos(pos2(r.rect.left(), r.rect.bottom() + 6.0))
        .show(&ctx, |ui| {
            let v = ui.visuals().clone();
            let (bg, _) = (v.window_fill.to_opaque(), 0);
            egui::Frame::popup(ui.style()).fill(bg).show(ui, |ui| {
                ui.set_width(420.0);
                if n == 0 {
                    ui.label("Nothing in RustTM matches that.");
                    return;
                }
                let max_h = (ctx.content_rect().height() - r.rect.bottom() - 60.0).clamp(120.0, 440.0);
                egui::ScrollArea::vertical().max_height(max_h).show(ui, |ui| {
                    ui.spacing_mut().item_spacing.y = 2.0;
                    for (i, h) in app.find.hits.iter().enumerate() {
                        let (rect, resp) = ui.allocate_exact_size(vec2(ui.available_width(), ROW_H), Sense::click());
                        let sel = i == app.find.selected;
                        if sel && (up || down) {
                            ui.scroll_to_rect(rect, None);
                        }
                        if resp.clicked() {
                            chosen = Some(i);
                        }
                        if !ui.is_rect_visible(rect) {
                            continue;
                        }
                        let p = ui.painter();
                        if sel || resp.hovered() {
                            let c = if sel { v.hyperlink_color.gamma_multiply(0.22) } else { v.widgets.hovered.weak_bg_fill };
                            p.rect(rect, 6.0, c, Stroke::NONE, egui::StrokeKind::Inside);
                        }
                        let cy = rect.center().y;
                        p.text(pos2(rect.left() + 20.0, cy), Align2::CENTER_CENTER, h.icon, util::icon_font(16.0), v.hyperlink_color);
                        let place = p.layout_no_wrap(h.place.clone(), util::body_font(ui), v.weak_text_color());
                        let right = rect.right() - 10.0 - place.size().x;
                        p.galley(pos2(right, cy - place.size().y / 2.0), place, v.weak_text_color());
                        let clip = Rect::from_min_max(rect.min, pos2(right - 8.0, rect.max.y));
                        p.with_clip_rect(clip.intersect(p.clip_rect())).text(
                            pos2(rect.left() + 40.0, cy),
                            Align2::LEFT_CENTER,
                            &h.title,
                            util::strong_font(ui),
                            v.strong_text_color(),
                        );
                        resp.on_hover_cursor(egui::CursorIcon::PointingHand);
                    }
                });
            });
        });
    if let Some(i) = chosen {
        let g = app.find.hits[i].go.clone();
        app.find.query.clear();
        ctx.memory_mut(|m| m.surrender_focus(id));
        go(app, &ctx, g);
    } else if ctx.input(|i| i.pointer.any_pressed())
        && ctx.input(|i| i.pointer.interact_pos()).is_some_and(|q| !area.response.rect.contains(q) && !r.rect.contains(q))
    {
        // Clicked elsewhere.
        app.find.query.clear();
    }
}

#[cfg(test)]
mod tests {
    /// Every title in the list must exist on its page, or the jump would go nowhere.
    #[test]
    fn titles_exist() {
        let src = concat!(
            include_str!("settings_page.rs"),
            include_str!("tools_page.rs"),
            include_str!("gaming_page.rs"),
            include_str!("../companion/settings.rs")
        );
        for (t, _, _) in super::SETTINGS {
            assert!(src.contains(&format!("\"{t}\"")), "{t}");
        }
    }
}
