//! 7-day usage history.
//!
//! The collector thread feeds every snapshot into a [`Recorder`]. Once per
//! minute it writes one line with machine averages/peaks and the top apps of
//! that minute to `%APPDATA%\RustTM\history\YYYY-MM-DD.tsv` (UTC date) and
//! appends it to the shared in-memory [`Store`] the Performance page reads.
//! Files older than 7 days are deleted. Existing files are loaded on a
//! background thread at startup.
//!
//! Both the main window and the background companion record history. Only one
//! process writes the files at a time: whoever holds the named mutex
//! `Local\RustTM.HistoryWriter`. The other keeps its in-memory store up to date
//! (so the Usage history page stays live) and takes over writing as soon as the
//! holder exits.

use std::collections::{HashMap, VecDeque};
use std::io::Write;
use std::path::PathBuf;
use std::sync::{Arc, RwLock};

use crate::model::Snapshot;

pub const KEEP_DAYS: i64 = 7;
const KEEP_SECS: i64 = KEEP_DAYS * 86_400;

#[derive(Clone, Debug, Default)]
pub struct AppMinute {
    /// Stable key: lower-case exe path (or name). Interned: every minute of the same app
    /// shares one allocation (7 days of minutes would otherwise hold ~10k copies).
    pub key: Arc<str>,
    pub name: Arc<str>,
    pub exe: Arc<str>,
    /// Average CPU over the minute, % of the whole machine.
    pub cpu: f32,
    pub mem_avg: u64,
    pub mem_max: u64,
    pub gpu: f32,
    /// Bytes read + written during the minute.
    pub disk: u64,
}

#[derive(Clone, Debug, Default)]
pub struct Minute {
    /// Unix seconds at the start of the minute (UTC).
    pub t: i64,
    pub cpu_avg: f32,
    pub cpu_max: f32,
    pub mem_avg: f32,
    pub mem_max: f32,
    pub gpu_avg: f32,
    pub gpu_max: f32,
    pub disk: u64,
    pub net_rx: u64,
    pub net_tx: u64,
    pub apps: Vec<AppMinute>,
}

#[derive(Default)]
pub struct Store {
    pub minutes: VecDeque<Minute>,
    /// Files from previous runs have been read. They are read lazily: call [`ensure_loaded`]
    /// when the history is first shown (saves the main window ~10–25 MB until then).
    pub loaded: bool,
    /// Bumped on every change, so the UI can cache aggregations.
    pub version: u64,
    pub logical_cpus: usize,
    load_started: std::sync::atomic::AtomicBool,
}

/// Start reading the saved days in the background if that hasn't happened yet.
/// Cheap to call every frame; `Store::loaded` turns true when done.
pub fn ensure_loaded(store: &SharedStore) {
    use std::sync::atomic::Ordering;
    let Ok(st) = store.read() else { return };
    if st.loaded || st.load_started.swap(true, Ordering::Relaxed) {
        return;
    }
    drop(st);
    match dir() {
        Some(d) => {
            let st = store.clone();
            let _ = std::thread::Builder::new().name("history-load".into()).spawn(move || load(d, st));
        }
        None => {
            if let Ok(mut s) = store.write() {
                s.loaded = true;
            }
        }
    }
}

/// Shares one `Arc<str>` per distinct string.
#[derive(Default)]
struct Interner(std::collections::HashSet<Arc<str>>);

impl Interner {
    fn get(&mut self, s: &str) -> Arc<str> {
        if let Some(a) = self.0.get(s) {
            return a.clone();
        }
        let a: Arc<str> = Arc::from(s);
        self.0.insert(a.clone());
        a
    }
}

impl Store {
    /// Minutes with `from <= t < to`.
    pub fn range(&self, from: i64, to: i64) -> impl Iterator<Item = &Minute> {
        let a = self.minutes.partition_point(|m| m.t < from);
        let b = self.minutes.partition_point(|m| m.t < to);
        self.minutes.range(a..b.max(a))
    }
}

pub type SharedStore = Arc<RwLock<Store>>;

#[derive(Default)]
struct AppAcc {
    name: String,
    exe: String,
    named_by_app: bool,
    cpu_s: f64,
    mem_s: f64,
    mem_max: u64,
    gpu_s: f64,
    disk: f64,
}

#[derive(Default)]
struct Acc {
    secs: f64,
    cpu_s: f64,
    cpu_max: f32,
    mem_s: f64,
    mem_max: f32,
    gpu_s: f64,
    gpu_max: f32,
    disk: f64,
    rx: f64,
    tx: f64,
    apps: HashMap<String, AppAcc>,
}

