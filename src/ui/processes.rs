//! Processes page: By type (one row per app with its process tree) / List / Tree
//! views, Task-Manager heat shading, rainbow cells for heavy hitters, actions.
//!
//! Rows are built once per snapshot (or when the view / sort / filter /
//! expansion changes), never per frame, and their order is stable: ties are
//! broken by name and PID, small value changes never swap rows, and the order is
//! frozen while the mouse is over the table.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::Arc;

use egui::{Align, Align2, Color32, Layout, Rect, RichText, Sense, Shape, Stroke, Ui, pos2, vec2};
use egui_extras::{Column, TableBuilder};

use super::util::{self, heat, ic};
use super::{Page, PrevVals, RustTm, widgets};
use crate::model::{ProcInfo, ProcKind, Snapshot};
use crate::sys::proc_ops::{self, Priority};
use crate::sys::winutil;

// ---- "RGB" thresholds: cells at or above these flow as a rainbow ----
pub const RGB_CPU_PCT: f32 = 50.0;
pub const RGB_GPU_PCT: f32 = 60.0;
pub const RGB_MEM_FRACTION: f32 = 0.25;
pub const RGB_MEM_BYTES: u64 = 4 * 1024 * 1024 * 1024;
pub const RGB_DISK_BPS: u64 = 100 * 1024 * 1024;
pub const RGB_GPU_MEM_BYTES: u64 = 6 * 1024 * 1024 * 1024;
/// Machine totals in the header at or above this flow as a rainbow.
pub const RGB_TOTAL_PCT: f32 = 95.0;

// ---- quick filters ----
const HIGH_CPU_PCT: f32 = 2.0;
const HIGH_MEM_BYTES: u64 = 500 * 1024 * 1024;

#[derive(Clone, Copy, PartialEq, Eq, Default, Debug)]
pub enum View {
    #[default]
    ByType,
    List,
    Tree,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum SortCol {
    Name,
    Pid,
    Status,
    Cpu,
    Mem,
    Disk,
    Gpu,
    GpuMem,
}

#[derive(Clone, Copy, PartialEq, Eq, Default, Debug)]
pub enum Filter {
    #[default]
    All,
    HighCpu,
    HighMem,
    Suspended,
}

#[derive(Clone, PartialEq, Eq, Debug)]
pub enum Sel {
    Pid(u32),
    Group(ProcKind, String),
}

#[derive(Clone, PartialEq, Eq, Hash, Debug)]
enum RowKey {
    Section(ProcKind),
    Group(ProcKind, String),
    Pid(u32),
}

pub enum Confirm {
    Group { name: String, pids: Vec<u32> },
    Tree { name: String, pids: Vec<u32> },
    Single { name: String, pid: u32 },
}

pub struct Affinity {
    pid: u32,
    name: String,
    mask: usize,
    system: usize,
}

#[derive(Clone, PartialEq)]
struct RowsKey {
    seq: u64,
    view: View,
    sort: SortCol,
    asc: bool,
    search: String,
    filter: Filter,
    expand_ver: u64,
}

pub struct State {
    pub view: View,
    pub sort: SortCol,
    pub asc: bool,
    pub search: String,
    pub filter: Filter,
    pub sel: Option<Sel>,
    pub collapsed_sections: HashSet<ProcKind>,
    pub expanded_groups: HashSet<(ProcKind, String)>,
    pub collapsed_tree: HashSet<u32>,
    pub suspended: HashSet<u32>,
    pub confirm: Option<Confirm>,
    pub properties: Option<u32>,
    /// Command line of the process in the Properties dialog (read once when it opens).
    props_cmd: Option<(u32, Option<String>)>,
    pub affinity: Option<Affinity>,
    /// F6: keep showing this snapshot in the table.
    pub paused: Option<Arc<Snapshot>>,
    /// Cached (pid, priority, efficiency) for the selection.
    info: Option<(u32, Option<Priority>, Option<bool>)>,
    rows: Vec<Row>,
    rows_key: Option<RowsKey>,
    ranks: HashMap<RowKey, u32>,
    rank_ctx: Option<(View, SortCol, bool)>,
    expand_ver: u64,
    table_rect: Option<Rect>,
    hover_row: Option<usize>,
    focus_search: bool,
    scroll_to: Option<usize>,
}

impl Default for State {
    fn default() -> Self {
        Self {
            view: View::ByType,
            sort: SortCol::Cpu,
            asc: false,
            search: String::new(),
            filter: Filter::All,
            sel: None,
            collapsed_sections: HashSet::new(),
            expanded_groups: HashSet::new(),
            collapsed_tree: HashSet::new(),
            suspended: HashSet::new(),
            confirm: None,
            properties: None,
            props_cmd: None,
            affinity: None,
            paused: None,
            info: None,
            rows: Vec::new(),
            rows_key: None,
            ranks: HashMap::new(),
            rank_ctx: None,
            expand_ver: 0,
            table_rect: None,
            hover_row: None,
            focus_search: false,
            scroll_to: None,
        }
    }
}

#[derive(Default, Clone, Copy)]
struct Agg {
    cpu: f32,
    mem: u64,
    disk: u64,
    gpu: Option<f32>,
    gpu_mem: Option<u64>,
}

impl Agg {
    fn of<'a>(procs: impl IntoIterator<Item = &'a ProcInfo>) -> Self {
        let mut a = Agg::default();
        for p in procs {
            a.cpu += p.cpu;
            a.mem += p.mem;
            a.disk += p.disk_bps();
            if let Some(g) = p.gpu {
                a.gpu = Some(a.gpu.unwrap_or(0.0) + g);
            }
            if let Some(g) = p.gpu_mem {
                a.gpu_mem = Some(a.gpu_mem.unwrap_or(0) + g);
            }
        }
        a.gpu = a.gpu.map(|g| g.min(100.0));
        a
    }
    fn num(&self, sort: SortCol) -> f64 {
        match sort {
            SortCol::Cpu => self.cpu as f64,
            SortCol::Mem => self.mem as f64,
            SortCol::Disk => self.disk as f64,
            SortCol::Gpu => self.gpu.unwrap_or(0.0) as f64,
            SortCol::GpuMem => self.gpu_mem.unwrap_or(0) as f64,
            _ => 0.0,
        }
    }
}

enum Row {
    Section { kind: ProcKind, count: usize },
    Group { kind: ProcKind, key: String, main: usize, count: usize, agg: Agg, prev_cpu: f32, prev_gpu: f32, open: bool },
    Proc { idx: usize, depth: usize, children: bool, open: bool },
}

// ---------- ordering ----------

struct Item {
    key: RowKey,
    num: f64,
    name: String,
    pid: u32,
    payload: usize,
}

#[derive(Clone, Copy, PartialEq)]
enum Mode {
    /// Exact sort (first build, or after the sort changed).
    Full,
    /// Keep the previous order unless a value clearly overtakes its neighbour.
    Lazy,
    /// Keep the previous order (mouse over the table); new rows go last.
    Frozen,
}

/// How much `a` must beat `b` by before it may move above it.
fn hysteresis(sort: SortCol, a: f64, b: f64) -> f64 {
    let m = a.abs().max(b.abs());
    match sort {
        SortCol::Cpu => 0.1 + 0.15 * m,
        SortCol::Gpu => 0.2 + 0.15 * m,
        SortCol::Mem | SortCol::GpuMem => 1024.0 * 1024.0 + 0.03 * m,
        SortCol::Disk => 64.0 * 1024.0 + 0.2 * m,
        _ => 0.0,
    }
}

fn exact_cmp(sort: SortCol, asc: bool, a: &Item, b: &Item) -> std::cmp::Ordering {
    let by_name = a.name.cmp(&b.name).then(a.pid.cmp(&b.pid));
    match sort {
        SortCol::Name => {
            if asc {
                by_name
            } else {
                by_name.reverse()
            }
        }
        _ => {
            let o = a.num.total_cmp(&b.num);
            let o = if asc { o } else { o.reverse() };
            o.then(by_name)
        }
    }
}

fn arrange(mut items: Vec<Item>, mode: Mode, sort: SortCol, asc: bool, ranks: &HashMap<RowKey, u32>) -> Vec<usize> {
    let numeric = !matches!(sort, SortCol::Name | SortCol::Pid | SortCol::Status);
    if mode == Mode::Full || (mode == Mode::Lazy && !numeric) {
        items.sort_by(|a, b| exact_cmp(sort, asc, a, b));
        return items.into_iter().map(|i| i.payload).collect();
    }
    // Previous order first; unknown rows after, in exact order.
    items.sort_by(|a, b| match (ranks.get(&a.key), ranks.get(&b.key)) {
        (Some(x), Some(y)) => x.cmp(y),
        (Some(_), None) => std::cmp::Ordering::Less,
        (None, Some(_)) => std::cmp::Ordering::Greater,
        (None, None) => exact_cmp(sort, asc, a, b),
    });
    if mode == Mode::Lazy {
        let signed = |i: &Item| if asc { -i.num } else { i.num };
        for i in 1..items.len() {
            let mut j = i;
            while j > 0 {
                let (a, b) = (signed(&items[j]), signed(&items[j - 1]));
                if a - b > hysteresis(sort, a, b) {
                    items.swap(j, j - 1);
                    j -= 1;
                } else {
                    break;
                }
            }
        }
    }
    items.into_iter().map(|i| i.payload).collect()
}

