//! Usage history (last hour / 24 hours / 7 days): machine charts and the apps
//! that used the most CPU, memory, GPU and disk in the chosen range.

use std::collections::HashMap;
use std::path::PathBuf;

use egui::{Align, Color32, Layout, Rect, RichText, Sense, Stroke, Ui, pos2, vec2};
use egui_extras::{Column, TableBuilder};

use super::util::{self, ic, *};
use super::RustTm;
use crate::history;
use crate::sys::winutil;

#[derive(Clone, Copy, PartialEq, Eq, Default)]
pub enum Range {
    Hour,
    #[default]
    Day,
    Week,
}

impl Range {
    fn secs(self) -> i64 {
        match self {
            Range::Hour => 3600,
            Range::Day => 86_400,
            Range::Week => 7 * 86_400,
        }
    }
    fn bucket_secs(self) -> i64 {
        match self {
            Range::Hour => 60,
            Range::Day => 15 * 60,
            Range::Week => 3600,
        }
    }
    fn label(self) -> &'static str {
        match self {
            Range::Hour => "Last hour",
            Range::Day => "Last 24 hours",
            Range::Week => "Last 7 days",
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Sort {
    Name,
    Cpu,
    Share,
    MemAvg,
    MemPeak,
    Gpu,
    Disk,
}

#[derive(Clone, Default)]
struct Bucket {
    t: i64,
    n: u32,
    cpu: f32,
    mem: f32,
    gpu: f32,
    /// Average bytes/s.
    disk: f32,
}

#[derive(Clone)]
struct AppAgg {
    name: String,
    exe: String,
    cpu_avg: f32,
    cpu_share: f32,
    cpu_time_s: f64,
    mem_avg: u64,
    mem_peak: u64,
    gpu_avg: f32,
    disk: u64,
}

struct Cache {
    key: (u64, Range, Option<usize>, i64),
    buckets: Vec<Bucket>,
    apps: Vec<AppAgg>,
    minutes: usize,
    sel_label: Option<String>,
}

pub struct State {
    range: Range,
    sel: Option<usize>,
    sort: Sort,
    asc: bool,
    cache: Option<Cache>,
    offset: i64,
}

impl Default for State {
    fn default() -> Self {
        Self { range: Range::Day, sel: None, sort: Sort::Cpu, asc: false, cache: None, offset: winutil::local_offset_secs() }
    }
}

const WEEKDAYS: [&str; 7] = ["Thu", "Fri", "Sat", "Sun", "Mon", "Tue", "Wed"];

fn local_label(t: i64, offset: i64, with_day: bool) -> String {
    let l = t + offset;
    let days = l.div_euclid(86_400);
    let sod = l.rem_euclid(86_400);
    let (h, m) = (sod / 3600, (sod % 3600) / 60);
    if with_day {
        let (_, mo, d) = history::civil_from_days(days);
        format!("{} {d}/{mo} {h:02}:{m:02}", WEEKDAYS[days.rem_euclid(7) as usize])
    } else {
        format!("{h:02}:{m:02}")
    }
}

fn build(store: &history::Store, range: Range, sel: Option<usize>, now: i64, offset: i64) -> Cache {
    let bs = range.bucket_secs();
    let end = now - now.rem_euclid(bs) + bs;
    let start = end - range.secs();
    let n = (range.secs() / bs) as usize;
    let mut buckets: Vec<Bucket> = (0..n).map(|i| Bucket { t: start + i as i64 * bs, ..Default::default() }).collect();
    for m in store.range(start, end) {
        let i = ((m.t - start) / bs) as usize;
        if let Some(b) = buckets.get_mut(i) {
            b.n += 1;
            b.cpu += m.cpu_avg;
            b.mem += m.mem_avg;
            b.gpu += m.gpu_avg;
            b.disk += m.disk as f32;
        }
    }
    for b in &mut buckets {
        if b.n > 0 {
            let n = b.n as f32;
            b.cpu /= n;
            b.mem /= n;
            b.gpu /= n;
            b.disk /= n * 60.0;
        }
    }

    let (from, to) = match sel {
        Some(i) if i < n => (start + i as i64 * bs, start + (i as i64 + 1) * bs),
        _ => (start, end),
    };
    /// name, exe, cpu sum, peak mem, mem sum, gpu sum, disk sum
    type Acc = (String, String, f64, u64, f64, f64, f64);
    let mut per: HashMap<&str, Acc> = HashMap::new();
    let mut minutes = 0usize;
    for m in store.range(from, to) {
        minutes += 1;
        for a in &m.apps {
            let e = per.entry(&*a.key).or_insert_with(|| (a.name.to_string(), a.exe.to_string(), 0.0, 0, 0.0, 0.0, 0.0));
            e.0 = a.name.to_string();
            if !a.exe.is_empty() {
                e.1 = a.exe.to_string();
            }
            e.2 += a.cpu as f64;
            e.3 = e.3.max(a.mem_max);
            e.4 += a.mem_avg as f64;
            e.5 += a.gpu as f64;
            e.6 += a.disk as f64;
        }
    }
    let mins = minutes.max(1) as f64;
    let total_cpu: f64 = per.values().map(|v| v.2).sum::<f64>().max(1e-9);
    let logical = store.logical_cpus.max(1) as f64;
    let mut apps: Vec<AppAgg> = per
        .into_values()
        .map(|(name, exe, cpu, peak, mem, gpu, disk)| AppAgg {
            name,
            exe,
            cpu_avg: (cpu / mins) as f32,
            cpu_share: (cpu / total_cpu * 100.0) as f32,
            cpu_time_s: cpu / 100.0 * logical * 60.0,
            mem_avg: (mem / mins) as u64,
            mem_peak: peak,
            gpu_avg: (gpu / mins) as f32,
            disk: disk as u64,
        })
        .collect();
    apps.sort_by(|a, b| b.cpu_avg.total_cmp(&a.cpu_avg).then_with(|| a.name.cmp(&b.name)));
    let sel_label = sel.filter(|&i| i < n).map(|_| {
        format!("{} – {}", local_label(from, offset, range != Range::Hour), local_label(to, offset, false))
    });
    Cache { key: (store.version, range, sel, now / 60), buckets, apps, minutes, sel_label }
}

pub fn show(app: &mut RustTm, ui: &mut Ui) {
    let store_arc = app.shared.history.clone();
    history::ensure_loaded(&store_arc);
    let Ok(store) = store_arc.read() else { return };
    let st = &mut app.history_ui;

    ui.horizontal(|ui| {
        ui.label(util::title("Usage history"));
        util::info_icon(ui, "Averages and peaks recorded once a minute while RustTM runs, kept for 7 days. Click a point in a chart to see which apps were busiest at that moment.");
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            for r in [Range::Week, Range::Day, Range::Hour] {
                let tip = match r {
                    Range::Week => "Show the last 7 days.",
                    Range::Day => "Show the last 24 hours.",
                    Range::Hour => "Show the last hour, minute by minute.",
                };
                if ui.selectable_label(st.range == r, r.label()).on_hover_text(tip).clicked() && st.range != r {
                    st.range = r;
                    st.sel = None;
                }
            }
        });
    });
    ui.label(
        RichText::new("Recorded every minute while RustTM runs and kept for 7 days (saved in %APPDATA%\\RustTM\\history).")
            .small()
            .weak(),
    );
    ui.add_space(6.0);