pub struct Recorder {
    /// `None` for the companion's light recorder (writes files, keeps no 7-day copy in RAM).
    store: Option<SharedStore>,
    dir: Option<PathBuf>,
    minute: i64,
    acc: Acc,
    lock: WriterLock,
    names: Interner,
}

/// Machine-wide sample for [`Recorder::feed_machine`].
#[derive(Clone, Copy, Debug, Default)]
pub struct MachineSample {
    /// Seconds this sample covers.
    pub dt: f32,
    pub cpu: f32,
    pub mem: f32,
    pub gpu: f32,
    /// Bytes read + written / received / sent during `dt`.
    pub disk_bytes: f64,
    pub rx_bytes: f64,
    pub tx_bytes: f64,
}

/// One app's average over a span, for [`Recorder::feed_apps`].
#[derive(Clone, Debug, Default)]
pub struct AppSample {
    /// Group key (lower-case exe path or `name:<exe name>`), same as the Processes page.
    pub key: String,
    pub name: String,
    pub exe: String,
    /// Owns a real app window (its name wins over helper processes' names).
    pub is_app: bool,
    /// % of the whole machine.
    pub cpu: f32,
    pub mem: u64,
    pub gpu: f32,
    pub disk_bps: f64,
}

/// Cross-process "who writes the history files" lock (named mutex, owned by one thread).
struct WriterLock {
    handle: Option<windows::Win32::Foundation::HANDLE>,
    owned: bool,
}

impl WriterLock {
    fn new() -> Self {
        use windows::Win32::System::Threading::CreateMutexW;
        let handle = unsafe { CreateMutexW(None, false, windows::core::w!("Local\\RustTM.HistoryWriter")) }.ok();
        Self { handle, owned: false }
    }

    /// True if this thread may write. Tries to take the lock (without waiting) until it gets it;
    /// an abandoned lock (the previous writer crashed or exited) counts as acquired.
    fn try_own(&mut self) -> bool {
        use windows::Win32::Foundation::{WAIT_ABANDONED, WAIT_OBJECT_0};
        use windows::Win32::System::Threading::WaitForSingleObject;
        if self.owned {
            return true;
        }
        let Some(h) = self.handle else { return true }; // no mutex support: just write
        let r = unsafe { WaitForSingleObject(h, 0) };
        self.owned = r == WAIT_OBJECT_0 || r == WAIT_ABANDONED;
        self.owned
    }
}

impl Drop for WriterLock {
    fn drop(&mut self) {
        use windows::Win32::Foundation::CloseHandle;
        use windows::Win32::System::Threading::ReleaseMutex;
        if let Some(h) = self.handle {
            unsafe {
                if self.owned {
                    let _ = ReleaseMutex(h);
                }
                let _ = CloseHandle(h);
            }
        }
    }
}

// The handle is only used from the thread that feeds the recorder.
unsafe impl Send for WriterLock {}

fn dir() -> Option<PathBuf> {
    std::env::var("APPDATA").ok().map(|a| PathBuf::from(a).join("RustTM").join("history"))
}

pub fn unix_now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

/// (year, month, day) of a day count since 1970-01-01 (Howard Hinnant's algorithm).
pub fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (if m <= 2 { y + 1 } else { y }, m, d)
}

fn days_from_civil(y: i64, m: u32, d: u32) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y.rem_euclid(400);
    let m = m as i64;
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + d as i64 - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

fn file_name(t: i64) -> String {
    let (y, m, d) = civil_from_days(t.div_euclid(86_400));
    format!("{y:04}-{m:02}-{d:02}.tsv")
}

fn day_of_file(name: &str) -> Option<i64> {
    let stem = name.strip_suffix(".tsv")?;
    let mut it = stem.split('-');
    let y = it.next()?.parse().ok()?;
    let m = it.next()?.parse().ok()?;
    let d = it.next()?.parse().ok()?;
    Some(days_from_civil(y, m, d))
}

fn clean(s: &str) -> String {
    s.chars().map(|c| if matches!(c, '\t' | '|' | '\n' | '\r') { ' ' } else { c }).collect()
}

fn to_line(m: &Minute) -> String {
    let mut s = format!(
        "{}\t{:.1}\t{:.1}\t{:.1}\t{:.1}\t{:.1}\t{:.1}\t{}\t{}\t{}",
        m.t, m.cpu_avg, m.cpu_max, m.mem_avg, m.mem_max, m.gpu_avg, m.gpu_max, m.disk, m.net_rx, m.net_tx
    );
    for a in &m.apps {
        s.push_str(&format!(
            "\t{}|{}|{}|{:.2}|{}|{}|{:.2}|{}",
            clean(&a.key),
            clean(&a.name),
            clean(&a.exe),
            a.cpu,
            a.mem_avg,
            a.mem_max,
            a.gpu,
            a.disk
        ));
    }
    s.push('\n');
    s
}