fn proc_num(sort: SortCol, p: &ProcInfo, suspended: &HashSet<u32>) -> f64 {
    match sort {
        SortCol::Pid => p.pid as f64,
        SortCol::Status => (suspended.contains(&p.pid) as u8 * 2 + p.eco as u8) as f64,
        s => Agg::of([p]).num(s),
    }
}

fn matches_search(p: &ProcInfo, q: &str) -> bool {
    q.is_empty()
        || p.name.to_lowercase().contains(q)
        || p.display.to_lowercase().contains(q)
        || p.pid.to_string().starts_with(q)
        || p.window_title.as_ref().is_some_and(|t| t.to_lowercase().contains(q))
}

fn passes_filter(f: Filter, a: &Agg, mut pids: impl Iterator<Item = u32>, suspended: &HashSet<u32>) -> bool {
    match f {
        Filter::All => true,
        Filter::HighCpu => a.cpu >= HIGH_CPU_PCT,
        Filter::HighMem => a.mem >= HIGH_MEM_BYTES,
        Filter::Suspended => pids.any(|p| suspended.contains(&p)),
    }
}

/// The process a group row represents: the window owner (largest), else the
/// root of the group's tree (oldest).
fn main_of(s: &Snapshot, members: &[usize]) -> usize {
    let set: HashSet<u32> = members.iter().map(|&i| s.procs[i].pid).collect();
    let mut best = members[0];
    let score = |i: usize| {
        let p = &s.procs[i];
        let is_root = p.parent.is_none_or(|pp| !set.contains(&pp) || pp == p.pid);
        (p.kind == ProcKind::App, is_root, u64::MAX - p.start_time, p.mem, u32::MAX - p.pid)
    };
    for &i in members {
        if score(i) > score(best) {
            best = i;
        }
    }
    best
}

fn build_rows(st: &State, s: &Snapshot, mode: Mode) -> Vec<Row> {
    let q = st.search.trim().to_lowercase();
    let mut rows = Vec::new();
    let view = if (!q.is_empty() || st.filter != Filter::All) && st.view == View::Tree { View::List } else { st.view };
    let (sort, asc) = (st.sort, st.asc);
    let item = |key: RowKey, num: f64, name: &str, pid: u32, payload: usize| Item {
        key,
        num,
        name: name.to_lowercase(),
        pid,
        payload,
    };

    match view {
        View::List => {
            let items: Vec<Item> = (0..s.procs.len())
                .filter(|&i| {
                    let p = &s.procs[i];
                    matches_search(p, &q)
                        && passes_filter(st.filter, &Agg::of([p]), std::iter::once(p.pid), &st.suspended)
                })
                .map(|i| {
                    let p = &s.procs[i];
                    item(RowKey::Pid(p.pid), proc_num(sort, p, &st.suspended), &p.display, p.pid, i)
                })
                .collect();
            for idx in arrange(items, mode, sort, asc, &st.ranks) {
                rows.push(Row::Proc { idx, depth: 0, children: false, open: false });
            }
        }
        View::Tree => {
            let pids: HashSet<u32> = s.procs.iter().map(|p| p.pid).collect();
            let mut children: BTreeMap<u32, Vec<usize>> = BTreeMap::new();
            let mut roots = Vec::new();
            for (i, p) in s.procs.iter().enumerate() {
                match p.parent {
                    Some(pp) if pp != p.pid && pids.contains(&pp) => children.entry(pp).or_default().push(i),
                    _ => roots.push(i),
                }
            }
            let order = |v: &[usize]| -> Vec<usize> {
                let items = v
                    .iter()
                    .map(|&i| {
                        let p = &s.procs[i];
                        item(RowKey::Pid(p.pid), proc_num(sort, p, &st.suspended), &p.display, p.pid, i)
                    })
                    .collect();
                arrange(items, mode, sort, asc, &st.ranks)
            };
            #[allow(clippy::too_many_arguments)]
            fn walk(
                i: usize,
                depth: usize,
                s: &Snapshot,
                ch: &BTreeMap<u32, Vec<usize>>,
                closed: &HashSet<u32>,
                rows: &mut Vec<Row>,
                seen: &mut HashSet<u32>,
                order: &dyn Fn(&[usize]) -> Vec<usize>,
            ) {
                let pid = s.procs[i].pid;
                if !seen.insert(pid) {
                    return;
                }
                let kids = ch.get(&pid);
                let open = !closed.contains(&pid);
                rows.push(Row::Proc { idx: i, depth, children: kids.is_some_and(|k| !k.is_empty()), open });
                if open && let Some(k) = kids {
                    for c in order(k) {
                        walk(c, depth + 1, s, ch, closed, rows, seen, order);
                    }
                }
            }
            let mut seen = HashSet::new();
            for r in order(&roots) {
                walk(r, 0, s, &children, &st.collapsed_tree, &mut rows, &mut seen, &order);
            }
        }
        View::ByType => {
            for kind in [ProcKind::App, ProcKind::Background, ProcKind::Windows] {
                // Group members (BTreeMap: deterministic iteration).
                let mut groups: BTreeMap<&str, Vec<usize>> = BTreeMap::new();
                for (i, p) in s.procs.iter().enumerate() {
                    if p.section == kind {
                        groups.entry(p.group.as_str()).or_default().push(i);
                    }
                }
                // Search matches any member; the quick filter looks at the whole group.
                let mut items = Vec::new();
                let mut info: HashMap<usize, (String, Vec<usize>, Agg, usize)> = HashMap::new();
                for (gi, (key, members)) in groups.into_iter().enumerate() {
                    if !q.is_empty() && !members.iter().any(|&i| matches_search(&s.procs[i], &q)) {
                        continue;
                    }
                    let agg = Agg::of(members.iter().map(|&i| &s.procs[i]));
                    if !passes_filter(st.filter, &agg, members.iter().map(|&i| s.procs[i].pid), &st.suspended) {
                        continue;
                    }
                    let main = main_of(s, &members);
                    let num = if sort == SortCol::Pid {
                        s.procs[main].pid as f64
                    } else if sort == SortCol::Status {
                        members.iter().map(|&i| proc_num(sort, &s.procs[i], &st.suspended)).fold(0.0, f64::max)
                    } else {
                        agg.num(sort)
                    };
                    let rk = if members.len() == 1 { RowKey::Pid(s.procs[main].pid) } else { RowKey::Group(kind, key.to_string()) };
                    items.push(item(rk, num, &s.procs[main].display, s.procs[main].pid, gi));
                    info.insert(gi, (key.to_string(), members, agg, main));
                }
                if items.is_empty() {
                    continue;
                }
                rows.push(Row::Section { kind, count: items.len() });
                if st.collapsed_sections.contains(&kind) {
                    continue;
                }
                for gi in arrange(items, mode, sort, asc, &st.ranks) {
                    let Some((key, members, agg, main)) = info.remove(&gi) else { continue };
                    if members.len() == 1 {
                        rows.push(Row::Proc { idx: main, depth: 1, children: false, open: false });
                        continue;
                    }
                    let open = st.expanded_groups.contains(&(kind, key.clone()));
                    rows.push(Row::Group {
                        kind,
                        key,
                        main,
                        count: members.len(),
                        agg,
                        prev_cpu: 0.0,
                        prev_gpu: 0.0,
                        open,
                    });
                    if open {
                        group_tree(st, s, &members, main, mode, &mut rows);
                    }
                }
            }
        }
    }
    rows
}

/// Members of an expanded group as a little tree: the main process first, its
/// children nested under it, then other same-exe helpers.
fn group_tree(st: &State, s: &Snapshot, members: &[usize], main: usize, mode: Mode, rows: &mut Vec<Row>) {
    let set: HashMap<u32, usize> = members.iter().map(|&i| (s.procs[i].pid, i)).collect();
    let mut children: BTreeMap<u32, Vec<usize>> = BTreeMap::new();
    let mut roots = Vec::new();
    for &i in members {
        let p = &s.procs[i];
        match p.parent {
            Some(pp) if pp != p.pid && set.contains_key(&pp) && i != main => children.entry(pp).or_default().push(i),
            _ => roots.push(i),
        }
    }
    let order = |v: &[usize]| -> Vec<usize> {
        let items = v
            .iter()
            .map(|&i| {
                let p = &s.procs[i];
                Item {
                    key: RowKey::Pid(p.pid),
                    num: proc_num(st.sort, p, &st.suspended),
                    name: p.display.to_lowercase(),
                    pid: p.pid,
                    payload: i,
                }
            })
            .collect();
        arrange(items, mode, st.sort, st.asc, &st.ranks)
    };
    let mut ordered_roots = vec![main];
    ordered_roots.extend(order(&roots).into_iter().filter(|&i| i != main));
    let mut seen = HashSet::new();
    let mut stack: Vec<(usize, usize)> = ordered_roots.into_iter().rev().map(|i| (i, 2)).collect();
    while let Some((i, depth)) = stack.pop() {
        if !seen.insert(i) {
            continue;
        }
        rows.push(Row::Proc { idx: i, depth: depth.min(7), children: false, open: false });
        if let Some(k) = children.get(&s.procs[i].pid) {
            for c in order(k).into_iter().rev() {
                stack.push((c, depth + 1));
            }
        }
    }
}

