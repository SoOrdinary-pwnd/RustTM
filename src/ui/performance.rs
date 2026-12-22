//! Performance page: device list with live mini charts on the left, a big smooth
//! chart + details on the right, and the 7-day usage history.

use egui::{Align, Color32, Layout, Rect, RichText, Sense, Stroke, StrokeKind, Ui, vec2};

use super::sidebar::{self, BUSY_DISK_MIN, BUSY_PCT};
use super::util::{self, ic, *};
use super::{Device, RustTm, history_page};
use crate::model::Snapshot;

pub fn show(app: &mut RustTm, ui: &mut Ui) {
    let Some(s) = app.snap.clone() else {
        ui.centered_and_justified(|ui| ui.spinner());
        return;
    };
    ui.add_space(2.0);
    ui.horizontal(|ui| {
        util::page_title(
            ui,
            "Performance",
            "Live charts of the last 60 seconds for each part of your PC. Pick a device on the left. Charts glide smoothly only while RustTM is in front; in the background they update once per second to save GPU.",
        )
    });
    ui.add_space(8.0);

    egui::Panel::left("perf_devices")
        .exact_size(228.0)
        .resizable(false)
        .frame(egui::Frame::new())
        .show(ui, |ui| {
            egui::ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| device_list(app, ui, &s));
        });

    egui::CentralPanel::default()
        .frame(egui::Frame::new().inner_margin(egui::Margin { left: 16, right: 4, ..Default::default() }))
        .show(ui, |ui| {
            if app.device == Device::History {
                history_page::show(app, ui);
                return;
            }
            // Scrollbar always reserved: a bar that appears/disappears changes the width, which
            // re-lays out the charts and can flip the bar back — an endless redraw loop.
            egui::ScrollArea::vertical()
                .auto_shrink([false, false])
                .scroll_bar_visibility(egui::scroll_area::ScrollBarVisibility::AlwaysVisible)
                .show(ui, |ui| match app.device.clone() {
                Device::Cpu => cpu(app, ui, &s),
                Device::Memory => memory(app, ui, &s),
                Device::Disk(id) => disk(app, ui, &s, &id),
                Device::Net(n) => net(app, ui, &s, &n),
                Device::Gpu(i) => gpu(app, ui, &s, i),
                Device::History => {}
            });
        });
}

fn device_list(app: &mut RustTm, ui: &mut Ui, s: &Snapshot) {
    let mut go = None;
    let glide = app.hist.glide();
    for e in sidebar::device_entries(&app.hist, s, true) {
        if sidebar::device_card(ui, &e, &app.hist, glide, app.device == e.device, 72.0) {
            go = Some(e.device.clone());
        }
        ui.add_space(4.0);
    }
    ui.add_space(6.0);
    if history_tile(ui, app.device == Device::History) {
        go = Some(Device::History);
    }
    if let Some(d) = go {
        // Make sure a vanished device never leaves the page empty.
        app.device = d;
    }
    let exists = match &app.device {
        Device::Disk(id) => s.disks.iter().any(|d| &d.id == id),
        Device::Net(n) => s.nets.iter().any(|x| &x.name == n),
        Device::Gpu(i) => *i < s.gpus.len(),
        _ => true,
    };
    if !exists {
        app.device = Device::Cpu;
    }
}

