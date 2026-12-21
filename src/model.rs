//! Plain data types shared between the collector thread and the UI.
//! A `Snapshot` is immutable once published: the UI only reads it.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Instant;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ProcKind {
    App,
    Background,
    Windows,
}

impl ProcKind {
    pub fn label(self) -> &'static str {
        match self {
            ProcKind::App => "Apps",
            ProcKind::Background => "Background processes",
            ProcKind::Windows => "Windows processes",
        }
    }
}

#[derive(Clone, Debug)]
pub struct ProcInfo {
    pub pid: u32,
    pub parent: Option<u32>,
    pub name: String,
    pub exe: Option<PathBuf>,
    /// CPU usage as % of the whole machine (0..100).
    pub cpu: f32,
    /// Working set in bytes.
    pub mem: u64,
    pub disk_read_bps: u64,
    pub disk_write_bps: u64,
    pub gpu: Option<f32>,
    pub gpu_mem: Option<u64>,
    /// Account name, shared between processes (one allocation per user, not per process).
    pub user: Option<Arc<str>>,
    pub start_time: u64,
    /// What this process is on its own: `App` only if it owns a real top-level
    /// window (Task Manager rules), `Windows` for OS processes, else `Background`.
    pub kind: ProcKind,
    pub window_title: Option<String>,
    /// Friendly name (exe FileDescription), falls back to `name`.
    pub display: String,
    /// Section shown in the "By type" view. Helpers of an app (same exe, child
    /// processes) are in the app's section even though their own `kind` differs.
    pub section: ProcKind,
    /// Group key inside the section (exe path or name of the group's root).
    pub group: String,
    /// Efficiency mode (EcoQoS) is on.
    pub eco: bool,
}

impl ProcInfo {
    pub fn disk_bps(&self) -> u64 {
        self.disk_read_bps + self.disk_write_bps
    }
}

#[derive(Clone, Debug, Default)]
pub struct CpuInfo {
    pub brand: String,
    pub logical: usize,
    pub physical: usize,
    pub freq_mhz: u64,
    pub total: f32,
    pub per_core: Vec<f32>,
}

#[derive(Clone, Debug, Default)]
pub struct MemInfo {
    pub total: u64,
    pub used: u64,
    pub available: u64,
    pub swap_total: u64,
    pub swap_used: u64,
}

impl MemInfo {
    pub fn percent(&self) -> f32 {
        if self.total == 0 { 0.0 } else { self.used as f32 / self.total as f32 * 100.0 }
    }
}

#[derive(Clone, Debug)]
pub struct DiskInfo {
    pub id: String,
    pub label: String,
    pub mount: String,
    pub kind: String,
    pub fs: String,
    pub total: u64,
    pub available: u64,
    pub read_bps: u64,
    pub write_bps: u64,
}

#[derive(Clone, Debug)]
pub struct NetInfo {
    pub name: String,
    /// Adapter description (driver name), may be empty.
    pub desc: String,
    pub ipv4: Option<String>,
    pub ipv6: Option<String>,
    pub link_mbps: Option<u64>,
    pub virtual_adapter: bool,
    pub rx_bps: u64,
    pub tx_bps: u64,
    pub total_rx: u64,
    pub total_tx: u64,
}

#[derive(Clone, Debug, Default)]
pub struct GpuInfo {
    pub name: String,
    pub vendor: String,
    pub usage: Option<f32>,
    pub vram_total: Option<u64>,
    pub vram_used: Option<u64>,
    pub temp_c: Option<u32>,
    pub power_w: Option<f32>,
    pub clock_mhz: Option<u32>,
    pub fan_pct: Option<u32>,
}

/// System-wide counters from GetPerformanceInfo.
#[derive(Clone, Debug, Default)]
pub struct SysPerf {
    pub threads: u32,
    pub handles: u32,
    pub commit_total: u64,
    pub commit_limit: u64,
    pub cached: u64,
    pub paged_pool: u64,
    pub nonpaged_pool: u64,
}

#[derive(Clone, Debug)]
pub struct Snapshot {
    pub seq: u64,
    pub taken_at: Instant,
    pub collect_ms: f32,
    pub procs: Vec<ProcInfo>,
    pub cpu: CpuInfo,
    pub mem: MemInfo,
    pub disks: Vec<DiskInfo>,
    pub nets: Vec<NetInfo>,
    pub gpus: Vec<GpuInfo>,
    pub perf: SysPerf,
    /// Seconds since the previous snapshot.
    pub dt: f32,
    pub uptime_s: u64,
    pub os: String,
    pub host: String,
    pub foreground_pid: Option<u32>,
}