fn descendants(s: &Snapshot, root: u32) -> Vec<u32> {
    let mut ch: HashMap<u32, Vec<u32>> = HashMap::new();
    for p in &s.procs {
        if let Some(pp) = p.parent
            && pp != p.pid
        {
            ch.entry(pp).or_default().push(p.pid);
        }
    }
    let mut out = vec![root];
    let mut i = 0;
    let mut seen: HashSet<u32> = HashSet::from([root]);
    while i < out.len() {
        if let Some(k) = ch.get(&out[i]) {
            for &c in k {
                if seen.insert(c) {
                    out.push(c);
                }
            }
        }
        i += 1;
    }
    out
}

fn row_key(r: &Row, s: &Snapshot) -> RowKey {
    match r {
        Row::Section { kind, .. } => RowKey::Section(*kind),
        Row::Group { kind, key, .. } => RowKey::Group(*kind, key.clone()),
        Row::Proc { idx, .. } => RowKey::Pid(s.procs[*idx].pid),
    }
}

fn row_sel(r: &Row, s: &Snapshot) -> Option<Sel> {
    match r {
        Row::Section { .. } => None,
        Row::Group { kind, key, .. } => Some(Sel::Group(*kind, key.clone())),
        Row::Proc { idx, .. } => Some(Sel::Pid(s.procs[*idx].pid)),
    }
}

/// Rebuild the cached rows if anything they depend on changed.
fn refresh_rows(app: &mut RustTm, s: &Snapshot, pointer_over_table: bool) {
    let st = &mut app.procs;
    let key = RowsKey {
        seq: s.seq,
        view: st.view,
        sort: st.sort,
        asc: st.asc,
        search: st.search.clone(),
        filter: st.filter,
        expand_ver: st.expand_ver,
    };
    if st.rows_key.as_ref() == Some(&key) {
        return;
    }
    let ctx_now = (st.view, st.sort, st.asc);
    let only_new_data = st.rows_key.as_ref().is_some_and(|k| {
        k.view == key.view && k.sort == key.sort && k.asc == key.asc && k.search == key.search && k.filter == key.filter
    });
    let mode = if st.rank_ctx != Some(ctx_now) || st.ranks.is_empty() {
        Mode::Full
    } else if pointer_over_table || !only_new_data {
        // Expanding a group / typing a search keeps the existing order too.
        Mode::Frozen
    } else {
        Mode::Lazy
    };
    let mut rows = build_rows(st, s, mode);
    for r in &mut rows {
        if let Row::Group { kind, key, prev_cpu, prev_gpu, .. } = r {
            let (mut c, mut g) = (0.0, 0.0);
            for p in s.procs.iter().filter(|p| p.section == *kind && &p.group == key) {
                let pv = app.prev.get(&p.pid).copied().unwrap_or(PrevVals { cpu: p.cpu, gpu: p.gpu.unwrap_or(0.0) });
                c += pv.cpu;
                g += pv.gpu;
            }
            *prev_cpu = c;
            *prev_gpu = g.min(100.0);
        }
    }
    st.ranks = rows.iter().enumerate().map(|(i, r)| (row_key(r, s), i as u32)).collect();
    st.rank_ctx = Some(ctx_now);
    st.rows = rows;
    st.rows_key = Some(key);
}

// ---------- page ----------

pub fn show(app: &mut RustTm, ui: &mut Ui) {
    let Some(live) = app.snap.clone() else {
        ui.centered_and_justified(|ui| ui.spinner());
        return;
    };
    let s = app.procs.paused.clone().unwrap_or(live);

    // Refresh cached priority / efficiency for the selected pid.
    if let Some(Sel::Pid(pid)) = app.procs.sel
        && app.procs.info.as_ref().map(|i| i.0) != Some(pid)
    {
        app.procs.info = Some((pid, proc_ops::get_priority(pid), proc_ops::get_efficiency(pid)));
    }

    toolbar(app, ui, &s);
    ui.add_space(6.0);

    let pointer_over = app.procs.table_rect.is_some_and(|r| ui.rect_contains_pointer(r));
    refresh_rows(app, &s, pointer_over);
    keyboard(app, ui, &s);
    app.procs.table_rect = Some(ui.available_rect_before_wrap());

    table(app, ui, &s);
}

fn keyboard(app: &mut RustTm, ui: &mut Ui, s: &Snapshot) {
    let typing = ui.ctx().memory(|m| m.focused().is_some());
    let (ctrl_f, esc, enter, del, f6, up, down) = ui.input(|i| {
        (
            i.modifiers.command && i.key_pressed(egui::Key::F),
            i.key_pressed(egui::Key::Escape),
            i.key_pressed(egui::Key::Enter),
            i.key_pressed(egui::Key::Delete),
            i.key_pressed(egui::Key::F6),
            i.key_pressed(egui::Key::ArrowUp),
            i.key_pressed(egui::Key::ArrowDown),
        )
    });
    if app.procs.confirm.is_some() || app.procs.affinity.is_some() {
        return;
    }
    if ctrl_f {
        app.procs.focus_search = true;
    }
    if f6 {
        toggle_pause(app);
    }
    if esc {
        if !app.procs.search.is_empty() {
            app.procs.search.clear();
        } else if !typing {
            app.procs.sel = None;
        }
    }
    if typing {
        return;
    }
    if del && app.procs.sel.is_some() {
        run_action(app, s, Action::End);
    }
    if enter && app.procs.sel.is_some() {
        run_action(app, s, Action::Properties);
    }
    if up || down {
        let sels: Vec<(usize, Sel)> =
            app.procs.rows.iter().enumerate().filter_map(|(i, r)| row_sel(r, s).map(|x| (i, x))).collect();
        if sels.is_empty() {
            return;
        }
        let cur = app.procs.sel.as_ref().and_then(|c| sels.iter().position(|(_, x)| x == c));
        let next = match (cur, down) {
            (None, _) => 0,
            (Some(c), true) => (c + 1).min(sels.len() - 1),
            (Some(c), false) => c.saturating_sub(1),
        };
        app.procs.sel = Some(sels[next].1.clone());
        app.procs.scroll_to = Some(sels[next].0);
    }
}

fn toggle_pause(app: &mut RustTm) {
    if app.procs.paused.take().is_none() {
        app.procs.paused = app.snap.clone();
    }
    app.procs.rows_key = None;
}

fn chip(ui: &mut Ui, on: bool, text: &str, tip: &str) -> bool {
    let v = ui.visuals();
    let accent = v.hyperlink_color;
    let fill = if on { accent.gamma_multiply(0.30) } else { Color32::TRANSPARENT };
    let stroke = if on { Stroke::new(1.0, accent.gamma_multiply(0.9)) } else { v.widgets.inactive.bg_stroke };
    ui.add(egui::Button::new(RichText::new(text).small()).fill(fill).stroke(stroke).corner_radius(12.0).min_size(vec2(0.0, 24.0)))
        .on_hover_text(tip)
        .clicked()
}

/// What each priority level means (shown on hover in the priority menus).
pub fn priority_tip(p: Priority) -> &'static str {
    match p {
        Priority::Realtime => {
            "Runs before almost everything else, even parts of Windows itself (mouse, keyboard, disk). \
             ⚠ Can freeze the whole PC if this program gets busy. Almost never a good idea; needs administrator rights."
        }
        Priority::High => "Gets the CPU before normal programs. Good for a game or a render you want to finish first.",
        Priority::AboveNormal => "Slightly ahead of normal programs when the CPU is busy.",
        Priority::Normal => "The default for almost every program.",
        Priority::BelowNormal => "Lets normal programs go first when the CPU is busy.",
        Priority::Idle => "Only runs when nothing else needs the CPU (Windows calls this \"Idle\"). Good for background work you don't care about.",
    }
}

pub const EFFICIENCY_TIP: &str = "Tells Windows this process isn't urgent: it gets low CPU priority and runs on power-saving cores / \
    clock speeds (EcoQoS). Good for background apps; it can make the app slower. Same as Task Manager's Efficiency mode. \
    Turn it off to go back to normal.";
const END_TASK_TIP: &str = "Closes the program immediately (like Task Manager's End task). Anything unsaved in it is lost. \
    For an app with several processes, all of them are ended. Shortcut: Delete.";
const END_TREE_TIP: &str = "Ends this process and every process it started (its children, their children, …). \
    Useful when a launcher keeps restarting things. Unsaved data is lost.";
const SUSPEND_TIP: &str = "Freezes the process: it stays in memory but gets no CPU time at all until you resume it. \
    The app will look \"Not responding\" while suspended.";