    if !store.loaded {
        ui.horizontal(|ui| {
            ui.spinner();
            ui.label("Loading history…");
        });
        return;
    }

    let now = history::unix_now();
    let key = (store.version, st.range, st.sel, now / 60);
    if st.cache.as_ref().map(|c| c.key) != Some(key) {
        st.cache = Some(build(&store, st.range, st.sel, now, st.offset));
    }
    drop(store);
    let Some(cache) = st.cache.as_ref() else { return };
    if cache.buckets.iter().all(|b| b.n == 0) {
        ui.add_space(20.0);
        ui.label(util::strong("No history yet for this range."));
        ui.label(RichText::new("The first point appears one minute after RustTM starts. Leave it running in the background to build up a 7-day log.").weak());
        return;
    }

    // ---- charts (2 × 2) ----
    let gap = 12.0;
    let w = ((ui.available_width() - gap) / 2.0).max(120.0);
    let h = 96.0;
    let cpu: Vec<f32> = cache.buckets.iter().map(|b| b.cpu).collect();
    let mem: Vec<f32> = cache.buckets.iter().map(|b| b.mem).collect();
    let gpu: Vec<f32> = cache.buckets.iter().map(|b| b.gpu).collect();
    let disk: Vec<f32> = cache.buckets.iter().map(|b| b.disk).collect();
    let disk_max = nice_max(disk.iter().copied().fold(0.0, f32::max).max(1024.0 * 1024.0));
    let mut clicked: Option<usize> = None;
    let sel = st.sel;
    let buckets = cache.buckets.clone();
    let offset = st.offset;
    let with_day = st.range != Range::Hour;
    let mut chart = |ui: &mut Ui, title: &str, vals: &[f32], color: Color32, max: f32, fmt: &dyn Fn(f32) -> String| {
        ui.vertical(|ui| {
            ui.set_width(w);
            ui.horizontal(|ui| {
                ui.label(util::strong(title));
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    let peak = vals.iter().copied().fold(0.0, f32::max);
                    ui.label(RichText::new(format!("peak {}", fmt(peak))).small().weak());
                });
            });
            let resp = util::chart_values(ui, vec2(w, h), &[(vals, color)], &ChartStyle::new(max).grid(true));
            let n = vals.len().max(2);
            let idx_at = |x: f32| (((x - resp.rect.left()) / resp.rect.width() * (n - 1) as f32).round() as usize).min(n - 1);
            if let Some(i) = sel {
                let x = resp.rect.left() + resp.rect.width() * i as f32 / (n - 1) as f32;
                let band = Rect::from_center_size(pos2(x, resp.rect.center().y), vec2((resp.rect.width() / n as f32).max(3.0), resp.rect.height()));
                ui.painter().rect_filled(band, 0.0, ui.visuals().selection.bg_fill.gamma_multiply(0.35));
            }
            if let Some(p) = resp.hover_pos() {
                let i = idx_at(p.x);
                let x = resp.rect.left() + resp.rect.width() * i as f32 / (n - 1) as f32;
                ui.painter().vline(x, resp.rect.y_range(), Stroke::new(1.0, ui.visuals().weak_text_color()));
                if let Some(b) = buckets.get(i) {
                    let txt = if b.n == 0 {
                        format!("{}\nno data", local_label(b.t, offset, with_day))
                    } else {
                        format!("{}\n{}\nclick to see the top apps then", local_label(b.t, offset, with_day), fmt(vals[i]))
                    };
                    resp.clone().on_hover_text_at_pointer(txt);
                }
            }
            if resp.clicked()
                && let Some(p) = resp.interact_pointer_pos()
            {
                clicked = Some(idx_at(p.x));
            }
            let first = buckets.first().map(|b| local_label(b.t, offset, with_day)).unwrap_or_default();
            ui.horizontal(|ui| {
                ui.label(RichText::new(first).small().weak());
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| ui.label(RichText::new("now").small().weak()));
            });
        });
    };
    let pct_fmt = |v: f32| format!("{v:.0}%");
    let rate_fmt = |v: f32| util::rate(v as u64);
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = gap;
        chart(ui, "CPU", &cpu, CPU_COLOR, 100.0, &pct_fmt);
        chart(ui, "Memory", &mem, MEM_COLOR, 100.0, &pct_fmt);
    });
    ui.add_space(4.0);
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = gap;
        chart(ui, "GPU", &gpu, GPU_COLOR, 100.0, &pct_fmt);
        chart(ui, "Disk", &disk, DISK_COLOR, disk_max, &rate_fmt);
    });
    if let Some(i) = clicked {
        st.sel = if st.sel == Some(i) { None } else { Some(i) };
    }

    // ---- top apps ----
    ui.add_space(10.0);
    ui.horizontal(|ui| {
        ui.label(util::subtitle("Top apps"));
        match &cache.sel_label {
            Some(l) => {
                ui.label(RichText::new(format!("· {l}")).weak());
                if ui
                    .small_button(util::itext(ic::CLOSE, "Whole range"))
                    .on_hover_text("Clear the selected moment and show the top apps of the whole range again.")
                    .clicked()
                {
                    st.sel = None;
                }
            }
            None => {
                ui.label(RichText::new(format!("· {} · {} min recorded", st.range.label().to_lowercase(), cache.minutes)).weak());
            }
        }
    });
    ui.add_space(4.0);
    let mut apps = cache.apps.clone();
    let (sort, asc) = (st.sort, st.asc);
    apps.sort_by(|a, b| {
        let o = match sort {
            Sort::Name => b.name.to_lowercase().cmp(&a.name.to_lowercase()),
            Sort::Cpu => a.cpu_avg.total_cmp(&b.cpu_avg),
            Sort::Share => a.cpu_share.total_cmp(&b.cpu_share),
            Sort::MemAvg => a.mem_avg.cmp(&b.mem_avg),
            Sort::MemPeak => a.mem_peak.cmp(&b.mem_peak),
            Sort::Gpu => a.gpu_avg.total_cmp(&b.gpu_avg),
            Sort::Disk => a.disk.cmp(&b.disk),
        };
        let o = if asc { o } else { o.reverse() };
        o.then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
    });
    let mut new_sort = None;
    let icons = &mut app.icons;
    let dark = ui.visuals().dark_mode;
    // Narrow (e.g. a 900 px window): keep the most useful columns only, so nothing is cut off.
    let avail = ui.available_width();
    let wide = avail >= 720.0;
    let show = [true, true, wide, true, wide, true, wide];
    let ncols = show.iter().filter(|v| **v).count();
    let colw = ((avail - 160.0) / ncols as f32).clamp(64.0, 92.0);
    ui.scope(|ui| {
        ui.visuals_mut().table.cell_margin = egui::Margin::symmetric(8, 0);
        ui.visuals_mut().table.striped = false;
        ui.visuals_mut().table.hovered_row_fill =
            Some(if dark { Color32::from_white_alpha(10) } else { Color32::from_black_alpha(8) });
        TableBuilder::new(ui)
            .id_salt("history_apps")
            .striped(false)
            .sense(Sense::hover())
            .cell_layout(Layout::left_to_right(Align::Center))
            .column(Column::remainder().at_least(140.0).clip(true))
            .columns(Column::initial(colw).at_least(56.0), ncols)
            .header(26.0, |mut h| {
                let cols = [
                    (Sort::Name, "Name", false, "The app (all its processes together)."),
                    (Sort::Cpu, "Avg CPU", true, "Average share of the whole processor while it was running in this range."),
                    (Sort::Share, "CPU share", true, "Its part of all the CPU work done in this range."),
                    (Sort::Share, "CPU time", true, "Total processor time it used (one core fully busy for 1 s = 1 s)."),
                    (Sort::MemAvg, "Avg memory", true, "Average RAM it used."),
                    (Sort::MemPeak, "Peak memory", true, "The most RAM it used at any minute."),
                    (Sort::Gpu, "Avg GPU", true, "Average graphics card load it caused."),
                    (Sort::Disk, "Disk I/O", true, "About how much it read from and wrote to your drives. Windows doesn't measure this for each app, so it is worked out from the drives' own total."),
                ];
                for (i, (c, t, right, tip)) in cols.into_iter().enumerate() {
                    if i > 0 && !show[i - 1] {
                        continue;
                    }
                    h.col(|ui| {
                        let arrow = if sort == c && (i != 3) { if asc { format!(" {}", ic::CHEVRON_UP) } else { format!(" {}", ic::CHEVRON_DOWN) } } else { String::new() };
                        let layout = if right { Layout::right_to_left(Align::Center) } else { Layout::left_to_right(Align::Center) };
                        ui.with_layout(layout, |ui| {
                            let txt = RichText::new(format!("{t}{arrow}")).small().family(util::semibold()).strong();
                            if ui.add(egui::Label::new(txt).sense(Sense::click()).truncate()).on_hover_text(format!("{tip} Click to sort.")).clicked() {
                                new_sort = Some(c);
                            }
                        });
                    });
                }
            })
            .body(|body| {
                body.rows(26.0, apps.len(), |mut row| {
                    let a = &apps[row.index()];
                    row.col(|ui| {
                        ui.spacing_mut().item_spacing.x = 8.0;
                        let path = (!a.exe.is_empty()).then(|| PathBuf::from(&a.exe));
                        icons.show(ui, path.as_deref(), 16.0);
                        ui.add(egui::Label::new(&a.name).truncate()).on_hover_text(if a.exe.is_empty() { a.name.clone() } else { a.exe.clone() });
                    });
                    let right = |row: &mut egui_extras::TableRow, t: f32, s: String| {
                        row.col(|ui| {
                            if let Some(c) = heat(t, dark) {
                                ui.painter().rect_filled(ui.max_rect().expand2(vec2(8.0, 0.0)), 0.0, c);
                            }
                            ui.with_layout(Layout::right_to_left(Align::Center), |ui| ui.label(s));
                        });
                    };
                    let cells = [
                        (a.cpu_avg / 25.0, util::pct(a.cpu_avg)),
                        (a.cpu_share / 60.0, format!("{:.1}%", a.cpu_share)),
                        (0.0, util::duration(a.cpu_time_s as u64)),
                        (a.mem_avg as f32 / (2048.0 * 1024.0 * 1024.0), util::mem_mb(a.mem_avg)),
                        (a.mem_peak as f32 / (4096.0 * 1024.0 * 1024.0), util::mem_mb(a.mem_peak)),
                        (a.gpu_avg / 50.0, util::pct(a.gpu_avg)),
                        (a.disk as f32 / (10.0 * 1024.0 * 1024.0 * 1024.0), util::bytes(a.disk)),
                    ];
                    for (i, (t, txt)) in cells.into_iter().enumerate() {
                        if show[i] {
                            right(&mut row, t, txt);
                        }
                    }
                });
            });
    });
    if let Some(c) = new_sort {
        if st.sort == c {
            st.asc = !st.asc;
        } else {
            st.sort = c;
            st.asc = c == Sort::Name;
        }
    }
}
