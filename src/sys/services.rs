//! Windows services: list (full details once, cheap status refreshes after),
//! start / stop / restart, change startup type.

use std::time::{Duration, Instant};

use windows::Win32::System::Services::{
    ChangeServiceConfig2W, ChangeServiceConfigW, CloseServiceHandle, ControlService, ENUM_SERVICE_STATUS_PROCESSW,
    ENUM_SERVICE_TYPE, EnumServicesStatusExW, OpenSCManagerW, OpenServiceW, QUERY_SERVICE_CONFIGW,
    QueryServiceConfig2W, QueryServiceConfigW, QueryServiceStatus, SC_ENUM_PROCESS_INFO, SC_HANDLE, SC_MANAGER_CONNECT,
    SC_MANAGER_ENUMERATE_SERVICE, SERVICE_AUTO_START, SERVICE_BOOT_START, SERVICE_CHANGE_CONFIG, SERVICE_CONFIG,
    SERVICE_CONFIG_DELAYED_AUTO_START_INFO, SERVICE_CONFIG_DESCRIPTION, SERVICE_CONFIG_TRIGGER_INFO,
    SERVICE_CONTINUE_PENDING, SERVICE_CONTROL_STOP, SERVICE_DELAYED_AUTO_START_INFO, SERVICE_DEMAND_START,
    SERVICE_DESCRIPTIONW, SERVICE_DISABLED, SERVICE_ERROR, SERVICE_NO_CHANGE, SERVICE_PAUSE_PENDING, SERVICE_PAUSED,
    SERVICE_QUERY_CONFIG, SERVICE_QUERY_STATUS, SERVICE_RUNNING, SERVICE_START, SERVICE_START_PENDING,
    SERVICE_START_TYPE, SERVICE_STATE_ALL, SERVICE_STATUS, SERVICE_STOP, SERVICE_STOP_PENDING, SERVICE_STOPPED,
    SERVICE_SYSTEM_START, SERVICE_TRIGGER_INFO, SERVICE_WIN32, StartServiceW,
};
use windows::core::{BOOL, HSTRING, PCWSTR, PWSTR};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum SvcState {
    Running,
    Starting,
    Stopping,
    Continuing,
    Pausing,
    Paused,
    Stopped,
    #[default]
    Unknown,
}

impl SvcState {
    fn from_raw(s: u32) -> Self {
        match s {
            x if x == SERVICE_RUNNING.0 => Self::Running,
            x if x == SERVICE_STOPPED.0 => Self::Stopped,
            x if x == SERVICE_START_PENDING.0 => Self::Starting,
            x if x == SERVICE_STOP_PENDING.0 => Self::Stopping,
            x if x == SERVICE_PAUSED.0 => Self::Paused,
            x if x == SERVICE_CONTINUE_PENDING.0 => Self::Continuing,
            x if x == SERVICE_PAUSE_PENDING.0 => Self::Pausing,
            _ => Self::Unknown,
        }
    }
    pub fn label(self) -> &'static str {
        match self {
            Self::Running => "Running",
            Self::Stopped => "Stopped",
            Self::Starting => "Starting",
            Self::Stopping => "Stopping",
            Self::Paused => "Paused",
            Self::Continuing => "Resuming",
            Self::Pausing => "Pausing",
            Self::Unknown => "Unknown",
        }
    }
    pub fn is_pending(self) -> bool {
        matches!(self, Self::Starting | Self::Stopping | Self::Continuing | Self::Pausing)
    }
    /// Counts as "running" for the Start/Stop buttons and the Running filter.
    pub fn is_active(self) -> bool {
        !matches!(self, Self::Stopped | Self::Unknown)
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum StartType {
    Auto,
    AutoDelayed,
    Manual,
    Disabled,
    Boot,
    System,
    #[default]
    Unknown,
}

impl StartType {
    pub fn label(self) -> &'static str {
        match self {
            Self::Auto => "Automatic",
            Self::AutoDelayed => "Automatic (Delayed Start)",
            Self::Manual => "Manual",
            Self::Disabled => "Disabled",
            Self::Boot => "Boot",
            Self::System => "System",
            Self::Unknown => "",
        }
    }
    /// The choices offered in the UI.
    pub const CHOICES: [StartType; 4] = [Self::Auto, Self::AutoDelayed, Self::Manual, Self::Disabled];
}