const RESUME_TIP: &str = "Unfreezes a suspended process so it runs normally again.";
const AFFINITY_TIP: &str = "Choose which CPU cores (logical processors) this process may run on. Normally all of them; \
    limiting it can help old games or keep a heavy task off some cores.";
const LOCATION_TIP: &str = "Opens the folder that contains this program's .exe in Explorer, with the file selected.";
const COPY_PATH_TIP: &str = "Copies the full path of the program's .exe to the clipboard.";
const SEARCH_TIP: &str = "Searches the web for this process name, to find out what it is.";
const PROPERTIES_TIP: &str = "Details about this process: path, command line, user, priority, affinity, uptime. Shortcut: Enter.";
const GAMING_TIP: &str = "Start Gaming Mode for this app: High priority for it, background apps slowed down, faster power plan. Undone when you stop.";

fn toolbar(app: &mut RustTm, ui: &mut Ui, s: &Snapshot) {
    // Narrow windows (≈ 900 px): icon-only buttons and shorter labels, so nothing overlaps.
    let narrow = ui.available_width() < 820.0;
    ui.horizontal(|ui| {
        ui.label(util::subtitle("Processes"));
        ui.add_space(10.0);
        let has_sel = app.procs.sel.is_some();
        // Right side first, so the search box can take whatever width is left.
        let actions_w = if narrow { 300.0 } else { 440.0 };
        let id = egui::Id::unique("proc_search");
        let search_w = (ui.available_width() - actions_w - 40.0).clamp(140.0, 300.0);
        let r = ui
            .add(
                egui::TextEdit::singleline(&mut app.procs.search)
                    .id(id)
                    .hint_text(util::itext(ic::SEARCH, "Search name, title or PID"))
                    .desired_width(search_w),
            )
            .on_hover_text("Filter the list by process name, window title or PID. Shortcut: Ctrl+F, Esc clears it.");
        if app.procs.focus_search {
            r.request_focus();
            app.procs.focus_search = false;
        }
        if !app.procs.search.is_empty() && util::icon_button(ui, ic::CLOSE, "Clear search (Esc)").clicked() {
            app.procs.search.clear();
        }

        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            let end = egui::Button::new(util::strong("End task")).min_size(vec2(84.0, 28.0));
            if ui.add_enabled(has_sel, end).on_hover_text(END_TASK_TIP).on_disabled_hover_text("Select a process first.").clicked() {
                run_action(app, s, Action::End);
            }
            if let Some(Sel::Pid(pid)) = app.procs.sel.clone() {
                let (prio, eff) = app.procs.info.as_ref().filter(|i| i.0 == pid).map(|i| (i.1, i.2)).unwrap_or((None, None));
                let eff_on = eff == Some(true);
                let label = if narrow { ic::LEAF.to_string() } else { util::itext(ic::LEAF, "Efficiency mode") };
                if ui.selectable_label(eff_on, label).on_hover_text(EFFICIENCY_TIP).clicked() {
                    run_action(app, s, Action::Efficiency(!eff_on));
                }
                let mut chosen = None;
                egui::ComboBox::from_id_salt("prio")
                    .selected_text(prio.map(|p| p.label()).unwrap_or("Priority"))
                    .width(if narrow { 100.0 } else { 120.0 })
                    .show_ui(ui, |ui| {
                        for p in Priority::ALL {
                            if ui.selectable_label(prio == Some(p), p.label()).on_hover_text(priority_tip(p)).clicked() {
                                chosen = Some(p);
                            }
                        }
                    })
                    .response
                    .on_hover_text("CPU priority: who gets the processor first when it's busy. Hover a level to see what it does.");
                if let Some(p) = chosen {
                    run_action(app, s, Action::Priority(p));
                }
            }
            if has_sel {
                let clicked = if narrow {
                    util::icon_button(ui, ic::LIST, PROPERTIES_TIP).clicked()
                } else {
                    ui.button(util::itext(ic::LIST, "Properties")).on_hover_text(PROPERTIES_TIP).clicked()
                };
                if clicked {
                    run_action(app, s, Action::Properties);
                }
            }
        });
    });
    ui.add_space(4.0);
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 4.0;
        for (v, label, tip) in [
            (View::ByType, "By type", "Like Task Manager: Apps, Background processes and Windows processes, one row per app (click the arrow to see its processes)."),
            (View::List, "List", "Every process on its own row, no grouping."),
            (View::Tree, "Tree", "Processes nested under the process that started them (parent → children)."),
        ] {
            if chip(ui, app.procs.view == v, label, tip) {
                app.procs.view = v;
            }
        }
        ui.add_space(6.0);
        ui.separator();
        ui.add_space(4.0);
        for (f, label, short, tip) in [
            (Filter::All, "All", "All", "Show every process."),
            (Filter::HighCpu, "High CPU", "CPU", "Only apps using at least 2 % of the CPU right now."),
            (Filter::HighMem, "High memory", "Memory", "Only apps using at least 500 MB of memory."),
            (Filter::Suspended, "Suspended", "Suspended", "Only processes you suspended (frozen) from RustTM."),
        ] {
            if chip(ui, app.procs.filter == f, if narrow { short } else { label }, tip) {
                app.procs.filter = f;
            }
        }
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            let paused = app.procs.paused.is_some();
            let txt = match (paused, narrow) {
                (true, false) => util::itext(ic::PLAY, "Paused — F6 to resume"),
                (true, true) => util::itext(ic::PLAY, "Resume"),
                (false, false) => util::itext(ic::PAUSE, "Pause (F6)"),
                (false, true) => util::itext(ic::PAUSE, "Pause"),
            };
            let mut b = egui::Button::new(RichText::new(txt).small()).corner_radius(12.0).min_size(vec2(0.0, 24.0));
            if paused {
                b = b.fill(Color32::from_rgb(200, 140, 30)).stroke(Stroke::NONE);
            }
            let tip = "F6: freeze the list so rows stop moving while you look or click (the charts keep running). Press again to resume.";
            if ui.add(b).on_hover_text(tip).clicked() {
                toggle_pause(app);
            }
            if !narrow {
                let n = s.procs.len();
                ui.label(RichText::new(format!("{n} processes")).small().weak());
            }
        });
    });
}

/// Draw a small disclosure triangle; returns true when clicked.
fn arrow(ui: &mut Ui, open: bool) -> bool {
    let (rect, resp) = ui.allocate_exact_size(vec2(16.0, 16.0), Sense::click());
    let c = if resp.hovered() { ui.visuals().strong_text_color() } else { ui.visuals().text_color().gamma_multiply(0.8) };
    let ctr = rect.center();
    let pts = if open {
        vec![ctr + vec2(-4.0, -2.0), ctr + vec2(4.0, -2.0), ctr + vec2(0.0, 3.0)]
    } else {
        vec![ctr + vec2(-2.0, -4.0), ctr + vec2(3.0, 0.0), ctr + vec2(-2.0, 4.0)]
    };
    ui.painter().add(Shape::convex_polygon(pts, c, Stroke::NONE));
    resp.clicked()
}

struct CellCtx {
    dark: bool,
    hovered: bool,
    selected: bool,
}

/// One numeric cell: heat (or rainbow) background, right-aligned text.
fn num_cell(row: &mut egui_extras::TableRow<'_, '_>, c: &CellCtx, t: f32, rgb: bool, text: String, dim: bool) {
    row.col(|ui| {
        let full = ui.max_rect().expand2(vec2(8.0, 0.0));
        let p = ui.painter().clone();
        if rgb && !c.selected {
            let time = util::rainbow_time(ui);
            util::paint_rainbow_rect(&p, full, time, if c.dark { 0.62 } else { 0.72 });
            util::shadow_text(
                &p,
                pos2(ui.max_rect().right(), ui.max_rect().center().y),
                Align2::RIGHT_CENTER,
                &text,
                util::body_font(ui),
                Color32::WHITE,
            );
            return;
        }
        if !c.selected
            && let Some(col) = heat(t, c.dark)
        {
            p.rect_filled(full, 0.0, col);
            if c.hovered {
                p.rect_filled(full, 0.0, if c.dark { Color32::from_white_alpha(10) } else { Color32::from_black_alpha(10) });
            }
        }
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            let mut rt = RichText::new(text);
            if dim {
                rt = rt.color(ui.visuals().weak_text_color());
            } else if !c.dark && t > 0.02 && !c.selected {
                rt = rt.color(Color32::from_gray(20));
            }
            ui.add(egui::Label::new(rt).selectable(false));
        });
    });
}

