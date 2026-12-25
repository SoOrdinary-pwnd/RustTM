//! Background collector: samples the system on its own thread and publishes
//! immutable snapshots. The UI never queries the system while drawing, so the
//! window never hangs.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant};

use sysinfo::{Disks, Gpus, Networks, ProcessRefreshKind, ProcessesToUpdate, System, UpdateKind, Users};

use crate::history::{Recorder, SharedStore, Store};
use crate::model::*;
use crate::sys::nvidia::Nvidia;
use crate::sys::{exeinfo, proc_ops, winutil};

pub struct Shared {
    latest: Mutex<Option<Arc<Snapshot>>>,
    pub interval_ms: AtomicU64,
    pub paused: AtomicBool,
    /// Hide VirtualBox / Hyper-V / VPN adapters (mirrors the setting).
    pub hide_virtual: AtomicBool,
    /// 7-day usage history, filled by the collector thread.
    pub history: SharedStore,
}

impl Shared {
    pub fn latest(&self) -> Option<Arc<Snapshot>> {
        self.latest.lock().ok()?.clone()
    }
}

pub fn spawn(ctx: egui::Context, interval_ms: u64, hide_virtual: bool) -> Arc<Shared> {
    let shared = Arc::new(Shared {
        latest: Mutex::new(None),
        interval_ms: AtomicU64::new(interval_ms.max(250)),
        paused: AtomicBool::new(false),
        hide_virtual: AtomicBool::new(hide_virtual),
        history: Arc::new(RwLock::new(Store::default())),
    });
    exeinfo::set_ctx(&ctx);
    let s2 = shared.clone();
    std::thread::Builder::new()
        .name("collector".into())
        .spawn(move || run(ctx, s2))
        .expect("spawn collector thread");
    shared
}

/// Command line of one process, read on demand (Properties dialog). None if access is denied.
pub fn command_line(pid: u32) -> Option<String> {
    let mut sys = System::new().ok()?;
    let p = sysinfo::Pid::from_u32(pid);
    sys.refresh_processes_specifics(
        ProcessesToUpdate::Some(&[p]),
        false,
        ProcessRefreshKind::nothing().with_cmd(UpdateKind::Always),
    );
    let cmd = sys.process(p)?.cmd().iter().map(|s| s.to_string_lossy()).collect::<Vec<_>>().join(" ");
    (!cmd.trim().is_empty()).then_some(cmd)
}

/// Processes that start everything else. Children of these are never grouped
/// under them (otherwise every app would be a child of explorer.exe).
const SHELL_HOSTS: &[&str] = &[
    "explorer.exe",
    "svchost.exe",
    "services.exe",
    "wininit.exe",
    "winlogon.exe",
    "userinit.exe",
    "sihost.exe",
    "smss.exe",
    "csrss.exe",
    "system",
    "registry",
    "lsass.exe",
    "taskhostw.exe",
    "runtimebroker.exe",
    "dllhost.exe",
    "wmiprvse.exe",
    "applicationframehost.exe",
    "startmenuexperiencehost.exe",
    "shellexperiencehost.exe",
    "searchhost.exe",
    "ctfmon.exe",
    "taskmgr.exe",
    "rusttm.exe",
];

fn group_key(p: &ProcInfo) -> String {
    match &p.exe {
        Some(e) => e.to_string_lossy().to_lowercase(),
        None => format!("name:{}", p.name.to_lowercase()),
    }
}

/// Task-Manager style grouping: every process gets a section and a group key.
/// A process belongs to the group of its top-most non-Windows ancestor (stopping
/// at shell hosts and at the first ancestor that owns an app window). Processes of
/// the same exe as an app join that app.
fn assign_groups(procs: &mut [ProcInfo]) {
    let idx: HashMap<u32, usize> = procs.iter().enumerate().map(|(i, p)| (p.pid, i)).collect();
    let lname: Vec<String> = procs.iter().map(|p| p.name.to_lowercase()).collect();
    let parent_of = |i: usize| -> Option<usize> {
        let p = &procs[i];
        let pi = *idx.get(&p.parent?)?;
        if pi == i || SHELL_HOSTS.contains(&lname[pi].as_str()) {
            return None;
        }
        let q = &procs[pi];
        // Guard against PID reuse: a parent can't be younger than its child.
        if q.start_time > 0 && p.start_time > 0 && q.start_time > p.start_time {
            return None;
        }
        Some(pi)
    };
    let roots: Vec<usize> = (0..procs.len())
        .map(|i| {
            let mut cur = i;
            let mut best = (procs[i].kind != ProcKind::Windows).then_some(i);
            for _ in 0..32 {
                if procs[cur].kind == ProcKind::App {
                    break;
                }
                match parent_of(cur) {
                    Some(p) => {
                        cur = p;
                        if procs[p].kind != ProcKind::Windows {
                            best = Some(p);
                        }
                    }
                    None => break,
                }
            }
            best.unwrap_or(i)
        })
        .collect();
    let keys: Vec<String> = procs.iter().map(group_key).collect();
    let app_keys: HashSet<&str> =
        roots.iter().filter(|&&r| procs[r].kind == ProcKind::App).map(|&r| keys[r].as_str()).collect();
    let assigned: Vec<(ProcKind, String)> = roots
        .iter()
        .map(|&r| {
            let key = keys[r].clone();
            let section = match procs[r].kind {
                ProcKind::App => ProcKind::App,
                ProcKind::Background if app_keys.contains(key.as_str()) => ProcKind::App,
                k => k,
            };
            (section, key)
        })
        .collect();
    for (p, (section, key)) in procs.iter_mut().zip(assigned) {
        p.section = section;
        p.group = key;
    }
}