fn history_tile(ui: &mut Ui, selected: bool) -> bool {
    let w = ui.available_width();
    let (rect, resp) = ui.allocate_exact_size(vec2(w, 52.0), Sense::click());
    let rect = rect.shrink2(vec2(4.0, 0.0));
    let v = ui.visuals();
    let dark = v.dark_mode;
    let fill = if selected {
        if dark { Color32::from_white_alpha(20) } else { Color32::from_black_alpha(16) }
    } else if resp.hovered() {
        if dark { Color32::from_white_alpha(14) } else { Color32::from_black_alpha(11) }
    } else if dark {
        Color32::from_white_alpha(8)
    } else {
        Color32::from_black_alpha(6)
    };
    let p = ui.painter();
    p.rect_filled(rect, 8.0, fill);
    if selected {
        p.rect_stroke(rect, 8.0, Stroke::new(1.0, v.selection.bg_fill), StrokeKind::Inside);
    }
    p.text(rect.left_center() + vec2(20.0, 0.0), egui::Align2::CENTER_CENTER, ic::HISTORY, util::icon_font(18.0), v.text_color());
    p.text(rect.left_top() + vec2(40.0, 8.0), egui::Align2::LEFT_TOP, "Usage history", util::strong_font(ui), v.strong_text_color());
    p.text(rect.left_top() + vec2(40.0, 28.0), egui::Align2::LEFT_TOP, "Last 7 days · top apps", util::caption_font(ui), v.weak_text_color());
    resp.on_hover_cursor(egui::CursorIcon::PointingHand)
        .on_hover_text("CPU, memory and GPU use of the last 7 days, and which apps used the most. Recorded once a minute while RustTM runs.")
        .clicked()
}

pub fn header(ui: &mut Ui, title: &str, model: &str) {
    ui.horizontal(|ui| {
        ui.label(util::title(title));
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            ui.add(egui::Label::new(RichText::new(model)).truncate());
        });
    });
    ui.add_space(4.0);
}

/// Based on the visible viewport (stable), not on the space left in the scroll content
/// (which changes with the content and can make the layout oscillate).
fn chart_height(ui: &Ui) -> f32 {
    (ui.clip_rect().height() * 0.42).clamp(170.0, 360.0).round()
}

#[allow(clippy::too_many_arguments)]
fn big_chart(ui: &mut Ui, app: &RustTm, label_left: &str, label_right: &str, series: &[(&Ring, Color32)], max: f32, busy: bool, h: f32) {
    ui.horizontal(|ui| {
        ui.label(RichText::new(label_left).small().weak());
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            ui.label(RichText::new(label_right).small().weak());
        });
    });
    let w = ui.available_width();
    let rainbow = busy.then(|| util::rainbow_time(ui));
    let st = ChartStyle::new(max).grid(true).glide(app.hist.glide(), app.hist.tick).rainbow(rainbow).line(1.75);
    util::chart(ui, vec2(w, h), series, &st);
    ui.horizontal(|ui| {
        ui.label(RichText::new(format!("{} seconds", HISTORY)).small().weak());
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| ui.label(RichText::new("0").small().weak()));
    });
    ui.add_space(10.0);
}

/// What each Performance stat means (shown on hover).
fn stat_tip(key: &str) -> &'static str {
    match key {
        "Utilization" => "How busy it is right now, averaged over the last update.",
        "Base speed" => "The processor's rated clock speed. While working it usually runs faster (boost), and slower when idle.",
        "Processes" => "Programs and background tasks running right now.",
        "Threads" => "Threads are the separate lines of work inside processes. Thousands are normal; most are asleep.",
        "Handles" => "Open references to Windows objects (files, registry keys, events…) held by all processes. A number that keeps growing for one app can mean a leak.",
        "Up time" => "Time since Windows last started. Fast Startup / sleep doesn't reset it; a real restart does.",
        "Cores" => "Physical processor cores.",
        "Logical processors" => "What Windows schedules work on: cores × threads per core (Hyper-Threading / SMT).",
        "Computer" => "This PC's name on the network.",
        "Windows" => "Windows edition and version.",
        "In use" => "RAM programs and Windows are using right now (not counting cache).",
        "Available" => "RAM that can be given to programs immediately: free memory plus cache Windows can drop.",
        "Committed" => "Memory programs have reserved, out of the limit (RAM + page file). If it reaches the limit, apps can fail to get memory.",
        "Cached" => "Recently used files kept in RAM so they open faster. Windows frees it instantly when programs need the memory.",
        "Paged pool" => "Memory used by Windows itself and drivers that can be moved to the page file when RAM is short.",
        "Non-paged pool" => "Memory used by Windows itself and drivers that must always stay in RAM. Very large values can mean a driver leak.",
        "Page file in use" => "How much of the page file (disk space used as extra memory) is in use.",
        "Page file size" => "Size of the page file on disk.",
        "Read speed" => "Data read from this drive per second.",
        "Write speed" => "Data written to this drive per second.",
        "Capacity" => "Total size of the drive.",
        "Used" => "Space taken by files.",
        "Free" => "Space left for new files.",
        "Type" => "SSD (fast, no moving parts) or HDD (spinning disk).",
        "File system" => "How the drive stores files (NTFS for Windows drives).",
        "Mount" => "The drive letter or folder this volume is reached at.",
        "Receive" => "Download speed through this adapter right now.",
        "Send" => "Upload speed through this adapter right now.",
        "Total received" => "Data downloaded through this adapter since Windows started.",
        "Total sent" => "Data uploaded through this adapter since Windows started.",
        "Link speed" => "The maximum speed the connection was negotiated at (not your internet speed).",
        "IPv4 address" => "This PC's IPv4 address on this network.",
        "IPv6 address" => "This PC's IPv6 address on this network.",
        "Dedicated memory" => "Graphics card memory (VRAM) in use, out of the total on the card.",
        "Temperature" => "GPU core temperature. Most cards are fine up to the low 80s °C under load.",
        "Power" => "How much power the graphics card draws right now.",
        "Core clock" => "Current GPU core clock speed. It rises under load and drops when idle.",
        "Fan" => "GPU fan speed as a percentage of maximum. 0 % at idle is normal on many cards.",
        "Vendor" => "Who made the GPU.",
        _ => "",
    }
}