#[allow(clippy::too_many_arguments)]
fn value_cells(
    row: &mut egui_extras::TableRow<'_, '_>,
    c: &CellCtx,
    a: &Agg,
    cpu: f32,
    gpu: Option<f32>,
    total_mem: u64,
    vram_total: u64,
    has_gpu: bool,
) {
    let cpu_t = (cpu / 40.0).clamp(0.0, 1.0).powf(0.7);
    num_cell(row, c, cpu_t, cpu >= RGB_CPU_PCT, util::pct(cpu), cpu < 0.05);
    let mem_t = a.mem as f32 / (total_mem as f32 * 0.15).max(1.0);
    let mem_rgb = a.mem as f32 >= total_mem as f32 * RGB_MEM_FRACTION || a.mem >= RGB_MEM_BYTES;
    num_cell(row, c, mem_t, mem_rgb, util::mem_mb(a.mem), false);
    let disk_t = a.disk as f32 / (50.0 * 1024.0 * 1024.0);
    num_cell(row, c, disk_t, a.disk >= RGB_DISK_BPS, util::disk_mbs(a.disk), a.disk == 0);
    if has_gpu {
        match gpu {
            Some(g) => {
                num_cell(row, c, g / 50.0, g >= RGB_GPU_PCT, util::pct(g), g < 0.05);
                let gm = a.gpu_mem.unwrap_or(0);
                let gm_t = gm as f32 / (vram_total.max(1) as f32 * 0.3);
                num_cell(row, c, gm_t, gm >= RGB_GPU_MEM_BYTES, util::mem_mb(gm), gm == 0);
            }
            None => {
                num_cell(row, c, 0.0, false, String::new(), true);
                num_cell(row, c, 0.0, false, String::new(), true);
            }
        }
    }
}