/// Windows only counts everything a program reads and writes: files that come from memory,
/// network traffic and messages between programs too. All apps together can't have moved more
/// than the drives did, so anything above that is taken off, from each in proportion.
fn fit_to_drives(apps: &mut [AppMinute], drives: u64) {
    let all: f64 = apps.iter().map(|a| a.disk as f64).sum();
    if all > drives as f64 {
        let k = drives as f64 / all;
        apps.iter_mut().for_each(|a| a.disk = (a.disk as f64 * k) as u64);
    }
}

/// Tells whether what a program is said to have read and written since the last look really is
/// from that time. The first number for a program is everything since it was started, which may
/// have been days ago.
#[derive(Default)]
pub struct IoGuard {
    /// Process id and when it started (ids are used again).
    seen: HashMap<u32, u64>,
    /// When we last looked (Unix seconds).
    last: u64,
}

impl IoGuard {
    pub fn counts(&mut self, pid: u32, started: u64) -> bool {
        // One that was started since then did all of it since then.
        self.seen.insert(pid, started) == Some(started) || (self.last > 0 && started >= self.last)
    }

    /// After every look, with the time it began and what is still running.
    pub fn done(&mut self, began: u64, alive: impl Fn(u32) -> bool) {
        self.last = began;
        self.seen.retain(|p, _| alive(*p));
    }
}

fn parse_line(line: &str, names: &mut Interner) -> Option<Minute> {
    let mut f = line.trim_end().split('\t');
    let mut num = || f.next().and_then(|x| x.parse::<f64>().ok());
    let mut m = Minute {
        t: num()? as i64,
        cpu_avg: num()? as f32,
        cpu_max: num()? as f32,
        mem_avg: num()? as f32,
        mem_max: num()? as f32,
        gpu_avg: num()? as f32,
        gpu_max: num()? as f32,
        disk: num()? as u64,
        net_rx: num()? as u64,
        net_tx: num()? as u64,
        apps: Vec::new(),
    };
    for a in line.trim_end().split('\t').skip(10) {
        let p: Vec<&str> = a.split('|').collect();
        if p.len() < 8 {
            continue;
        }
        m.apps.push(AppMinute {
            key: names.get(p[0]),
            name: names.get(p[1]),
            exe: names.get(p[2]),
            cpu: p[3].parse().unwrap_or(0.0),
            mem_avg: p[4].parse().unwrap_or(0),
            mem_max: p[5].parse().unwrap_or(0),
            gpu: p[6].parse().unwrap_or(0.0),
            disk: p[7].parse().unwrap_or(0),
        });
    }
    // Days saved by older versions hold the uncorrected numbers.
    fit_to_drives(&mut m.apps, m.disk);
    m.apps.shrink_to_fit();
    Some(m)
}

impl Recorder {
    /// Recorder that also keeps every minute in `store` (for the Usage history page).
    /// Saved days are read only when the page asks ([`ensure_loaded`]).
    pub fn new(store: SharedStore) -> Self {
        Self { store: Some(store), dir: dir(), minute: 0, acc: Acc::default(), lock: WriterLock::new(), names: Interner::default() }
    }

    /// Recorder for the background companion: writes the files (when it holds the writer
    /// lock) but keeps no 7-day copy in memory. Deletes files older than 7 days.
    pub fn new_light() -> Self {
        let dir = dir();
        if let Some(d) = dir.clone() {
            let _ = std::thread::Builder::new().name("history-clean".into()).spawn(move || clean_old(&d));
        }
        Self { store: None, dir, minute: 0, acc: Acc::default(), lock: WriterLock::new(), names: Interner::default() }
    }

    /// Machine totals for `s.dt` seconds. Closes the previous minute when a new one starts.
    pub fn feed_machine(&mut self, s: &MachineSample) {
        let now = unix_now();
        let minute = now - now.rem_euclid(60);
        if self.minute != 0 && minute != self.minute && self.acc.secs > 5.0 {
            self.flush();
        }
        if minute != self.minute {
            self.minute = minute;
            self.acc = Acc::default();
        }
        let dt = (s.dt as f64).clamp(0.05, 5.0);
        let a = &mut self.acc;
        a.secs += dt;
        a.cpu_s += s.cpu as f64 * dt;
        a.cpu_max = a.cpu_max.max(s.cpu);
        a.mem_s += s.mem as f64 * dt;
        a.mem_max = a.mem_max.max(s.mem);
        a.gpu_s += s.gpu as f64 * dt;
        a.gpu_max = a.gpu_max.max(s.gpu);
        a.disk += s.disk_bytes;
        a.rx += s.rx_bytes;
        a.tx += s.tx_bytes;
    }