/// Task-Manager style stats: small grey label above a larger value.
fn stats(ui: &mut Ui, id: &str, items: &[(&str, String)]) {
    let cols = ((ui.available_width() / 170.0).floor() as usize).clamp(2, 5);
    egui::Grid::new(id).num_columns(cols).min_col_width(140.0).spacing([24.0, 10.0]).show(ui, |ui| {
        for (i, (k, v)) in items.iter().enumerate() {
            let r = ui
                .vertical(|ui| {
                    ui.label(RichText::new(*k).small().weak());
                    ui.add(egui::Label::new(util::large(v)).truncate());
                })
                .response;
            let tip = stat_tip(k);
            if !tip.is_empty() {
                r.on_hover_text(tip);
            }
            if i % cols == cols - 1 {
                ui.end_row();
            }
        }
    });
}

fn segmented(ui: &mut Ui, value: &mut bool, off: (&str, &str), on: (&str, &str)) {
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 2.0;
        if ui.selectable_label(!*value, off.0).on_hover_text(off.1).clicked() {
            *value = false;
        }
        if ui.selectable_label(*value, on.0).on_hover_text(on.1).clicked() {
            *value = true;
        }
    });
}

fn cpu(app: &mut RustTm, ui: &mut Ui, s: &Snapshot) {
    header(ui, "CPU", &s.cpu.brand);
    let id = egui::Id::unique("perf_cpu_logical");
    let mut logical = ui.data(|d| d.get_temp::<bool>(id)).unwrap_or(false);
    ui.horizontal(|ui| {
        ui.label(RichText::new("Graph:").small().weak());
        segmented(
            ui,
            &mut logical,
            ("Overall utilization", "One chart for the whole processor."),
            ("Logical processors", "One small chart per logical processor (core / thread), to see if one core is maxed out."),
        );
    });
    ui.data_mut(|d| d.insert_temp(id, logical));
    ui.add_space(4.0);
    let busy = s.cpu.total >= BUSY_PCT;
    let h = chart_height(ui);
    if logical && !app.hist.cores.is_empty() {
        let n = app.hist.cores.len();
        let cols = ((n as f32).sqrt().ceil() as usize).clamp(2, 8);
        let rows = n.div_ceil(cols);
        let gap = 6.0;
        let w = (ui.available_width() - gap * (cols as f32 - 1.0)) / cols as f32;
        let ch = ((h + 40.0 - gap * (rows as f32 - 1.0)) / rows as f32 - 16.0).max(34.0);
        let glide = app.hist.glide();
        let rainbow_t = util::rainbow_time_if(ui, s.cpu.per_core.iter().any(|&c| c >= BUSY_PCT));
        egui::Grid::new("cores").spacing([gap, gap]).show(ui, |ui| {
            for (i, r) in app.hist.cores.iter().enumerate() {
                ui.vertical(|ui| {
                    ui.horizontal(|ui| {
                        ui.label(RichText::new(format!("CPU {i}")).small().weak());
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            ui.label(RichText::new(format!("{:.0}%", r.eased(glide))).small());
                        });
                    });
                    let core_busy = r.last() >= BUSY_PCT;
                    let st = ChartStyle::new(100.0)
                        .grid(false)
                        .glide(glide, app.hist.tick)
                        .rainbow(if core_busy { rainbow_t } else { None })
                        .line(1.25);
                    util::chart(ui, vec2(w, ch), &[(r, CPU_COLOR)], &st);
                });
                if (i + 1) % cols == 0 {
                    ui.end_row();
                }
            }
        });
        ui.add_space(10.0);
    } else {
        big_chart(ui, app, "% Utilization", "100%", &[(&app.hist.cpu, CPU_COLOR)], 100.0, busy, h);
    }
    let e = app.hist.glide();
    stats(
        ui,
        "cpu_stats",
        &[
            ("Utilization", format!("{:.0}%", app.hist.cpu.eased(e))),
            ("Base speed", format!("{:.2} GHz", s.cpu.freq_mhz as f32 / 1000.0)),
            ("Processes", s.procs.len().to_string()),
            ("Threads", if s.perf.threads > 0 { s.perf.threads.to_string() } else { "—".into() }),
            ("Handles", if s.perf.handles > 0 { s.perf.handles.to_string() } else { "—".into() }),
            ("Up time", util::duration(s.uptime_s)),
            ("Cores", s.cpu.physical.to_string()),
            ("Logical processors", s.cpu.logical.to_string()),
            ("Computer", s.host.clone()),
            ("Windows", s.os.clone()),
        ],
    );
}