fn table(app: &mut RustTm, ui: &mut Ui, s: &Snapshot) {
    let dark = ui.visuals().dark_mode;
    let total_mem = s.mem.total.max(1);
    let vram_total = s.gpus.iter().filter_map(|g| g.vram_total).max().unwrap_or(8 << 30);
    let has_gpu = s.procs.iter().any(|p| p.gpu.is_some());
    // While paused (F6) the table shows a frozen snapshot: no easing.
    let glide = if app.procs.paused.is_some() { 1.0 } else { app.hist.glide() };
    let row_h = if app.settings.compact { 24.0 } else { 30.0 };
    // At narrow window widths the PID column goes away and Status shrinks to an icon,
    // so every value column still fits (≈ 900 px window).
    let narrow = ui.available_width() < 760.0;
    let show_pid = !narrow;
    let filler_cols = if has_gpu { 5 } else { 3 } + usize::from(show_pid) + 1;

    let gpu_total = s.gpus.iter().filter_map(|g| g.usage).fold(0.0f32, f32::max);
    let disk_total: u64 = s.disks.iter().map(|d| d.read_bps + d.write_bps).sum();

    // Header totals flow as a rainbow at >= 95 %.
    let header_rgb = s.cpu.total >= RGB_TOTAL_PCT || s.mem.percent() >= RGB_TOTAL_PCT || gpu_total >= RGB_TOTAL_PCT;
    let time = header_rgb.then(|| util::rainbow_time(ui));

    let mut clicked: Option<Sel> = None;
    let mut toggle_section: Option<ProcKind> = None;
    let mut toggle_group: Option<(ProcKind, String)> = None;
    let mut toggle_tree: Option<u32> = None;
    let mut ctx_action: Option<(Sel, Action)> = None;
    let mut new_sort: Option<SortCol> = None;
    let mut new_hover: Option<usize> = None;
    let sort = app.procs.sort;
    let asc = app.procs.asc;
    let view = app.procs.view;
    let hover_row = app.procs.hover_row;
    let scroll_to = app.procs.scroll_to.take();
    let rows = std::mem::take(&mut app.procs.rows);

    ui.scope(|ui| {
        let accent = ui.visuals().selection.bg_fill;
        let strong = ui.visuals().strong_text_color();
        let vis = ui.visuals_mut();
        vis.table.cell_margin = egui::Margin::symmetric(8, 0);
        vis.table.striped = false;
        vis.table.hovered_row_fill = Some(if dark { Color32::from_white_alpha(12) } else { Color32::from_black_alpha(10) });
        vis.table.selected_row_fill = Some(accent.gamma_multiply(if dark { 0.42 } else { 0.30 }));
        vis.table.header_stroke = Stroke::new(1.0, if dark { Color32::from_white_alpha(22) } else { Color32::from_black_alpha(22) });
        vis.table.resize_stroke = Some(Stroke::new(1.0, if dark { Color32::from_white_alpha(10) } else { Color32::from_black_alpha(12) }));
        vis.selection.stroke.color = strong;

        let mut table = TableBuilder::new(ui)
            .id_salt(if narrow { "procs_table_narrow" } else { "procs_table" })
            .striped(false)
            .resizable(true)
            .sense(Sense::click())
            .animate_scrolling(true)
            .cell_layout(Layout::left_to_right(Align::Center))
            .column(Column::remainder().at_least(if narrow { 150.0 } else { 220.0 }).clip(true));
        if show_pid {
            table = table.column(Column::initial(66.0).at_least(50.0).clip(true));
        }
        table = if narrow {
            table
                .column(Column::exact(34.0))
                .column(Column::initial(64.0).at_least(56.0))
                .column(Column::initial(92.0).at_least(80.0))
                .column(Column::initial(80.0).at_least(66.0))
        } else {
            table
                .column(Column::initial(100.0).at_least(60.0).clip(true))
                .column(Column::initial(76.0).at_least(60.0))
                .column(Column::initial(104.0).at_least(80.0))
                .column(Column::initial(90.0).at_least(70.0))
        };
        if has_gpu {
            table = if narrow {
                table.column(Column::initial(60.0).at_least(52.0)).column(Column::initial(88.0).at_least(70.0))
            } else {
                table.column(Column::initial(70.0).at_least(55.0)).column(Column::initial(100.0).at_least(70.0))
            };
        }
        if let Some(r) = scroll_to {
            table = table.scroll_to_row(r, None);
        }

        table
            .header(46.0, |mut h| {
                let mut head = |h: &mut egui_extras::TableRow,
                                col: SortCol,
                                title: &str,
                                total: Option<(String, bool)>,
                                right: bool,
                                tip: &str| {
                    h.col(|ui| {
                        let full = ui.max_rect().expand2(vec2(8.0, 0.0));
                        if let Some((_, true)) = &total {
                            util::paint_rainbow_rect(ui.painter(), full, time.unwrap_or(0.0), 0.55);
                        }
                        let active = sort == col;
                        let arrow = if active { if asc { ic::CHEVRON_UP } else { ic::CHEVRON_DOWN } } else { "" };
                        let layout = if right { Layout::top_down(Align::Max) } else { Layout::top_down(Align::Min) };
                        ui.with_layout(layout, |ui| {
                            ui.spacing_mut().item_spacing.y = 0.0;
                            ui.add_space(3.0);
                            match &total {
                                Some((t, rgb)) => {
                                    let mut rt = util::large(t).family(util::semibold()).strong();
                                    if *rgb {
                                        rt = rt.color(Color32::WHITE);
                                    }
                                    ui.add(egui::Label::new(rt).selectable(false).wrap_mode(egui::TextWrapMode::Truncate));
                                }
                                None => {
                                    ui.add_space(util::caption_size(ui) * 1.5 + 4.0);
                                }
                            }
                            let label = if arrow.is_empty() { title.to_string() } else { format!("{arrow} {title}") };
                            let mut rt = RichText::new(label).small();
                            rt = if active { rt.family(util::semibold()).strong() } else { rt.color(ui.visuals().text_color().gamma_multiply(0.8)) };
                            let r = ui.add(egui::Label::new(rt).selectable(false).sense(Sense::click()).wrap_mode(egui::TextWrapMode::Truncate));
                            if r.clicked() {
                                new_sort = Some(col);
                            }
                        });
                        let resp = ui.interact(ui.max_rect(), ui.scope_id().with(("hdr", title)), Sense::click());
                        if resp.on_hover_text(tip).clicked() {
                            new_sort = Some(col);
                        }
                    });
                };
                let sort_hint = " Click to sort by this column, click again to reverse.";
                head(&mut h, SortCol::Name, "Name", None, false, &format!("The app or process name (the program's own description, else its .exe name).{sort_hint}"));
                if show_pid {
                    head(&mut h, SortCol::Pid, "PID", None, true, &format!("Process ID: the number Windows gives each running process. It's unique while the process runs and can be reused later.{sort_hint}"));
                }
                head(
                    &mut h,
                    SortCol::Status,
                    if narrow { "" } else { "Status" },
                    None,
                    false,
                    &format!("Efficiency = the process is in efficiency mode (low priority, power-saving cores). Suspended = you froze it; it gets no CPU until resumed.{sort_hint}"),
                );
                head(
                    &mut h,
                    SortCol::Cpu,
                    "CPU",
                    Some((format!("{:.0}%", s.cpu.total), s.cpu.total >= RGB_TOTAL_PCT)),
                    true,
                    &format!("Share of the whole processor (all cores together) the process used during the last update. The big number is the total CPU use.{sort_hint}"),
                );
                head(
                    &mut h,
                    SortCol::Mem,
                    "Memory",
                    Some((format!("{:.0}%", s.mem.percent()), s.mem.percent() >= RGB_TOTAL_PCT)),
                    true,
                    &format!("Physical memory (RAM) the process is using right now — its working set. The big number is how much of your RAM is in use in total.{sort_hint}"),
                );
                head(
                    &mut h,
                    SortCol::Disk,
                    "Disk",
                    Some((util::disk_mbs(disk_total), false)),
                    true,
                    &format!("How much the process reads from and writes to disk per second (files, page file). The big number is the total of all disks.{sort_hint}"),
                );
                if has_gpu {
                    head(
                        &mut h,
                        SortCol::Gpu,
                        "GPU",
                        Some((format!("{gpu_total:.0}%"), gpu_total >= RGB_TOTAL_PCT)),
                        true,
                        &format!("How busy the graphics card is because of this process (its busiest GPU engine, like Task Manager). The big number is the GPU's total load.{sort_hint}"),
                    );
                    head(
                        &mut h,
                        SortCol::GpuMem,
                        if narrow { "VRAM" } else { "GPU memory" },
                        None,
                        true,
                        &format!("Graphics memory (VRAM) the process is using: textures, frame buffers, video.{sort_hint}"),
                    );
                }
            })
            .body(|body| {
                body.rows(row_h, rows.len(), |mut row| {
                    let ri = row.index();
                    let r = &rows[ri];
                    let this_sel = row_sel(r, s);
                    let selected = this_sel.is_some() && app.procs.sel == this_sel;
                    row.set_selected(selected);
                    let c = CellCtx { dark, hovered: hover_row == Some(ri), selected };

                    match r {
                        Row::Section { kind, count } => {
                            let open = !app.procs.collapsed_sections.contains(kind);
                            row.col(|ui| {
                                ui.spacing_mut().item_spacing.x = 4.0;
                                if arrow(ui, open) {
                                    toggle_section = Some(*kind);
                                }
                                ui.add(egui::Label::new(util::strong(kind.label())).selectable(false));
                                ui.add(egui::Label::new(RichText::new(format!("({count})")).weak()).selectable(false));
                            });
                            for _ in 0..filler_cols {
                                row.col(|_| {});
                            }
                            if row.response().clicked() {
                                toggle_section = Some(*kind);
                            }
                        }
                        Row::Group { kind, key, main, count, agg, prev_cpu, prev_gpu, open } => {
                            let p = &s.procs[*main];
                            let (_, name_resp) = row.col(|ui| {
                                ui.spacing_mut().item_spacing.x = 6.0;
                                if selected {
                                    sel_bar(ui);
                                }
                                ui.add_space(14.0);
                                if arrow(ui, *open) {
                                    toggle_group = Some((*kind, key.clone()));
                                }
                                app.icons.show(ui, p.exe.as_deref(), 16.0);
                                ui.add(egui::Label::new(RichText::new(&p.display)).selectable(false).truncate());
                                ui.add(egui::Label::new(RichText::new(format!("({count})")).weak()).selectable(false));
                            });
                            name_resp.on_hover_text(format!(
                                "{}\n{}\n{count} processes — click the arrow (or double-click) to see them all.",
                                p.name,
                                p.exe.as_ref().map(|e| e.display().to_string()).unwrap_or_default()
                            ));
                            if show_pid {
                                row.col(|ui| {
                                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                        ui.add(egui::Label::new(RichText::new(p.pid.to_string()).weak()).selectable(false))
                                    });
                                });
                            }
                            row.col(|ui| status_cell(ui, s, app, Some((kind, key)), None, narrow));
                            let cpu = util::lerp(*prev_cpu, agg.cpu, glide);
                            let gpu = agg.gpu.map(|g| util::lerp(*prev_gpu, g, glide));
                            value_cells(&mut row, &c, agg, cpu, gpu, total_mem, vram_total, has_gpu);
                        }
                        Row::Proc { idx, depth, children, open } => {
                            let p = &s.procs[*idx];
                            let suspended = app.procs.suspended.contains(&p.pid);
                            let (_, name_resp) = row.col(|ui| {
                                ui.spacing_mut().item_spacing.x = 6.0;
                                if selected {
                                    sel_bar(ui);
                                }
                                ui.add_space(*depth as f32 * 16.0 - if *depth > 0 { 2.0 } else { 0.0 });
                                if *children {
                                    if arrow(ui, *open) {
                                        toggle_tree = Some(p.pid);
                                    }
                                } else {
                                    ui.add_space(16.0);
                                }
                                app.icons.show(ui, p.exe.as_deref(), 16.0);
                                let mut t = RichText::new(&p.display);
                                if suspended {
                                    t = t.italics().weak();
                                }
                                ui.add(egui::Label::new(t).selectable(false).truncate());
                                if let Some(title) = &p.window_title
                                    && title != &p.display
                                {
                                    ui.add(egui::Label::new(RichText::new(format!("— {title}")).weak()).selectable(false).truncate());
                                } else if view != View::ByType && !p.display.eq_ignore_ascii_case(&p.name) {
                                    ui.add(egui::Label::new(RichText::new(&p.name).weak().small()).selectable(false).truncate());
                                }
                            });
                            name_resp.on_hover_text(format!(
                                "{}\n{}\nPID {}",
                                p.name,
                                p.exe.as_ref().map(|e| e.display().to_string()).unwrap_or_else(|| "(path not available)".into()),
                                p.pid
                            ));
                            if show_pid {
                                row.col(|ui| {
                                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                        ui.add(egui::Label::new(RichText::new(p.pid.to_string()).weak()).selectable(false))
                                    });
                                });
                            }
                            row.col(|ui| status_cell(ui, s, app, None, Some(p), narrow));
                            let pv = app.prev.get(&p.pid).copied().unwrap_or(PrevVals { cpu: p.cpu, gpu: p.gpu.unwrap_or(0.0) });
                            let a = Agg::of([p]);
                            let cpu = util::lerp(pv.cpu, p.cpu, glide);
                            let gpu = p.gpu.map(|g| util::lerp(pv.gpu, g, glide));
                            value_cells(&mut row, &c, &a, cpu, gpu, total_mem, vram_total, has_gpu);
                        }
                    }

                    let resp = row.response();
                    if resp.hovered() {
                        new_hover = Some(ri);
                    }
                    if let Some(sel) = this_sel {
                        if resp.clicked() || resp.secondary_clicked() {
                            clicked = Some(sel.clone());
                        }
                        if resp.double_clicked() {
                            match &sel {
                                Sel::Pid(pid) => ctx_action = Some((Sel::Pid(*pid), Action::Properties)),
                                Sel::Group(k, key) => toggle_group = Some((*k, key.clone())),
                            }
                        }
                        let sus = matches!(&sel, Sel::Pid(p) if app.procs.suspended.contains(p));
                        resp.context_menu(|ui| {
                            util::menu_style(ui);
                            let (p, sub) = match r {
                                Row::Group { main, count, .. } => (&s.procs[*main], format!("{count} processes")),
                                Row::Proc { idx, .. } => (&s.procs[*idx], format!("PID {}", s.procs[*idx].pid)),
                                Row::Section { .. } => return,
                            };
                            util::menu_head(ui, &p.display, &sub, |ui| app.icons.show(ui, p.exe.as_deref(), 22.0));
                            if let Some(a) = context_menu(ui, &sel, sus) {
                                ctx_action = Some((sel.clone(), a));
                                ui.close();
                            }
                        });
                    }
                });
            });
    });
    app.procs.rows = rows;
    app.procs.hover_row = new_hover;

    if let Some(c) = new_sort {
        if app.procs.sort == c {
            app.procs.asc = !app.procs.asc;
        } else {
            app.procs.sort = c;
            app.procs.asc = matches!(c, SortCol::Name | SortCol::Pid | SortCol::Status);
        }
    }
    let mut changed = false;
    if let Some(k) = toggle_section {
        if !app.procs.collapsed_sections.remove(&k) {
            app.procs.collapsed_sections.insert(k);
        }
        changed = true;
    }
    if let Some(g) = toggle_group {
        if !app.procs.expanded_groups.remove(&g) {
            app.procs.expanded_groups.insert(g);
        }
        changed = true;
    }
    if let Some(p) = toggle_tree {
        if !app.procs.collapsed_tree.remove(&p) {
            app.procs.collapsed_tree.insert(p);
        }
        changed = true;
    }
    if changed {
        app.procs.expand_ver += 1;
    }
    if changed || new_sort.is_some() || clicked.is_some() || ctx_action.is_some() {
        ui.ctx().request_repaint();
    }
    if let Some(c) = clicked {
        app.procs.sel = Some(c);
    }
    if let Some((sel, a)) = ctx_action {
        app.procs.sel = Some(sel);
        run_action(app, s, a);
    }
}

/// Accent pill at the left edge of the selected row.
fn sel_bar(ui: &Ui) {
    let r = ui.max_rect();
    let bar = Rect::from_center_size(pos2(r.left() - 5.0, r.center().y), vec2(3.0, (r.height() * 0.55).max(10.0)));
    ui.painter().rect_filled(bar, 2.0, ui.visuals().selection.bg_fill);
}