#[derive(Clone, Debug, Default)]
pub struct ServiceInfo {
    pub name: String,
    pub display: String,
    pub description: String,
    pub pid: u32,
    pub state: SvcState,
    pub start_type: StartType,
    /// Has trigger-start conditions (shown as "(Trigger Start)").
    pub trigger: bool,
    /// svchost group (`-k netsvcs`) like Task Manager, else the load-order group.
    pub group: String,
    pub binary_path: String,
    pub account: String,
    pub dependencies: Vec<String>,
}

impl ServiceInfo {
    pub fn start_label(&self) -> String {
        let base = self.start_type.label();
        if self.trigger && !base.is_empty() {
            match self.start_type {
                StartType::AutoDelayed => "Automatic (Delayed, Trigger)".into(),
                _ => format!("{base} (Trigger Start)"),
            }
        } else {
            base.into()
        }
    }
}

/// Cheap status-only snapshot of one service.
#[derive(Clone, Debug)]
pub struct Status {
    pub name: String,
    pub display: String,
    pub state: SvcState,
    pub pid: u32,
}

struct Sc(SC_HANDLE);
impl Drop for Sc {
    fn drop(&mut self) {
        unsafe {
            let _ = CloseServiceHandle(self.0);
        }
    }
}

unsafe fn pwstr(p: PWSTR) -> String {
    if p.is_null() { String::new() } else { unsafe { p.to_string().unwrap_or_default() } }
}

/// Splits a double-NUL-terminated multi-string.
unsafe fn multi_sz(p: PWSTR) -> Vec<String> {
    let mut out = Vec::new();
    if p.is_null() {
        return out;
    }
    let mut cur = p.0 as *const u16;
    unsafe {
        loop {
            let mut len = 0usize;
            while *cur.add(len) != 0 {
                len += 1;
            }
            if len == 0 {
                break;
            }
            let s = String::from_utf16_lossy(std::slice::from_raw_parts(cur, len));
            // Group dependencies are prefixed with SC_GROUP_IDENTIFIER ('+').
            out.push(match s.strip_prefix('+') {
                Some(g) => format!("{g} (group)"),
                None => s,
            });
            cur = cur.add(len + 1);
            if out.len() > 256 {
                break;
            }
        }
    }
    out
}

fn manager(access: u32) -> Result<Sc, String> {
    unsafe { OpenSCManagerW(PCWSTR::null(), PCWSTR::null(), access) }.map(Sc).map_err(|e| err_text(&e))
}

fn is_access_denied(e: &windows::core::Error) -> bool {
    e.code().0 as u32 == 0x8007_0005
}

fn err_text(e: &windows::core::Error) -> String {
    if is_access_denied(e) {
        "Access denied. Restart RustTM as administrator (Settings → System → Restart as administrator) to change services."
            .into()
    } else {
        let m = e.message();
        if m.is_empty() { format!("Error 0x{:08X}", e.code().0) } else { m }
    }
}

/// One EnumServicesStatusExW pass: name, display, state, PID for every Win32 service.
pub fn statuses() -> Result<Vec<Status>, String> {
    let scm = manager(SC_MANAGER_CONNECT | SC_MANAGER_ENUMERATE_SERVICE)?;
    enumerate(&scm)
}

fn enumerate(scm: &Sc) -> Result<Vec<Status>, String> {
    let mut needed = 0u32;
    let mut count = 0u32;
    let mut resume = 0u32;
    unsafe {
        let _ = EnumServicesStatusExW(
            scm.0,
            SC_ENUM_PROCESS_INFO,
            SERVICE_WIN32,
            SERVICE_STATE_ALL,
            None,
            &mut needed,
            &mut count,
            Some(&mut resume),
            PCWSTR::null(),
        );
    }
    let mut out = Vec::with_capacity(400);
    // u64 backing keeps the structs properly aligned.
    let mut backing = vec![0u64; (needed as usize + 8192).div_ceil(8)];
    resume = 0;
    loop {
        let buf: &mut [u8] =
            unsafe { std::slice::from_raw_parts_mut(backing.as_mut_ptr() as *mut u8, backing.len() * 8) };
        let r = unsafe {
            EnumServicesStatusExW(
                scm.0,
                SC_ENUM_PROCESS_INFO,
                SERVICE_WIN32,
                SERVICE_STATE_ALL,
                Some(buf),
                &mut needed,
                &mut count,
                Some(&mut resume),
                PCWSTR::null(),
            )
        };
        let items = unsafe {
            std::slice::from_raw_parts(backing.as_ptr() as *const ENUM_SERVICE_STATUS_PROCESSW, count as usize)
        };
        for it in items {
            let st = &it.ServiceStatusProcess;
            out.push(Status {
                name: unsafe { pwstr(it.lpServiceName) },
                display: unsafe { pwstr(it.lpDisplayName) },
                state: SvcState::from_raw(st.dwCurrentState.0),
                pid: st.dwProcessId,
            });
        }
        match r {
            Ok(()) => break,
            Err(_) if resume != 0 => {
                if needed as usize > backing.len() * 8 {
                    backing.resize((needed as usize).div_ceil(8) + 1, 0);
                }
                continue;
            }
            Err(e) => {
                if out.is_empty() {
                    return Err(err_text(&e));
                }
                break;
            }
        }
    }
    Ok(out)
}