fn memory(app: &mut RustTm, ui: &mut Ui, s: &Snapshot) {
    header(ui, "Memory", &format!("{} total", util::bytes(s.mem.total)));
    let h = chart_height(ui);
    big_chart(ui, app, "Memory usage", &util::bytes(s.mem.total), &[(&app.hist.mem, MEM_COLOR)], 100.0, s.mem.percent() >= BUSY_PCT, h);

    // Composition: In use | Cached | Free
    let total = s.mem.total.max(1) as f32;
    let cached = s.perf.cached.min(s.mem.available);
    let free = s.mem.available.saturating_sub(cached);
    ui.label(RichText::new("Memory composition").small().weak());
    let w = ui.available_width();
    let (rect, resp) = ui.allocate_exact_size(vec2(w, 30.0), Sense::hover());
    let p = ui.painter();
    let dark = ui.visuals().dark_mode;
    p.rect_filled(rect, 4.0, if dark { Color32::from_black_alpha(70) } else { Color32::from_white_alpha(200) });
    let used_w = rect.width() * s.mem.used as f32 / total;
    let cached_w = rect.width() * cached as f32 / total;
    let r_used = Rect::from_min_size(rect.min, vec2(used_w, rect.height()));
    let r_cached = Rect::from_min_size(rect.min + vec2(used_w, 0.0), vec2(cached_w, rect.height()));
    p.rect_filled(r_used, egui::CornerRadius { nw: 4, sw: 4, ne: 0, se: 0 }, MEM_COLOR.gamma_multiply(0.8));
    p.rect_filled(r_cached, 0.0, MEM_COLOR.gamma_multiply(0.3));
    p.vline(r_used.right(), rect.y_range(), Stroke::new(1.0, MEM_COLOR));
    p.rect_stroke(rect, 4.0, Stroke::new(1.0, MEM_COLOR.gamma_multiply(0.7)), StrokeKind::Inside);
    resp.on_hover_text(format!(
        "In use: {} — used by programs and Windows\nCached: {} — recently used files, freed instantly when needed\nFree: {} — not used at all",
        util::bytes(s.mem.used),
        util::bytes(cached),
        util::bytes(free)
    ));
    ui.horizontal(|ui| {
        util::legend(ui, MEM_COLOR.gamma_multiply(0.8), &format!("In use {}", util::bytes(s.mem.used))).on_hover_text(stat_tip("In use"));
        ui.add_space(12.0);
        util::legend(ui, MEM_COLOR.gamma_multiply(0.3), &format!("Cached {}", util::bytes(cached))).on_hover_text(stat_tip("Cached"));
        ui.add_space(12.0);
        util::legend(ui, Color32::from_gray(90), &format!("Free {}", util::bytes(free))).on_hover_text("RAM that nothing uses at all, not even the cache.");
    });
    ui.add_space(10.0);
    let commit = if s.perf.commit_limit > 0 {
        format!("{} / {}", util::bytes(s.perf.commit_total), util::bytes(s.perf.commit_limit))
    } else {
        "—".into()
    };
    stats(
        ui,
        "mem_stats",
        &[
            ("In use", util::bytes(s.mem.used)),
            ("Available", util::bytes(s.mem.available)),
            ("Committed", commit),
            ("Cached", util::bytes(cached)),
            ("Paged pool", util::bytes(s.perf.paged_pool)),
            ("Non-paged pool", util::bytes(s.perf.nonpaged_pool)),
            ("Page file in use", util::bytes(s.mem.swap_used)),
            ("Page file size", util::bytes(s.mem.swap_total)),
        ],
    );
}