fn status_cell(ui: &mut Ui, s: &Snapshot, app: &RustTm, group: Option<(&ProcKind, &String)>, p: Option<&ProcInfo>, narrow: bool) {
    let (sus, eco) = match (group, p) {
        (Some((k, key)), _) => {
            let mut sus = false;
            let mut eco = false;
            for p in s.procs.iter().filter(|p| p.section == *k && &p.group == key) {
                sus |= app.procs.suspended.contains(&p.pid);
                eco |= p.eco;
            }
            (sus, eco)
        }
        (None, Some(p)) => (app.procs.suspended.contains(&p.pid), p.eco),
        _ => (false, false),
    };
    let badge = |ui: &mut Ui, icon: &str, text: &str, color: Color32, tip: &str| {
        let t = if narrow { RichText::new(icon).family(util::icons()) } else { RichText::new(util::itext(icon, text)).small() };
        ui.add(egui::Label::new(t.color(color)).selectable(false).sense(Sense::hover())).on_hover_text(tip);
    };
    if sus {
        badge(ui, ic::PAUSE, "Suspended", Color32::from_rgb(230, 170, 60), SUSPEND_TIP);
    } else if eco {
        badge(ui, ic::LEAF, "Efficiency", Color32::from_rgb(90, 190, 110), EFFICIENCY_TIP);
    }
}

#[derive(Clone, Copy)]
pub enum Action {
    End,
    EndTree,
    Suspend,
    Resume,
    Efficiency(bool),
    Priority(Priority),
    Affinity,
    OpenLocation,
    SearchOnline,
    Properties,
    CopyPath,
    Gaming,
}

fn menu_item(ui: &mut Ui, icon: &str, text: &str, tip: &str) -> bool {
    util::menu_item(ui, true, icon, text, matches!(icon, ic::CLOSE | ic::TREE), tip)
}

fn context_menu(ui: &mut Ui, sel: &Sel, suspended: bool) -> Option<Action> {
    let mut a = None;
    let group = matches!(sel, Sel::Group(..));
    if menu_item(ui, ic::CLOSE, if group { "End task (all processes)" } else { "End task" }, END_TASK_TIP) {
        a = Some(Action::End);
    }
    if !group {
        if menu_item(ui, ic::TREE, "End process tree", END_TREE_TIP) {
            a = Some(Action::EndTree);
        }
        if suspended {
            if menu_item(ui, ic::PLAY, "Resume", RESUME_TIP) {
                a = Some(Action::Resume);
            }
        } else if menu_item(ui, ic::PAUSE, "Suspend", SUSPEND_TIP) {
            a = Some(Action::Suspend);
        }
    }
    if menu_item(ui, ic::LEAF, "Efficiency mode on", EFFICIENCY_TIP) {
        a = Some(Action::Efficiency(true));
    }
    if menu_item(ui, ic::SPEED, "Efficiency mode off", "Back to normal: normal priority and full-speed cores.") {
        a = Some(Action::Efficiency(false));
    }
    if !group {
        ui.menu_button(util::menu_text(ui, ic::UP, "Set priority", false), |ui| {
            ui.spacing_mut().button_padding = vec2(10.0, 6.0);
            for p in Priority::ALL {
                if ui.button(p.label()).on_hover_text(priority_tip(p)).clicked() {
                    a = Some(Action::Priority(p));
                }
            }
        })
        .response
        .on_hover_text("CPU priority: who gets the processor first when it's busy.");
        if menu_item(ui, ic::CHIP, "Set affinity…", AFFINITY_TIP) {
            a = Some(Action::Affinity);
        }
    }
    ui.separator();
    if menu_item(ui, ic::GAMING, "Start Gaming Mode for this", GAMING_TIP) {
        a = Some(Action::Gaming);
    }
    ui.separator();
    if menu_item(ui, ic::FOLDER, "Open file location", LOCATION_TIP) {
        a = Some(Action::OpenLocation);
    }
    if menu_item(ui, ic::COPY, "Copy path", COPY_PATH_TIP) {
        a = Some(Action::CopyPath);
    }
    if menu_item(ui, ic::WORLD, "Search online", SEARCH_TIP) {
        a = Some(Action::SearchOnline);
    }
    if menu_item(ui, ic::LIST, "Properties", PROPERTIES_TIP) {
        a = Some(Action::Properties);
    }
    a
}

/// (display name, pids, main pid) of the selection.
fn sel_pids(app: &RustTm, s: &Snapshot) -> (String, Vec<u32>, Option<u32>) {
    match &app.procs.sel {
        Some(Sel::Pid(pid)) => {
            let name = s.procs.iter().find(|p| p.pid == *pid).map(|p| p.name.clone()).unwrap_or_default();
            (name, vec![*pid], Some(*pid))
        }
        Some(Sel::Group(kind, key)) => {
            let members: Vec<usize> =
                (0..s.procs.len()).filter(|&i| s.procs[i].section == *kind && &s.procs[i].group == key).collect();
            if members.is_empty() {
                return (String::new(), Vec::new(), None);
            }
            let main = main_of(s, &members);
            let pids = members.iter().map(|&i| s.procs[i].pid).collect();
            (s.procs[main].display.clone(), pids, Some(s.procs[main].pid))
        }
        None => (String::new(), Vec::new(), None),
    }
}

fn run_action(app: &mut RustTm, s: &Snapshot, a: Action) {
    let (name, pids, main) = sel_pids(app, s);
    let Some(first) = main else { return };
    if pids.is_empty() {
        return;
    }
    let protected = pids.iter().any(|&pid| {
        let n = s.procs.iter().find(|p| p.pid == pid).map(|p| p.name.as_str()).unwrap_or("");
        proc_ops::is_protected(pid, n)
    });
    if protected && matches!(a, Action::End | Action::EndTree | Action::Suspend) {
        app.toast(format!("{name} is a critical system process and is protected."), true);
        return;
    }
    let exe = s.procs.iter().find(|p| p.pid == first).and_then(|p| p.exe.clone());
    match a {
        Action::End => {
            if pids.len() > 1 {
                app.procs.confirm = Some(Confirm::Group { name, pids });
            } else if app.settings.confirm_end_task {
                app.procs.confirm = Some(Confirm::Single { name, pid: first });
            } else {
                kill_all(app, name, pids);
            }
        }
        Action::EndTree => {
            let mut all = descendants(s, first);
            all.retain(|&pid| {
                let n = s.procs.iter().find(|p| p.pid == pid).map(|p| p.name.as_str()).unwrap_or("");
                !proc_ops::is_protected(pid, n)
            });
            app.procs.confirm = Some(Confirm::Tree { name, pids: all });
        }
        Action::Suspend => match proc_ops::suspend(first) {
            Ok(()) => {
                app.procs.suspended.insert(first);
                app.procs.rows_key = None;
                app.toast(format!("Suspended {name}"), false);
            }
            Err(e) => app.toast(e, true),
        },
        Action::Resume => match proc_ops::resume(first) {
            Ok(()) => {
                app.procs.suspended.remove(&first);
                app.procs.rows_key = None;
                app.toast(format!("Resumed {name}"), false);
            }
            Err(e) => app.toast(e, true),
        },
        Action::Efficiency(on) => {
            let mut err = None;
            for &pid in &pids {
                if let Err(e) = proc_ops::set_efficiency(pid, on) {
                    err = Some(e);
                }
            }
            app.procs.info = None;
            match err {
                Some(e) => app.toast(e, true),
                None => app.toast(format!("Efficiency mode {} for {name}", if on { "on" } else { "off" }), false),
            }
        }
        Action::Priority(p) => {
            match proc_ops::set_priority(first, p) {
                Ok(()) => app.toast(format!("{name} priority → {}", p.label()), false),
                Err(e) => app.toast(e, true),
            }
            app.procs.info = None;
        }
        Action::Affinity => match proc_ops::get_affinity(first) {
            Some((mask, system)) => app.procs.affinity = Some(Affinity { pid: first, name, mask, system }),
            None => app.toast(format!("Can't read the affinity of {name} (try running as administrator)."), true),
        },
        Action::OpenLocation => match exe {
            Some(e) => winutil::open_file_location(&e),
            None => app.toast("Path not available for this process (try running as administrator).", true),
        },
        Action::CopyPath => {
            if let Some(e) = exe {
                app.ctx_copy(e.display().to_string());
            }
        }
        Action::SearchOnline => {
            let term = s.procs.iter().find(|p| p.pid == first).map(|p| p.name.clone()).unwrap_or(name);
            winutil::search_online(&term)
        }
        Action::Properties => app.procs.properties = Some(first),
        Action::Gaming => {
            app.gaming.activate(first, s, &app.settings.gaming);
            app.page = Page::Gaming;
        }
    }
}

fn kill_all(app: &RustTm, name: String, pids: Vec<u32>) {
    app.spawn_action(move || {
        let mut errs = Vec::new();
        let mut ok = 0;
        for pid in &pids {
            match proc_ops::kill(*pid) {
                Ok(()) => ok += 1,
                Err(e) => errs.push(e),
            }
        }
        if errs.is_empty() {
            Ok(if ok == 1 { format!("Ended {name}") } else { format!("Ended {ok} processes ({name})") })
        } else {
            Err(format!("Ended {ok}/{}: {}", pids.len(), errs[0]))
        }
    });
}

