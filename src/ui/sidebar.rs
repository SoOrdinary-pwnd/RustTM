//! Left sidebar: logo, page navigation, live device cards (shared with the Performance
//! page) and the Mini monitor / Dynamic Island buttons at the bottom.

use egui::{Align2, Color32, CornerRadius, Rect, Sense, Stroke, StrokeKind, Ui, UiBuilder, pos2, vec2};

use super::util::{self, ic, *};
use super::{Device, History, Page, RustTm};
use crate::model::Snapshot;

pub fn show(app: &mut RustTm, ui: &mut Ui) {
    ui.add_space(12.0);
    ui.horizontal(|ui| {
        ui.add_space(10.0);
        let logo = app.logo.get_or_insert_with(|| super::logo::texture(ui.ctx())).id();
        let (r, _) = ui.allocate_exact_size(vec2(24.0, 24.0), Sense::hover());
        ui.painter().image(logo, r, Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)), Color32::WHITE);
        ui.add_space(2.0);
        ui.label(util::subtitle("RustTM"));
    });
    ui.add_space(10.0);
    super::global_search::show(app, ui);
    ui.add_space(8.0);

    let pages = [
        (Page::Processes, ic::PROCESSES, "Processes", "Every running app and background process with its CPU, memory, disk and GPU use. End, suspend or slow down any of them."),
        (Page::Performance, ic::PERFORMANCE, "Performance", "Live charts for CPU, memory, disks, network and GPU, plus a 7-day usage history."),
        (Page::Services, ic::SERVICES, "Services", "Windows services: programs Windows runs in the background by itself. Start, stop or change when they start."),
        (Page::Startup, ic::STARTUP, "Startup apps", "Programs that start when you sign in. Disabling the ones you don't need makes sign-in faster."),
        (Page::Gaming, ic::GAMING, "Gaming Mode", "Boost a game: High priority for it, background apps slowed down, faster power plan and a stats overlay."),
        (Page::Tools, ic::TOOLS, "Tools", "Find which app is locking a file or folder, open or clean temp folders, Windows integration."),
        (Page::Settings, ic::SETTINGS, "Settings", "Themes, accent colour, behaviour, Dynamic Island, mini monitor and more."),
    ];
    for (p, icon, label, tip) in pages {
        let highlight = (p == Page::Gaming && app.gaming.active.is_some()).then_some(Color32::from_rgb(90, 200, 120));
        if nav_item(ui, app.page == p, icon, label, highlight, tip) {
            app.page = p;
        }
    }

    ui.add_space(8.0);
    separator(ui);
    ui.add_space(8.0);

    // Bottom: Mini monitor / Dynamic Island. The device cards scroll in between.
    let bottom_h = 2.0 * 34.0 + 18.0;
    let cards_h = (ui.available_height() - bottom_h).max(60.0);
    let mut go: Option<Device> = None;
    match app.snap.clone() {
        Some(s) => {
            egui::ScrollArea::vertical().auto_shrink([false, false]).max_height(cards_h).show(ui, |ui| {
                let glide = app.hist.glide();
                let on_perf = app.page == Page::Performance;
                for e in device_entries(&app.hist, &s, false) {
                    let selected = on_perf && app.device == e.device;
                    if device_card(ui, &e, &app.hist, glide, selected, 78.0) {
                        go = Some(e.device.clone());
                    }
                    ui.add_space(6.0);
                }
            });
        }
        None => {
            ui.allocate_ui(vec2(ui.available_width(), cards_h), |ui| {
                ui.label("Collecting…");
            });
        }
    }
    if let Some(d) = go {
        app.device = d;
        app.page = Page::Performance;
    }

    ui.add_space(4.0);
    separator(ui);
    ui.add_space(6.0);
    let ctx = ui.ctx().clone();
    if nav_item(ui, false, ic::MINI, "Mini monitor", None, "Shrink RustTM to a small always-on-top CPU/GPU/RAM monitor. This window closes to free its memory; reopen it from the mini monitor or the tray icon.") {
        app.open_mini_monitor(&ctx);
    }
    if nav_item(ui, false, ic::ISLAND, "Dynamic Island", None, "Show or hide the Dynamic Island: a clean, transparent pill at the top middle of your screen with the song playing in Spotify, lyrics, time, weather and CPU / GPU usage.") {
        app.toggle_island();
    }
}

fn separator(ui: &mut Ui) {
    let y = ui.cursor().top();
    ui.painter().hline(ui.max_rect().x_range().shrink(10.0), y, Stroke::new(1.0, ui.visuals().widgets.noninteractive.bg_stroke.color));
}