fn disk(app: &mut RustTm, ui: &mut Ui, s: &Snapshot, id: &str) {
    let Some(d) = s.disks.iter().find(|d| d.id == id) else {
        ui.label("This disk is no longer available.");
        return;
    };
    let Some((r, w)) = app.hist.disks.get(id) else { return };
    let max = sidebar::disk_scale(r, w);
    header(ui, &d.label, &format!("{} · {}", d.kind, d.fs));
    ui.horizontal(|ui| {
        util::legend(ui, DISK_COLOR, "Read").on_hover_text(stat_tip("Read speed"));
        ui.add_space(10.0);
        util::legend(ui, DISK2_COLOR, "Write").on_hover_text(stat_tip("Write speed"));
    });
    let now = (d.read_bps + d.write_bps) as f32;
    let busy = now >= max * 0.95 && now >= BUSY_DISK_MIN;
    let h = chart_height(ui);
    big_chart(ui, app, "Transfer rate", &util::rate(max as u64), &[(r, DISK_COLOR), (w, DISK2_COLOR)], max, busy, h);
    let used = d.total.saturating_sub(d.available);
    stats(
        ui,
        "disk_stats",
        &[
            ("Read speed", util::rate(d.read_bps)),
            ("Write speed", util::rate(d.write_bps)),
            ("Capacity", util::bytes(d.total)),
            ("Used", format!("{} ({:.0}%)", util::bytes(used), used as f32 / d.total.max(1) as f32 * 100.0)),
            ("Free", util::bytes(d.available)),
            ("Type", d.kind.clone()),
            ("File system", d.fs.clone()),
            ("Mount", d.mount.clone()),
        ],
    );
}

fn net(app: &mut RustTm, ui: &mut Ui, s: &Snapshot, name: &str) {
    let Some(n) = s.nets.iter().find(|n| n.name == name) else {
        ui.label("This adapter is no longer available.");
        return;
    };
    let Some((rx, tx)) = app.hist.nets.get(name) else { return };
    let max = sidebar::net_scale(rx, tx);
    header(ui, &n.name, if n.desc.is_empty() { "Network adapter" } else { &n.desc });
    ui.horizontal(|ui| {
        util::legend(ui, NET_COLOR, "Receive").on_hover_text(stat_tip("Receive"));
        ui.add_space(10.0);
        util::legend(ui, NET2_COLOR, "Send").on_hover_text(stat_tip("Send"));
    });
    let h = chart_height(ui);
    big_chart(ui, app, "Throughput", &util::bits_rate(max as u64), &[(rx, NET_COLOR), (tx, NET2_COLOR)], max, false, h);
    let opt = |o: &Option<String>| o.clone().unwrap_or_else(|| "—".into());
    stats(
        ui,
        "net_stats",
        &[
            ("Receive", util::bits_rate(n.rx_bps)),
            ("Send", util::bits_rate(n.tx_bps)),
            ("Total received", util::bytes(n.total_rx)),
            ("Total sent", util::bytes(n.total_tx)),
            ("Link speed", n.link_mbps.map(|m| if m >= 1000 { format!("{:.1} Gbps", m as f32 / 1000.0) } else { format!("{m} Mbps") }).unwrap_or("—".into())),
            ("IPv4 address", opt(&n.ipv4)),
            ("IPv6 address", opt(&n.ipv6)),
        ],
    );
}