    /// Per-app averages covering `span` seconds of the current minute (the companion samples
    /// processes only every 20 s; sysinfo's CPU % is already the average since the last refresh).
    pub fn feed_apps(&mut self, apps: &[AppSample], span: f64) {
        let span = span.clamp(0.0, 60.0);
        for x in apps {
            let app = self.acc.apps.entry(x.key.clone()).or_default();
            if app.name.is_empty() || (x.is_app && !app.named_by_app) {
                app.name = x.name.clone();
                app.exe = x.exe.clone();
                app.named_by_app = x.is_app;
            }
            app.cpu_s += x.cpu as f64 * span;
            app.mem_s += x.mem as f64 * span;
            app.mem_max = app.mem_max.max(x.mem);
            app.gpu_s += (x.gpu as f64).min(100.0) * span;
            app.disk += x.disk_bps * span;
        }
    }

    pub fn feed(&mut self, s: &Snapshot) {
        let dt = (s.dt as f64).clamp(0.05, 5.0);
        self.feed_machine(&MachineSample {
            dt: s.dt,
            cpu: s.cpu.total,
            mem: s.mem.percent(),
            gpu: s.gpus.iter().filter_map(|g| g.usage).fold(0.0f32, f32::max),
            disk_bytes: s.disks.iter().map(|d| (d.read_bps + d.write_bps) as f64).sum::<f64>() * dt,
            rx_bytes: s.nets.iter().map(|n| n.rx_bps as f64).sum::<f64>() * dt,
            tx_bytes: s.nets.iter().map(|n| n.tx_bps as f64).sum::<f64>() * dt,
        });
        let a = &mut self.acc;

        // Per-app totals, grouped exactly like the Processes page.
        let mut per: HashMap<&str, (f64, u64, f64, f64)> = HashMap::new();
        for p in &s.procs {
            if p.pid == 0 {
                continue;
            }
            let e = per.entry(p.group.as_str()).or_default();
            e.0 += p.cpu as f64;
            e.1 += p.mem;
            e.2 += p.gpu.unwrap_or(0.0) as f64;
            e.3 += p.disk_bps() as f64;
            let app = a.apps.entry(p.group.clone()).or_default();
            let is_app = p.kind == crate::model::ProcKind::App;
            if app.name.is_empty() || (is_app && !app.named_by_app) {
                app.name = p.display.clone();
                app.exe = p.exe.as_ref().map(|e| e.display().to_string()).unwrap_or_default();
                app.named_by_app = is_app;
            }
        }
        for (k, (cpu, mem, gpu, disk)) in per {
            if let Some(app) = a.apps.get_mut(k) {
                app.cpu_s += cpu * dt;
                app.mem_s += mem as f64 * dt;
                app.mem_max = app.mem_max.max(mem);
                app.gpu_s += gpu.min(100.0) * dt;
                app.disk += disk * dt;
            }
        }
        if let Some(store) = &self.store
            && let Ok(mut st) = store.try_write()
        {
            st.logical_cpus = s.cpu.logical;
        }
    }

