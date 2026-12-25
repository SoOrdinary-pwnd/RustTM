//! The companion's own light sampler: CPU, memory and GPU once a second (same sources as the
//! main window: sysinfo + NVML), disks/network every 5 s, and the process list only every
//! 20 s — just enough to keep the 7-day usage history recording while RustTM is closed.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use sysinfo::{Disks, Gpus, Networks, ProcessRefreshKind, ProcessesToUpdate, System, UpdateKind};

use super::state::Shared;
use crate::history::{AppSample, MachineSample, Recorder};
use crate::sys::nvidia::Nvidia;
use crate::sys::{fileinfo, winutil};

pub fn spawn(shared: Arc<Shared>, notify: impl Fn() + Send + 'static) {
    let _ = std::thread::Builder::new()
        .name("companion-stats".into())
        .spawn(move || run(shared, notify));
}

fn wall() -> Duration {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default()
}

fn run(shared: Arc<Shared>, notify: impl Fn()) {
    let Ok(mut sys) = System::new() else { return };
    let mut gpus = Gpus::new_with_refreshed_list().ok();
    let mut gpu_mem = crate::sys::gpumem::GpuMem::new(false);
    let nvidia = Nvidia::new();
    let mut disks = Disks::new_with_refreshed_list().ok();
    let mut nets = Networks::new_with_refreshed_list().ok();
    let mut recorder = Recorder::new_light();
    let mut names: HashMap<PathBuf, String> = HashMap::new();
    let ncpu = sys.cpus().len().max(1) as f32;

    sys.refresh_cpu_usage();
    std::thread::sleep(Duration::from_millis(250));

    let mut last = Instant::now();
    let mut last_io = Instant::now();
    let mut last_procs: Option<Instant> = None;
    let mut io = crate::history::IoGuard::default();
    let mut proc_slot = u64::MAX;
    let mut gpu_temp: Option<u32> = None;
    let mut nv_usage: Option<f32> = None;
    let mut tick: u64 = 0;
    loop {
        let now = Instant::now();
        let dt = now.duration_since(last).as_secs_f32().clamp(0.05, 5.0);
        last = now;
        tick += 1;

        sys.refresh_cpu_usage();
        sys.refresh_memory();
        let (mut gpu, mut vram_used, mut vram_total) = (None::<f32>, None, None);
        if let Some(g) = gpus.as_mut() {
            g.refresh(true);
            for x in g.iter() {
                let m = x.model().unwrap_or("").to_lowercase();
                if m.contains("basic render") || m.contains("remote display") {
                    continue;
                }
                if let Some(u) = x.usage() {
                    gpu = Some(gpu.map_or(u, |v: f32| v.max(u)));
                }
                if vram_total.is_none() {
                    vram_used = gpu_mem.as_mut().and_then(|m| m.read(&[x.model().unwrap_or("").to_string()]).0[0]);
                    vram_total = x.total_memory();
                }
            }
        }
        if tick % 2 == 1 {
            let nv = nvidia.read();
            gpu_temp = nv.first().and_then(|s| s.temp_c);
            nv_usage = nv.first().and_then(|s| s.usage.map(|u| u as f32));
        }
        let gpu = gpu.or(nv_usage);

        let cpu = sys.global_cpu_usage().clamp(0.0, 100.0);
        let (used, total) = (sys.used_memory(), sys.total_memory());
        let mem_pct = if total == 0 { 0.0 } else { used as f32 / total as f32 * 100.0 };
        if let Ok(mut s) = shared.stats.lock() {
            s.cpu = cpu;
            s.mem_pct = mem_pct;
            s.mem_used = used;
            s.mem_total = total;
            s.gpu = gpu;
            s.gpu_temp = gpu_temp;
            s.vram_used = vram_used;
            s.vram_total = vram_total;
            s.push_hist();
            s.seq += 1;
        }
        notify();

        // ---- history ----
        let (mut disk_bytes, mut rx, mut tx) = (0.0, 0.0, 0.0);
        if last_io.elapsed() >= Duration::from_secs(5) {
            last_io = Instant::now();
            if let Some(d) = disks.as_mut() {
                d.refresh(true);
                disk_bytes = d.iter().map(|x| (x.usage().read_bytes + x.usage().written_bytes) as f64).sum();
            }
            if let Some(n) = nets.as_mut() {
                n.refresh(true);
                for x in n.values() {
                    rx += x.received() as f64;
                    tx += x.transmitted() as f64;
                }
            }
        }
        recorder.feed_machine(&MachineSample { dt, cpu, mem: mem_pct, gpu: gpu.unwrap_or(0.0), disk_bytes, rx_bytes: rx, tx_bytes: tx });

        // Per-app totals at :15, :35 and :55 of every minute.
        let secs = wall().as_secs();
        let slot = secs / 20;
        if secs % 20 >= 15 && slot != proc_slot {
            proc_slot = slot;
            let began = secs;
            sys.refresh_processes_specifics(
                ProcessesToUpdate::All,
                true,
                ProcessRefreshKind::nothing()
                    .with_cpu()
                    .with_memory()
                    .with_disk_usage()
                    .with_exe(UpdateKind::OnlyIfNotSet)
                    .with_gpu_usage(),
            );
            let span = last_procs.map(|t| t.elapsed().as_secs_f64());
            last_procs = Some(Instant::now());
            if let Some(span) = span {
                let windows = winutil::app_windows();
                let mut per: HashMap<String, AppSample> = HashMap::new();
                for (pid, p) in sys.processes() {
                    let pid = pid.as_u32();
                    if pid == 0 {
                        continue;
                    }
                    let counts = io.counts(pid, p.start_time());
                    let exe = p.exe().map(|e| e.to_path_buf());
                    let pname = p.name().to_string_lossy().to_string();
                    let key = match &exe {
                        Some(e) => e.to_string_lossy().to_lowercase(),
                        None => format!("name:{}", pname.to_lowercase()),
                    };
                    let e = per.entry(key.clone()).or_insert_with(|| {
                        let name = match &exe {
                            Some(path) => names
                                .entry(path.clone())
                                .or_insert_with(|| fileinfo::version_info(path).description.filter(|d| !d.trim().is_empty()).unwrap_or_else(|| pname.clone()))
                                .clone(),
                            None => pname.clone(),
                        };
                        AppSample {
                            key,
                            name,
                            exe: exe.as_ref().map(|e| e.display().to_string()).unwrap_or_default(),
                            ..Default::default()
                        }
                    });
                    e.is_app |= windows.contains_key(&pid);
                    e.cpu += (p.cpu_usage() / ncpu).clamp(0.0, 100.0);
                    e.mem += p.memory();
                    e.gpu += p.gpu_usage().unwrap_or(0.0);
                    if counts {
                        let du = p.disk_usage();
                        e.disk_bps += (du.read_bytes + du.written_bytes) as f64 / span.max(1.0);
                    }
                }
                let apps: Vec<AppSample> = per.into_values().collect();
                recorder.feed_apps(&apps, span);
            } else {
                // The first look: only remember who is there.
                for (pid, p) in sys.processes() {
                    io.counts(pid.as_u32(), p.start_time());
                }
            }
            io.done(began, |pid| sys.process(sysinfo::Pid::from_u32(pid)).is_some());
            if names.len() > 2000 {
                names.clear();
            }
        }

        // Sleep to the next whole second, so the clock and the numbers change together.
        let ms = wall().subsec_millis() as u64;
        std::thread::sleep(Duration::from_millis(1000 - ms.min(990) + 5));
    }
}