fn gpu(app: &mut RustTm, ui: &mut Ui, s: &Snapshot, i: usize) {
    let Some(g) = s.gpus.get(i) else {
        ui.label("GPU not available.");
        return;
    };
    let Some((u, v, t)) = app.hist.gpus.get(i) else { return };
    header(ui, if s.gpus.len() > 1 { format!("GPU {i}") } else { "GPU".into() }.as_str(), &g.name);
    let busy = g.usage.unwrap_or(0.0) >= BUSY_PCT;
    let h = chart_height(ui) * 0.85;
    big_chart(ui, app, "Utilization", "100%", &[(u, GPU_COLOR)], 100.0, busy, h);

    let glide = app.hist.glide();
    let half = (ui.available_width() - 12.0) / 2.0;
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 0.0;
        ui.vertical(|ui| {
            ui.set_width(half);
            let vram = match (g.vram_used, g.vram_total) {
                (Some(a), Some(b)) => format!("{} / {}", util::bytes(a), util::bytes(b)),
                _ => String::new(),
            };
            ui.horizontal(|ui| {
                ui.label(RichText::new("Dedicated GPU memory").small().weak()).on_hover_text(stat_tip("Dedicated memory"));
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| ui.label(RichText::new(vram).small().weak()));
            });
            let vbusy = v.last() >= BUSY_PCT;
            let st = ChartStyle::new(100.0).grid(true).glide(glide, app.hist.tick).rainbow(util::rainbow_time_if(ui, vbusy));
            util::chart(ui, vec2(half, 110.0), &[(v, GPU2_COLOR)], &st);
        });
        ui.add_space(12.0);
        ui.vertical(|ui| {
            ui.set_width(half);
            ui.horizontal(|ui| {
                ui.label(RichText::new("Temperature").small().weak()).on_hover_text(stat_tip("Temperature"));
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    ui.label(RichText::new(g.temp_c.map(|c| format!("{c} °C")).unwrap_or("not available".into())).small().weak())
                });
            });
            let st = ChartStyle::new(100.0).grid(true).glide(glide, app.hist.tick);
            util::chart(ui, vec2(half, 110.0), &[(t, Color32::from_rgb(240, 180, 60))], &st);
        });
    });
    ui.add_space(10.0);
    let opt = |o: Option<String>| o.unwrap_or_else(|| "—".into());
    stats(
        ui,
        "gpu_stats",
        &[
            ("Utilization", opt(g.usage.map(|_| format!("{:.0}%", u.eased(glide))))),
            (
                "Dedicated memory",
                match (g.vram_used, g.vram_total) {
                    (Some(a), Some(b)) => format!("{} / {}", util::bytes(a), util::bytes(b)),
                    _ => "—".into(),
                },
            ),
            ("Temperature", opt(g.temp_c.map(|t| format!("{t} °C")))),
            ("Power", opt(g.power_w.map(|p| format!("{p:.0} W")))),
            ("Core clock", opt(g.clock_mhz.map(|c| format!("{c} MHz")))),
            ("Fan", opt(g.fan_pct.map(|f| format!("{f}%")))),
            ("Vendor", if g.vendor.is_empty() { "—".into() } else { g.vendor.clone() }),
        ],
    );
}