impl RustTm {
    fn ctx_copy(&mut self, text: String) {
        self.ctx.copy_text(text);
        self.toast("Path copied", false);
    }
}

/// Confirmation, properties and affinity windows (drawn on top of everything).
pub fn dialogs(app: &mut RustTm, ctx: &egui::Context) {
    if let Some(c) = &app.procs.confirm {
        let (title, body, name, pids) = match c {
            Confirm::Group { name, pids } => (
                "End all processes of this app?",
                format!("This ends {name} and all {} of its processes. Unsaved data will be lost.", pids.len()),
                name.clone(),
                pids.clone(),
            ),
            Confirm::Tree { name, pids } => (
                "End process tree?",
                format!("This ends {name} and {} child processes. Unsaved data will be lost.", pids.len().saturating_sub(1)),
                name.clone(),
                pids.clone(),
            ),
            Confirm::Single { name, pid } => (
                "End task?",
                format!("End {name} (PID {pid})? Unsaved data will be lost."),
                name.clone(),
                vec![*pid],
            ),
        };
        let mut close = false;
        let mut go = false;
        egui::Modal::new(egui::Id::unique("confirm_end")).show(ctx, |ui| {
            ui.set_max_width(420.0);
            ui.label(util::subtitle(title));
            ui.add_space(6.0);
            ui.label(body);
            ui.add_space(12.0);
            ui.horizontal(|ui| {
                let end = egui::Button::new(RichText::new("End").color(Color32::WHITE).strong())
                    .fill(Color32::from_rgb(196, 43, 28))
                    .min_size(vec2(80.0, 28.0));
                if ui.add(end).on_hover_text("End it now (Enter).").clicked() || ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                    go = true;
                }
                if ui.add(egui::Button::new("Cancel").min_size(vec2(80.0, 28.0))).on_hover_text("Keep it running (Esc).").clicked()
                    || ui.input(|i| i.key_pressed(egui::Key::Escape))
                {
                    close = true;
                }
            });
        });
        if go {
            kill_all(app, name, pids);
            close = true;
        }
        if close {
            app.procs.confirm = None;
        }
    }

    if let Some(aff) = &mut app.procs.affinity {
        let mut open = true;
        let mut apply = false;
        egui::Window::new(format!("Processor affinity — {}", aff.name))
            .open(&mut open)
            .collapsible(false)
            .resizable(false)
            .pivot(egui::Align2::CENTER_CENTER)
            .default_pos(ctx.content_rect().center())
            .show(ctx, |ui| {
                ui.horizontal(|ui| {
                    ui.label("Which processors may this process run on?");
                    util::info_icon(ui, AFFINITY_TIP);
                });
                ui.label(RichText::new("Each CPU is one logical processor (a core or a hyper-thread). The change lasts until the process exits.").small().weak());
                ui.add_space(6.0);
                let n = (usize::BITS - aff.system.leading_zeros()) as usize;
                ui.horizontal(|ui| {
                    if ui.small_button("All").on_hover_text("Allow every processor (the normal setting).").clicked() {
                        aff.mask = aff.system;
                    }
                    if ui.small_button("None").on_hover_text("Untick everything, then pick the ones you want.").clicked() {
                        aff.mask = 0;
                    }
                });
                egui::Grid::new("aff_grid").num_columns(4).spacing([16.0, 4.0]).show(ui, |ui| {
                    for i in 0..n {
                        let bit = 1usize << i;
                        if aff.system & bit == 0 {
                            continue;
                        }
                        let mut on = aff.mask & bit != 0;
                        if widgets::checkbox(ui, &mut on, &format!("CPU {i}")).changed() {
                            if on {
                                aff.mask |= bit;
                            } else {
                                aff.mask &= !bit;
                            }
                        }
                        if i % 4 == 3 {
                            ui.end_row();
                        }
                    }
                });
                ui.add_space(8.0);
                ui.horizontal(|ui| {
                    if ui
                        .add_enabled(aff.mask != 0, egui::Button::new("Apply"))
                        .on_hover_text("Restrict the process to the ticked processors.")
                        .on_disabled_hover_text("Tick at least one processor.")
                        .clicked()
                    {
                        apply = true;
                    }
                });
            });
        if apply {
            let (pid, mask, name) = (aff.pid, aff.mask, aff.name.clone());
            match proc_ops::set_affinity(pid, mask) {
                Ok(()) => app.toast(format!("Affinity set for {name} ({} processors)", mask.count_ones()), false),
                Err(e) => app.toast(e, true),
            }
            open = false;
        }
        if !open || util::esc_closes(ctx) {
            app.procs.affinity = None;
        }
    }

    if let Some(pid) = app.procs.properties {
        let Some(s) = app.snap.clone() else { return };
        let mut open = true;
        let p = s.procs.iter().find(|p| p.pid == pid).cloned();
        let title = p.as_ref().map(|p| format!("Properties — {}", p.display)).unwrap_or_else(|| "Properties".into());
        // The command line isn't part of the snapshot (it's big); read it once here.
        if app.procs.props_cmd.as_ref().map(|c| c.0) != Some(pid) {
            app.procs.props_cmd = Some((pid, crate::collector::command_line(pid)));
        }
        let cmd = app.procs.props_cmd.as_ref().and_then(|c| c.1.clone());
        let icons = &mut app.icons;
        let suspended = app.procs.suspended.contains(&pid);
        let win = egui::Window::new(title)
            .id(egui::Id::unique("proc_properties"))
            .open(&mut open)
            .collapsible(false)
            .resizable(true)
            .default_width(540.0)
            .pivot(egui::Align2::CENTER_CENTER)
            .default_pos(ctx.content_rect().center());
        win.show(ctx, |ui| {
            let Some(p) = p else {
                ui.label("This process has exited.");
                return;
            };
            ui.horizontal(|ui| {
                icons.show(ui, p.exe.as_deref(), 24.0);
                ui.vertical(|ui| {
                    ui.label(util::subtitle(&p.display));
                    ui.label(RichText::new(&p.name).weak());
                });
            });
            ui.add_space(6.0);
            let parent = p.parent.and_then(|pp| s.procs.iter().find(|x| x.pid == pp)).map(|x| format!("{} ({})", x.display, x.pid));
            egui::Grid::new("props").num_columns(2).striped(true).spacing([16.0, 6.0]).show(ui, |ui| {
                let mut row = |k: &str, v: String| {
                    ui.label(util::strong(k));
                    ui.add(egui::Label::new(v).wrap());
                    ui.end_row();
                };
                row("PID", p.pid.to_string());
                row("Parent", parent.unwrap_or_else(|| p.parent.map(|x| x.to_string()).unwrap_or("—".into())));
                row("Type", p.kind.label().trim_end_matches('s').to_string());
                if p.section != p.kind {
                    row("Shown under", p.section.label().to_string());
                }
                if let Some(t) = &p.window_title {
                    row("Window", t.clone());
                }
                row("Status", if suspended { "Suspended".into() } else if p.eco { "Efficiency mode".into() } else { "Running".into() });
                row("Path", p.exe.as_ref().map(|e| e.display().to_string()).unwrap_or("Access denied / not available".into()));
                row("Command line", cmd.unwrap_or_else(|| "— (not available; try running as administrator)".into()));
                row("User", p.user.as_deref().unwrap_or("—").to_string());
                row("CPU", util::pct(p.cpu));
                row("Memory", util::mem_mb(p.mem));
                row("Disk", format!("Read {}  ·  Write {}", util::rate(p.disk_read_bps), util::rate(p.disk_write_bps)));
                if let Some(g) = p.gpu {
                    row("GPU", format!("{}  ·  {}", util::pct(g), util::mem_mb(p.gpu_mem.unwrap_or(0))));
                }
                if let Some(pr) = proc_ops::get_priority(pid) {
                    row("Priority", pr.label().into());
                }
                if let Some((m, sys)) = proc_ops::get_affinity(pid) {
                    row("Affinity", if m == sys { "All processors".into() } else { format!("{} processors", m.count_ones()) });
                }
                if p.start_time > 0 {
                    row("Running for", util::duration(unix_now().saturating_sub(p.start_time)));
                }
            });
            ui.add_space(8.0);
            ui.horizontal(|ui| {
                if let Some(e) = &p.exe
                    && ui.button(util::itext(ic::FOLDER, "Open file location")).on_hover_text(LOCATION_TIP).clicked()
                {
                    winutil::open_file_location(e);
                }
                if ui.button(util::itext(ic::WORLD, "Search online")).on_hover_text(SEARCH_TIP).clicked() {
                    winutil::search_online(&p.name);
                }
            });
        });
        if !open || util::esc_closes(ctx) {
            app.procs.properties = None;
            app.procs.props_cmd = None;
        }
    }
}

fn unix_now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}