fn run(ctx: egui::Context, shared: Arc<Shared>) {
    let Ok(mut sys) = System::new() else { return };
    let mut disks = Disks::new_with_refreshed_list().ok();
    let mut nets = Networks::new_with_refreshed_list().ok();
    let mut gpus = Gpus::new_with_refreshed_list().ok();
    let mut gpu_mem = crate::sys::gpumem::GpuMem::new(true);
    let users = Users::new_with_refreshed_list().ok();
    let nvidia = Nvidia::new();
    let mut recorder = Recorder::new(shared.history.clone());

    let windir = std::env::var("windir").unwrap_or_else(|_| r"C:\Windows".into()).to_lowercase();
    let os = System::long_os_version().unwrap_or_default();
    let host = System::host_name().unwrap_or_default();
    let physical = System::physical_core_count().unwrap_or(0);

    let mut user_names: HashMap<String, Arc<str>> = HashMap::new();
    let mut descs: HashMap<PathBuf, Arc<str>> = HashMap::new();
    let mut no_desc: HashSet<PathBuf> = HashSet::new();
    let mut eco: HashMap<u32, bool> = HashMap::new();
    let mut adapters = winutil::net_adapter_descriptions();
    let mut adapters_at = Instant::now();
    let mut last = Instant::now();
    let mut seq = 0u64;
    let mut io = crate::history::IoGuard::default();

    // Prime CPU counters so the first snapshot has real values.
    sys.refresh_cpu_all();
    std::thread::sleep(Duration::from_millis(200));

    loop {
        if shared.paused.load(Ordering::Relaxed) {
            std::thread::sleep(Duration::from_millis(200));
            continue;
        }
        let t0 = Instant::now();
        let dt = t0.duration_since(last).as_secs_f64().max(0.05);
        last = t0;

        let began = crate::history::unix_now() as u64;
        sys.refresh_cpu_all();
        sys.refresh_memory();
        sys.refresh_processes_specifics(
            ProcessesToUpdate::All,
            true,
            ProcessRefreshKind::nothing()
                .with_cpu()
                .with_memory()
                .with_disk_usage()
                .with_exe(UpdateKind::OnlyIfNotSet)
                // No command lines: they're big and only the Properties dialog shows one
                // (it reads it on demand, see `command_line`).
                .with_user(UpdateKind::OnlyIfNotSet)
                .with_gpu_usage(),
        );
        if let Some(d) = disks.as_mut() {
            d.refresh(true);
        }
        if let Some(n) = nets.as_mut() {
            n.refresh(true);
        }
        if let Some(g) = gpus.as_mut() {
            g.refresh(true);
        }

        let gpu_names: Vec<String> = gpus.iter().flat_map(|gs| gs.iter()).map(|g| g.model().unwrap_or("").to_string()).collect();
        let (gpu_used, gpu_pids) = gpu_mem.as_mut().map(|m| m.read(&gpu_names)).unwrap_or_default();

        let windows = winutil::app_windows();
        let ncpu = sys.cpus().len().max(1) as f32;
        let refresh_eco = seq.is_multiple_of(2);

        let mut procs = Vec::with_capacity(sys.processes().len());
        for (pid, p) in sys.processes() {
            let pid = pid.as_u32();
            // "System Idle Process" is idle time, not a process (Task Manager hides it too).
            if pid == 0 {
                continue;
            }
            let name = p.name().to_string_lossy().to_string();
            let exe = p.exe().map(|e| e.to_path_buf());
            let user = p.user_id().map(|uid| {
                let key = uid.to_string();
                user_names
                    .entry(key.clone())
                    .or_insert_with(|| {
                        users
                            .as_ref()
                            .and_then(|u| u.get_user_by_id(uid))
                            .map(|u| Arc::from(u.name()))
                            .unwrap_or_else(|| Arc::from(key.as_str()))
                    })
                    .clone()
            });
            let window_title = windows.get(&pid).cloned();
            let in_windir = exe
                .as_ref()
                .map(|e| e.to_string_lossy().to_lowercase().starts_with(&windir))
                .unwrap_or(false);
            let kind = if window_title.is_some() {
                ProcKind::App
            } else if in_windir || pid <= 4 || (exe.is_none() && user.is_none()) {
                ProcKind::Windows
            } else {
                ProcKind::Background
            };
            let du = p.disk_usage();
            let (read, written) = if io.counts(pid, p.start_time()) { (du.read_bytes, du.written_bytes) } else { (0, 0) };
            let name = if name.is_empty() { format!("PID {pid}") } else { name };
            let display = match &exe {
                Some(path) => match descs.get(path) {
                    Some(d) => d.to_string(),
                    None if no_desc.contains(path) => name.clone(),
                    None => match exeinfo::description(path) {
                        Some(Some(d)) => {
                            descs.insert(path.clone(), d.clone());
                            d.to_string()
                        }
                        Some(None) => {
                            no_desc.insert(path.clone());
                            name.clone()
                        }
                        None => name.clone(),
                    },
                },
                None => name.clone(),
            };
            let is_eco = if refresh_eco || !eco.contains_key(&pid) {
                let v = proc_ops::get_efficiency(pid).unwrap_or(false);
                eco.insert(pid, v);
                v
            } else {
                eco.get(&pid).copied().unwrap_or(false)
            };
            procs.push(ProcInfo {
                pid,
                parent: p.parent().map(|x| x.as_u32()),
                name,
                exe,
                cpu: (p.cpu_usage() / ncpu).clamp(0.0, 100.0),
                mem: p.memory(),
                disk_read_bps: (read as f64 / dt) as u64,
                disk_write_bps: (written as f64 / dt) as u64,
                gpu: p.gpu_usage(),
                gpu_mem: gpu_pids.get(&pid).copied(),
                user,
                start_time: p.start_time(),
                kind,
                window_title,
                display,
                section: kind,
                group: String::new(),
                eco: is_eco,
            });
        }
        io.done(began, |pid| sys.process(sysinfo::Pid::from_u32(pid)).is_some());
        if refresh_eco {
            let alive: HashSet<u32> = procs.iter().map(|p| p.pid).collect();
            eco.retain(|pid, _| alive.contains(pid));
        }
        // Deterministic order (sysinfo uses a HashMap).
        procs.sort_by_key(|p| p.pid);
        assign_groups(&mut procs);

        let cpu = CpuInfo {
            brand: sys.cpus().first().map(|c| c.brand().trim().to_string()).unwrap_or_default(),
            logical: sys.cpus().len(),
            physical,
            freq_mhz: sys.cpus().first().map(|c| c.frequency()).unwrap_or(0),
            total: sys.global_cpu_usage(),
            per_core: sys.cpus().iter().map(|c| c.usage()).collect(),
        };
        let mem = MemInfo {
            total: sys.total_memory(),
            used: sys.used_memory(),
            available: sys.available_memory(),
            swap_total: sys.total_swap(),
            swap_used: sys.used_swap(),
        };

        let mut disks_out: Vec<DiskInfo> = disks
            .as_ref()
            .map(|ds| {
                ds.iter()
                    .map(|d| {
                        let mount = d.mount_point().display().to_string();
                        let u = d.usage();
                        let letter = mount.trim_end_matches('\\').to_string();
                        let vol = d.name().to_string_lossy().to_string();
                        DiskInfo {
                            id: mount.clone(),
                            label: if vol.is_empty() { format!("Disk ({letter})") } else { format!("{vol} ({letter})") },
                            mount,
                            kind: match d.kind() {
                                sysinfo::DiskKind::SSD => "SSD".into(),
                                sysinfo::DiskKind::HDD => "HDD".into(),
                                _ => "Disk".into(),
                            },
                            fs: d.file_system().to_string_lossy().to_string(),
                            total: d.total_space(),
                            available: d.available_space(),
                            read_bps: (u.read_bytes as f64 / dt) as u64,
                            write_bps: (u.written_bytes as f64 / dt) as u64,
                        }
                    })
                    .collect()
            })
            .unwrap_or_default();
        disks_out.sort_by(|a, b| a.mount.cmp(&b.mount));

        let hide_virtual = shared.hide_virtual.load(Ordering::Relaxed);
        if let Some(ns) = nets.as_ref()
            && ns.iter().any(|(name, _)| !adapters.contains_key(&name.to_string_lossy().to_string()))
            && adapters_at.elapsed() > Duration::from_secs(30)
        {
            adapters = winutil::net_adapter_descriptions();
            adapters_at = Instant::now();
        }
        let mut nets_out: Vec<NetInfo> = nets
            .as_ref()
            .map(|ns| {
                ns.iter()
                    .filter_map(|(name, n)| {
                        let name = name.to_string_lossy().to_string();
                        let l = name.to_lowercase();
                        if l.contains("loopback") || l.contains("isatap") || l.contains("teredo") {
                            return None;
                        }
                        if n.total_received() + n.total_transmitted() == 0 {
                            return None;
                        }
                        let desc = adapters.get(&name).cloned().unwrap_or_default();
                        let mac = n.mac_address().to_string();
                        let virtual_adapter = winutil::is_virtual_adapter(&name, &desc, &mac);
                        if hide_virtual && virtual_adapter {
                            return None;
                        }
                        let ipv4 = n.ip_networks().iter().find(|ip| ip.addr.is_ipv4()).map(|ip| ip.addr.to_string());
                        let ipv6 = n
                            .ip_networks()
                            .iter()
                            .find(|ip| ip.addr.is_ipv6())
                            .map(|ip| ip.addr.to_string());
                        let link = n.receive_link_speed().max(n.transmit_link_speed()).map(|b| b / 1_000_000);
                        Some(NetInfo {
                            name,
                            desc,
                            ipv4,
                            ipv6,
                            link_mbps: link,
                            virtual_adapter,
                            rx_bps: (n.received() as f64 / dt) as u64,
                            tx_bps: (n.transmitted() as f64 / dt) as u64,
                            total_rx: n.total_received(),
                            total_tx: n.total_transmitted(),
                        })
                    })
                    .collect()
            })
            .unwrap_or_default();
        // Physical adapters first, then by name: a stable order (no jumping around).
        nets_out.sort_by(|a, b| a.virtual_adapter.cmp(&b.virtual_adapter).then_with(|| a.name.cmp(&b.name)));

        let nv = nvidia.read();
        let gpus_out: Vec<GpuInfo> = gpus
            .as_ref()
            .map(|gs| {
                gs.iter()
                    .enumerate()
                    .filter(|(_, g)| {
                        // Hide Microsoft Basic Render Driver / virtual adapters.
                        let m = g.model().unwrap_or("").to_lowercase();
                        !m.contains("basic render") && !m.contains("remote display")
                    })
                    .map(|(i, g)| {
                        let model = g.model().unwrap_or("GPU").to_string();
                        let sensors = nv.iter().find(|s| {
                            let a = s.name.to_lowercase();
                            let b = model.to_lowercase();
                            a.contains(&b) || b.contains(&a)
                        });
                        GpuInfo {
                            name: model,
                            vendor: g.vendor().unwrap_or("").to_string(),
                            usage: g.usage().or(sensors.and_then(|s| s.usage.map(|u| u as f32))),
                            vram_total: g.total_memory(),
                            vram_used: gpu_used.get(i).copied().flatten(),
                            temp_c: sensors.and_then(|s| s.temp_c),
                            power_w: sensors.and_then(|s| s.power_w),
                            clock_mhz: sensors.and_then(|s| s.clock_mhz),
                            fan_pct: sensors.and_then(|s| s.fan_pct),
                        }
                    })
                    .collect()
            })
            .unwrap_or_default();

        seq += 1;
        let snap = Snapshot {
            seq,
            taken_at: Instant::now(),
            collect_ms: t0.elapsed().as_secs_f32() * 1000.0,
            procs,
            cpu,
            mem,
            disks: disks_out,
            nets: nets_out,
            gpus: gpus_out,
            perf: winutil::perf_info().unwrap_or_default(),
            dt: dt as f32,
            uptime_s: System::uptime().unwrap_or(0),
            os: os.clone(),
            host: host.clone(),
            foreground_pid: winutil::foreground_pid(),
        };
        recorder.feed(&snap);
        if let Ok(mut l) = shared.latest.lock() {
            *l = Some(Arc::new(snap));
        }
        ctx.request_repaint();

        let interval = Duration::from_millis(shared.interval_ms.load(Ordering::Relaxed));
        let spent = t0.elapsed();
        if spent < interval {
            std::thread::sleep(interval - spent);
        }
    }
}