/// Win11-style navigation row: rounded hover/selected fill and an accent pill.
fn nav_item(ui: &mut Ui, selected: bool, icon: &str, label: &str, color: Option<Color32>, tip: &str) -> bool {
    let w = ui.available_width();
    let (rect, resp) = ui.allocate_exact_size(vec2(w, 34.0), Sense::click());
    let rect = rect.shrink2(vec2(4.0, 1.0));
    let v = ui.visuals();
    let accent = v.hyperlink_color;
    let fill = if selected {
        Some(if v.dark_mode { Color32::from_white_alpha(18) } else { Color32::from_black_alpha(14) })
    } else if resp.hovered() {
        Some(if v.dark_mode { Color32::from_white_alpha(10) } else { Color32::from_black_alpha(8) })
    } else {
        None
    };
    let p = ui.painter();
    if let Some(f) = fill {
        p.rect_filled(rect, 5.0, f);
    }
    if selected {
        let bar = Rect::from_center_size(pos2(rect.left() + 1.5, rect.center().y), vec2(3.0, 16.0));
        p.rect_filled(bar, 1.5, accent);
    }
    let text_color = color.unwrap_or(if selected { v.strong_text_color() } else { v.text_color() });
    let icon_color = color.unwrap_or(if selected { accent } else { v.text_color() });
    p.text(pos2(rect.left() + 22.0, rect.center().y), Align2::CENTER_CENTER, icon, util::icon_font(16.0), icon_color);
    let font = if selected { util::strong_font(ui) } else { util::body_font(ui) };
    p.text(pos2(rect.left() + 42.0, rect.center().y), Align2::LEFT_CENTER, label, font, text_color);
    resp.on_hover_cursor(egui::CursorIcon::PointingHand).on_hover_text(tip).clicked()
}

/// What a device card shows. Rings are looked up in `History` when drawn.
pub struct DeviceEntry {
    pub device: Device,
    pub title: String,
    pub value: String,
    pub sub: String,
    pub color: Color32,
    pub max: f32,
    /// At or above 95 %: draw as a flowing rainbow.
    pub busy: bool,
}

pub const BUSY_PCT: f32 = 95.0;
/// Disk / network count as "busy" only above this throughput (bytes/s) …
pub const BUSY_DISK_MIN: f32 = 200.0 * 1024.0 * 1024.0;

pub fn disk_scale(r: &Ring, w: &Ring) -> f32 {
    nice_max(r.max().max(w.max()).max(1024.0 * 1024.0))
}

pub fn net_scale(rx: &Ring, tx: &Ring) -> f32 {
    nice_max(rx.max().max(tx.max()).max(128.0 * 1024.0))
}

pub fn device_entries(h: &History, s: &Snapshot, all_nets: bool) -> Vec<DeviceEntry> {
    let e = h.glide();
    let mut out = Vec::new();
    let cpu = h.cpu.eased(e);
    out.push(DeviceEntry {
        device: Device::Cpu,
        title: "CPU".into(),
        value: format!("{cpu:.0}%"),
        sub: format!("{:.2} GHz base", s.cpu.freq_mhz as f32 / 1000.0),
        color: CPU_COLOR,
        max: 100.0,
        busy: s.cpu.total >= BUSY_PCT,
    });
    let mem = h.mem.eased(e);
    out.push(DeviceEntry {
        device: Device::Memory,
        title: "Memory".into(),
        value: format!("{mem:.0}%"),
        sub: format!("{} / {}", util::bytes(s.mem.used), util::bytes(s.mem.total)),
        color: MEM_COLOR,
        max: 100.0,
        busy: s.mem.percent() >= BUSY_PCT,
    });
    for d in &s.disks {
        if let Some((r, w)) = h.disks.get(&d.id) {
            let scale = disk_scale(r, w);
            let now = (d.read_bps + d.write_bps) as f32;
            out.push(DeviceEntry {
                device: Device::Disk(d.id.clone()),
                title: d.label.clone(),
                value: util::rate(d.read_bps + d.write_bps),
                sub: format!("{} · R {} · W {}", d.kind, util::rate(d.read_bps), util::rate(d.write_bps)),
                color: DISK_COLOR,
                max: scale,
                busy: now >= scale * 0.95 && now >= BUSY_DISK_MIN,
            });
        }
    }
    let nets = if all_nets { s.nets.len() } else { 2 };
    for n in s.nets.iter().take(nets) {
        if let Some((rx, tx)) = h.nets.get(&n.name) {
            out.push(DeviceEntry {
                device: Device::Net(n.name.clone()),
                title: n.name.clone(),
                value: util::bits_rate(n.rx_bps + n.tx_bps),
                sub: format!("↓ {}  ↑ {}", util::bits_rate(n.rx_bps), util::bits_rate(n.tx_bps)),
                color: NET_COLOR,
                max: net_scale(rx, tx),
                busy: false,
            });
        }
    }
    for (i, g) in s.gpus.iter().enumerate() {
        if let Some((u, _, _)) = h.gpus.get(i) {
            let mut sub = short_gpu(&g.name);
            if let Some(t) = g.temp_c {
                sub.push_str(&format!(" · {t} °C"));
            }
            out.push(DeviceEntry {
                device: Device::Gpu(i),
                title: if s.gpus.len() > 1 { format!("GPU {i}") } else { "GPU".into() },
                value: format!("{:.0}%", u.eased(e)),
                sub,
                color: GPU_COLOR,
                max: 100.0,
                busy: g.usage.unwrap_or(0.0) >= BUSY_PCT,
            });
        }
    }
    out
}