/// Full list with configuration + description. Slow-ish (a few hundred ms):
/// call once and on manual refresh, then use [`statuses`].
pub fn list() -> Result<Vec<ServiceInfo>, String> {
    let scm = manager(SC_MANAGER_CONNECT | SC_MANAGER_ENUMERATE_SERVICE)?;
    let st = enumerate(&scm)?;
    let mut out: Vec<ServiceInfo> = st
        .into_iter()
        .map(|s| ServiceInfo { name: s.name, display: s.display, pid: s.pid, state: s.state, ..Default::default() })
        .collect();
    for s in out.iter_mut() {
        fill_config(&scm, s);
    }
    out.sort_by_cached_key(|s| s.name.to_lowercase());
    Ok(out)
}

/// Re-reads one service (after a startup-type change).
pub fn details(name: &str) -> Result<ServiceInfo, String> {
    let scm = manager(SC_MANAGER_CONNECT | SC_MANAGER_ENUMERATE_SERVICE)?;
    let mut s = ServiceInfo { name: name.to_string(), ..Default::default() };
    if let Some(st) = enumerate(&scm)?.into_iter().find(|x| x.name.eq_ignore_ascii_case(name)) {
        s.display = st.display;
        s.state = st.state;
        s.pid = st.pid;
    }
    fill_config(&scm, &mut s);
    Ok(s)
}

fn query_config2(h: &Sc, level: SERVICE_CONFIG) -> Option<Vec<u64>> {
    let mut need = 0u32;
    unsafe {
        let _ = QueryServiceConfig2W(h.0, level, None, &mut need);
    }
    if need == 0 {
        return None;
    }
    let mut b = vec![0u64; (need as usize).div_ceil(8) + 1];
    let bytes: &mut [u8] = unsafe { std::slice::from_raw_parts_mut(b.as_mut_ptr() as *mut u8, need as usize) };
    unsafe { QueryServiceConfig2W(h.0, level, Some(bytes), &mut need) }.ok()?;
    Some(b)
}

fn fill_config(scm: &Sc, s: &mut ServiceInfo) {
    let Ok(h) = (unsafe { OpenServiceW(scm.0, &HSTRING::from(s.name.as_str()), SERVICE_QUERY_CONFIG) }) else {
        return;
    };
    let h = Sc(h);
    let mut need = 0u32;
    unsafe {
        let _ = QueryServiceConfigW(h.0, None, 0, &mut need);
    }
    if need > 0 {
        let mut b = vec![0u64; (need as usize).div_ceil(8) + 1];
        let p = b.as_mut_ptr() as *mut QUERY_SERVICE_CONFIGW;
        if unsafe { QueryServiceConfigW(h.0, Some(p), need, &mut need) }.is_ok() {
            let cfg = unsafe { &*p };
            s.start_type = match cfg.dwStartType {
                x if x == SERVICE_AUTO_START => StartType::Auto,
                x if x == SERVICE_DEMAND_START => StartType::Manual,
                x if x == SERVICE_DISABLED => StartType::Disabled,
                x if x == SERVICE_BOOT_START => StartType::Boot,
                x if x == SERVICE_SYSTEM_START => StartType::System,
                _ => StartType::Unknown,
            };
            s.binary_path = unsafe { pwstr(cfg.lpBinaryPathName) };
            s.account = unsafe { pwstr(cfg.lpServiceStartName) };
            s.dependencies = unsafe { multi_sz(cfg.lpDependencies) };
            let load_group = unsafe { pwstr(cfg.lpLoadOrderGroup) };
            s.group = svchost_group(&s.binary_path).unwrap_or(load_group);
            if s.display.is_empty() {
                s.display = unsafe { pwstr(cfg.lpDisplayName) };
            }
        }
    }
    if s.start_type == StartType::Auto
        && let Some(b) = query_config2(&h, SERVICE_CONFIG_DELAYED_AUTO_START_INFO)
    {
        let d = unsafe { &*(b.as_ptr() as *const SERVICE_DELAYED_AUTO_START_INFO) };
        if d.fDelayedAutostart.as_bool() {
            s.start_type = StartType::AutoDelayed;
        }
    }
    if let Some(b) = query_config2(&h, SERVICE_CONFIG_TRIGGER_INFO) {
        let t = unsafe { &*(b.as_ptr() as *const SERVICE_TRIGGER_INFO) };
        s.trigger = t.cTriggers > 0;
    }
    if let Some(b) = query_config2(&h, SERVICE_CONFIG_DESCRIPTION) {
        let d = unsafe { &*(b.as_ptr() as *const SERVICE_DESCRIPTIONW) };
        s.description = unsafe { pwstr(d.lpDescription) };
    }
}