    fn flush(&mut self) {
        let a = std::mem::take(&mut self.acc);
        let secs = a.secs.max(1e-3);
        let names = &mut self.names;
        let mut apps: Vec<AppMinute> = a
            .apps
            .into_iter()
            .map(|(key, x)| AppMinute {
                key: names.get(&key),
                name: names.get(&x.name),
                exe: names.get(&x.exe),
                cpu: (x.cpu_s / secs) as f32,
                mem_avg: (x.mem_s / secs) as u64,
                mem_max: x.mem_max,
                gpu: (x.gpu_s / secs) as f32,
                disk: x.disk as u64,
            })
            .collect();
        fit_to_drives(&mut apps, a.disk as u64);
        // Keep the apps that matter for any of the four resources.
        let mut keep: std::collections::HashSet<Arc<str>> = std::collections::HashSet::new();
        let mut pick = |apps: &mut Vec<AppMinute>, n: usize, f: &dyn Fn(&AppMinute) -> f64| {
            apps.sort_by(|x, y| f(y).total_cmp(&f(x)).then_with(|| x.key.cmp(&y.key)));
            for x in apps.iter().take(n).filter(|x| f(x) > 0.0) {
                keep.insert(x.key.clone());
            }
        };
        pick(&mut apps, 12, &|x| x.cpu as f64);
        pick(&mut apps, 10, &|x| x.mem_avg as f64);
        pick(&mut apps, 5, &|x| x.gpu as f64);
        pick(&mut apps, 5, &|x| x.disk as f64);
        apps.retain(|x| keep.contains(&x.key));
        apps.sort_by(|x, y| y.cpu.total_cmp(&x.cpu).then_with(|| x.key.cmp(&y.key)));

        let m = Minute {
            t: self.minute,
            cpu_avg: (a.cpu_s / secs) as f32,
            cpu_max: a.cpu_max,
            mem_avg: (a.mem_s / secs) as f32,
            mem_max: a.mem_max,
            gpu_avg: (a.gpu_s / secs) as f32,
            gpu_max: a.gpu_max,
            disk: a.disk as u64,
            net_rx: a.rx as u64,
            net_tx: a.tx as u64,
            apps,
        };
        if let Some(d) = &self.dir
            && self.lock.try_own()
        {
            let _ = std::fs::create_dir_all(d);
            if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(d.join(file_name(m.t))) {
                let _ = f.write_all(to_line(&m).as_bytes());
            }
        }
        if let Some(store) = &self.store
            && let Ok(mut st) = store.write()
        {
            let cutoff = m.t - KEEP_SECS;
            while st.minutes.front().is_some_and(|x| x.t < cutoff) {
                st.minutes.pop_front();
            }
            st.minutes.push_back(m);
            st.version += 1;
        }
    }
}

/// Delete day files older than [`KEEP_DAYS`] without reading them.
fn clean_old(dir: &std::path::Path) {
    let today = unix_now().div_euclid(86_400);
    if let Ok(rd) = std::fs::read_dir(dir) {
        for e in rd.flatten() {
            let name = e.file_name().to_string_lossy().to_string();
            if day_of_file(&name).is_some_and(|day| today - day > KEEP_DAYS) {
                let _ = std::fs::remove_file(e.path());
            }
        }
    }
}

fn load(dir: PathBuf, store: SharedStore) {
    let now = unix_now();
    let today = now.div_euclid(86_400);
    let mut loaded: Vec<Minute> = Vec::new();
    let mut names = Interner::default();
    if let Ok(rd) = std::fs::read_dir(&dir) {
        for e in rd.flatten() {
            let name = e.file_name().to_string_lossy().to_string();
            let Some(day) = day_of_file(&name) else { continue };
            if today - day > KEEP_DAYS {
                let _ = std::fs::remove_file(e.path());
                continue;
            }
            if let Ok(text) = std::fs::read_to_string(e.path()) {
                loaded.extend(text.lines().filter_map(|l| parse_line(l, &mut names)));
            }
        }
    }
    let cutoff = now - KEEP_SECS;
    loaded.retain(|m| m.t >= cutoff);
    if let Ok(mut st) = store.write() {
        loaded.extend(st.minutes.drain(..));
        loaded.sort_by_key(|m| m.t);
        loaded.dedup_by_key(|m| m.t);
        st.minutes = loaded.into();
        st.minutes.shrink_to_fit();
        st.loaded = true;
        st.version += 1;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn apps_never_beat_the_drives() {
        let app = |disk| AppMinute { disk, ..Default::default() };
        let mut v = [app(900), app(100)];
        fit_to_drives(&mut v, 100);
        assert_eq!([v[0].disk, v[1].disk], [90, 10]);
        // Less than the drives did: left alone.
        let mut v = [app(30), app(10)];
        fit_to_drives(&mut v, 100);
        assert_eq!([v[0].disk, v[1].disk], [30, 10]);
        // Also in days that are already saved.
        let line = "60\t1\t1\t1\t1\t1\t1\t1000\t0\t0\ta|A||1|1|1|0|3000\tb|B||1|1|1|0|1000";
        let m = parse_line(line, &mut Interner::default()).unwrap();
        assert_eq!(m.apps.iter().map(|a| a.disk).collect::<Vec<_>>(), [750, 250]);
    }

    #[test]
    fn the_past_is_not_counted() {
        let mut g = IoGuard::default();
        // Running since long ago when we first look.
        assert!(!g.counts(1, 50));
        g.done(100, |_| true);
        assert!(g.counts(1, 50));
        // Started since the last look, and one that was only now allowed to be seen.
        assert!(g.counts(2, 101) && !g.counts(3, 20));
        // The same id, another program.
        g.done(200, |p| p != 1);
        assert!(g.counts(1, 201) && !g.counts(2, 90));
    }
}