fn short_gpu(name: &str) -> String {
    name.replace("NVIDIA GeForce ", "").replace("AMD Radeon ", "Radeon ").replace("Intel(R) ", "")
}

fn rings<'a>(h: &'a History, d: &Device, color: Color32) -> Vec<(&'a Ring, Color32)> {
    match d {
        Device::Cpu => vec![(&h.cpu, color)],
        Device::Memory => vec![(&h.mem, color)],
        Device::Disk(id) => h.disks.get(id).map(|(r, w)| vec![(r, DISK_COLOR), (w, DISK2_COLOR)]).unwrap_or_default(),
        Device::Net(n) => h.nets.get(n).map(|(r, t)| vec![(r, NET_COLOR), (t, NET2_COLOR)]).unwrap_or_default(),
        Device::Gpu(i) => h.gpus.get(*i).map(|g| vec![(&g.0, color)]).unwrap_or_default(),
        Device::History => Vec::new(),
    }
}

/// A device card with a live mini chart. Returns true when clicked.
pub fn device_card(ui: &mut Ui, e: &DeviceEntry, h: &History, glide: f32, selected: bool, height: f32) -> bool {
    let w = ui.available_width();
    let (rect, resp) = ui.allocate_exact_size(vec2(w, height), Sense::click());
    if !ui.is_rect_visible(rect) {
        return resp.clicked();
    }
    let rect = rect.shrink2(vec2(4.0, 0.0));
    let v = ui.visuals().clone();
    let dark = v.dark_mode;
    let base = if dark { Color32::from_white_alpha(8) } else { Color32::from_black_alpha(6) };
    let fill = if selected {
        if dark { Color32::from_white_alpha(20) } else { Color32::from_black_alpha(16) }
    } else if resp.hovered() {
        if dark { Color32::from_white_alpha(14) } else { Color32::from_black_alpha(11) }
    } else {
        base
    };
    let rainbow = e.busy.then(|| util::rainbow_time(ui));
    let p = ui.painter();
    p.rect_filled(rect, CornerRadius::same(8), fill);
    if let Some(t) = rainbow {
        util::rainbow_border(p, rect, 8.0, 2.0, t);
    } else if selected {
        p.rect_stroke(rect, 8.0, Stroke::new(1.0, v.selection.bg_fill), StrokeKind::Inside);
    }
    let left = rect.left() + 10.0;
    let right = rect.right() - 10.0;
    let title_font = util::strong_font(ui);
    let value_color = match rainbow {
        Some(t) => util::rainbow(t, 0.2),
        None => e.color.gamma_multiply(if dark { 1.0 } else { 0.85 }),
    };
    let value_galley = p.layout_no_wrap(e.value.clone(), util::strong_font(ui), value_color);
    let vw = value_galley.size().x;
    p.galley(pos2(right - vw, rect.top() + 8.0), value_galley, value_color);
    let title = p.layout(e.title.clone(), title_font, v.strong_text_color(), (right - left - vw - 8.0).max(20.0));
    let title_job_rect = Rect::from_min_size(pos2(left, rect.top() + 8.0), vec2(right - left - vw - 8.0, 18.0));
    p.with_clip_rect(title_job_rect).galley(title_job_rect.min, title, v.strong_text_color());
    let sub_rect = Rect::from_min_max(pos2(left, rect.top() + 27.0), pos2(right, rect.top() + 42.0));
    let sub_font = util::caption_font(ui);
    p.with_clip_rect(sub_rect).text(sub_rect.left_top(), Align2::LEFT_TOP, &e.sub, sub_font, v.weak_text_color());

    let chart_rect = Rect::from_min_max(pos2(left - 2.0, rect.top() + 44.0), pos2(right + 2.0, rect.bottom() - 7.0));
    let series = rings(h, &e.device, e.color);
    let mut child = ui.new_child(UiBuilder::new().max_rect(chart_rect));
    let style = ChartStyle::new(e.max).glide(glide, h.tick).rainbow(rainbow).line(1.25);
    let c = util::chart(&mut child, chart_rect.size(), &series, &style);
    let clicked = resp.clicked() || c.clicked();
    let tip = device_tip(&e.device);
    resp.on_hover_cursor(egui::CursorIcon::PointingHand).on_hover_text(tip);
    c.on_hover_cursor(egui::CursorIcon::PointingHand).on_hover_text(tip);
    clicked
}

fn device_tip(d: &Device) -> &'static str {
    match d {
        Device::Cpu => "Processor: how busy all cores are together over the last 60 seconds. Click for details per core.",
        Device::Memory => "Memory (RAM) in use out of the total installed. Click for the breakdown (cached, committed, page file).",
        Device::Disk(_) => "How much this drive reads and writes per second. Click for capacity and speeds.",
        Device::Net(_) => "Network traffic through this adapter (download ↓ and upload ↑). Click for addresses and link speed.",
        Device::Gpu(_) => "Graphics card load and temperature. Click for VRAM, power, clock and fan.",
        Device::History => "CPU, memory, GPU and the top apps of the last 7 days.",
    }
}