/// `C:\Windows\system32\svchost.exe -k netsvcs -p` → `netsvcs`.
fn svchost_group(path: &str) -> Option<String> {
    let lower = path.to_ascii_lowercase();
    if !lower.contains("svchost.exe") {
        return None;
    }
    let i = lower.find(" -k ")?;
    path[i + 4..].split_whitespace().next().map(str::to_string)
}

fn open_service(name: &str, access: u32) -> Result<(Sc, Sc), String> {
    let scm = manager(SC_MANAGER_CONNECT)?;
    let h = unsafe { OpenServiceW(scm.0, &HSTRING::from(name), access) }.map_err(|e| err_text(&e))?;
    Ok((scm, Sc(h)))
}

pub fn start(name: &str) -> Result<(), String> {
    let (_scm, h) = open_service(name, SERVICE_START)?;
    unsafe { StartServiceW(h.0, None) }.map_err(|e| err_text(&e))
}

pub fn stop(name: &str) -> Result<(), String> {
    let (_scm, h) = open_service(name, SERVICE_STOP | SERVICE_QUERY_STATUS)?;
    let mut st = SERVICE_STATUS::default();
    unsafe { ControlService(h.0, SERVICE_CONTROL_STOP, &mut st) }.map_err(|e| err_text(&e))
}

pub fn restart(name: &str) -> Result<(), String> {
    stop(name)?;
    let (_scm, h) = open_service(name, SERVICE_QUERY_STATUS)?;
    let t0 = Instant::now();
    loop {
        let mut st = SERVICE_STATUS::default();
        unsafe { QueryServiceStatus(h.0, &mut st) }.map_err(|e| err_text(&e))?;
        if st.dwCurrentState == SERVICE_STOPPED {
            break;
        }
        if t0.elapsed() > Duration::from_secs(20) {
            return Err(format!("{name} did not stop within 20 s"));
        }
        std::thread::sleep(Duration::from_millis(250));
    }
    start(name)
}

/// Changes the startup type (needs administrator rights).
pub fn set_start_type(name: &str, t: StartType) -> Result<(), String> {
    let raw: SERVICE_START_TYPE = match t {
        StartType::Auto | StartType::AutoDelayed => SERVICE_AUTO_START,
        StartType::Manual => SERVICE_DEMAND_START,
        StartType::Disabled => SERVICE_DISABLED,
        _ => return Err("Unsupported startup type".into()),
    };
    let (_scm, h) = open_service(name, SERVICE_CHANGE_CONFIG | SERVICE_QUERY_CONFIG)?;
    unsafe {
        ChangeServiceConfigW(
            h.0,
            ENUM_SERVICE_TYPE(SERVICE_NO_CHANGE),
            raw,
            SERVICE_ERROR(SERVICE_NO_CHANGE),
            PCWSTR::null(),
            PCWSTR::null(),
            None,
            PCWSTR::null(),
            PCWSTR::null(),
            PCWSTR::null(),
            PCWSTR::null(),
        )
    }
    .map_err(|e| err_text(&e))?;
    if matches!(t, StartType::Auto | StartType::AutoDelayed) {
        let info = SERVICE_DELAYED_AUTO_START_INFO { fDelayedAutostart: BOOL::from(t == StartType::AutoDelayed) };
        let r = unsafe {
            ChangeServiceConfig2W(
                h.0,
                SERVICE_CONFIG_DELAYED_AUTO_START_INFO,
                Some(&info as *const SERVICE_DELAYED_AUTO_START_INFO as *const core::ffi::c_void),
            )
        };
        // Some services refuse the delayed flag; only an error if it was asked for.
        if let Err(e) = r
            && t == StartType::AutoDelayed
        {
            return Err(format!("Set to Automatic, but delayed start was refused: {}", err_text(&e)));
        }
    }
    Ok(())
}
