//! Actions on processes: end, suspend/resume, priority, efficiency mode.

use std::ffi::c_void;

use windows::Win32::Foundation::{CloseHandle, HANDLE};
use windows::Win32::System::Threading::{
    ABOVE_NORMAL_PRIORITY_CLASS, BELOW_NORMAL_PRIORITY_CLASS, GetPriorityClass, GetProcessAffinityMask,
    GetProcessInformation, HIGH_PRIORITY_CLASS, IDLE_PRIORITY_CLASS, NORMAL_PRIORITY_CLASS,
    OpenProcess, PROCESS_ACCESS_RIGHTS, PROCESS_CREATION_FLAGS,
    PROCESS_POWER_THROTTLING_CURRENT_VERSION, PROCESS_POWER_THROTTLING_EXECUTION_SPEED,
    PROCESS_POWER_THROTTLING_STATE, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SET_INFORMATION,
    PROCESS_SUSPEND_RESUME, PROCESS_TERMINATE, ProcessPowerThrottling, REALTIME_PRIORITY_CLASS,
    SetPriorityClass, SetProcessAffinityMask, SetProcessInformation, TerminateProcess,
};

#[link(name = "ntdll")]
unsafe extern "system" {
    fn NtSuspendProcess(handle: HANDLE) -> i32;
    fn NtResumeProcess(handle: HANDLE) -> i32;
}

/// Processes that must never be ended from here (ending them crashes Windows).
const CRITICAL: &[&str] = &[
    "system",
    "system idle process",
    "idle",
    "registry",
    "memory compression",
    "secure system",
    "smss.exe",
    "csrss.exe",
    "wininit.exe",
    "winlogon.exe",
    "services.exe",
    "lsass.exe",
    "lsaiso.exe",
    "fontdrvhost.exe",
];

pub fn is_protected(pid: u32, name: &str) -> bool {
    pid == 0 || pid == 4 || pid == std::process::id() || CRITICAL.contains(&name.to_ascii_lowercase().as_str())
}

struct Handle(HANDLE);
impl Drop for Handle {
    fn drop(&mut self) {
        unsafe {
            let _ = CloseHandle(self.0);
        }
    }
}

fn open(pid: u32, access: PROCESS_ACCESS_RIGHTS) -> Result<Handle, String> {
    unsafe { OpenProcess(access, false, pid) }.map(Handle).map_err(|e| friendly(e.message(), pid))
}

fn friendly(msg: String, pid: u32) -> String {
    if msg.to_lowercase().contains("access is denied") {
        format!("Access denied for PID {pid}. Restart RustTM as administrator to manage this process.")
    } else {
        format!("PID {pid}: {msg}")
    }
}

pub fn kill(pid: u32) -> Result<(), String> {
    let h = open(pid, PROCESS_TERMINATE)?;
    unsafe { TerminateProcess(h.0, 1) }.map_err(|e| friendly(e.message(), pid))?;
    super::taskbar::rescue();
    Ok(())
}

pub fn suspend(pid: u32) -> Result<(), String> {
    let h = open(pid, PROCESS_SUSPEND_RESUME)?;
    let st = unsafe { NtSuspendProcess(h.0) };
    if st < 0 { Err(format!("PID {pid}: suspend failed (NTSTATUS 0x{st:08X})")) } else { Ok(()) }
}

pub fn resume(pid: u32) -> Result<(), String> {
    let h = open(pid, PROCESS_SUSPEND_RESUME)?;
    let st = unsafe { NtResumeProcess(h.0) };
    if st < 0 { Err(format!("PID {pid}: resume failed (NTSTATUS 0x{st:08X})")) } else { Ok(()) }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Priority {
    Idle,
    BelowNormal,
    Normal,
    AboveNormal,
    High,
    Realtime,
}

impl Priority {
    pub const ALL: [Priority; 6] = [
        Priority::Realtime,
        Priority::High,
        Priority::AboveNormal,
        Priority::Normal,
        Priority::BelowNormal,
        Priority::Idle,
    ];
    pub fn label(self) -> &'static str {
        match self {
            Priority::Idle => "Low",
            Priority::BelowNormal => "Below normal",
            Priority::Normal => "Normal",
            Priority::AboveNormal => "Above normal",
            Priority::High => "High",
            Priority::Realtime => "Realtime",
        }
    }
    fn flag(self) -> PROCESS_CREATION_FLAGS {
        match self {
            Priority::Idle => IDLE_PRIORITY_CLASS,
            Priority::BelowNormal => BELOW_NORMAL_PRIORITY_CLASS,
            Priority::Normal => NORMAL_PRIORITY_CLASS,
            Priority::AboveNormal => ABOVE_NORMAL_PRIORITY_CLASS,
            Priority::High => HIGH_PRIORITY_CLASS,
            Priority::Realtime => REALTIME_PRIORITY_CLASS,
        }
    }
    fn from_raw(v: u32) -> Option<Self> {
        Priority::ALL.into_iter().find(|p| p.flag().0 == v)
    }
}

pub fn get_priority(pid: u32) -> Option<Priority> {
    let h = open(pid, PROCESS_QUERY_LIMITED_INFORMATION).ok()?;
    Priority::from_raw(unsafe { GetPriorityClass(h.0) })
}

pub fn set_priority(pid: u32, p: Priority) -> Result<(), String> {
    let h = open(pid, PROCESS_SET_INFORMATION)?;
    unsafe { SetPriorityClass(h.0, p.flag()) }.map_err(|e| friendly(e.message(), pid))
}

/// Efficiency mode = EcoQoS power throttling + low priority (same as Task Manager).
pub fn set_efficiency(pid: u32, on: bool) -> Result<(), String> {
    let h = open(pid, PROCESS_SET_INFORMATION | PROCESS_QUERY_LIMITED_INFORMATION)?;
    let state = PROCESS_POWER_THROTTLING_STATE {
        Version: PROCESS_POWER_THROTTLING_CURRENT_VERSION,
        ControlMask: PROCESS_POWER_THROTTLING_EXECUTION_SPEED,
        StateMask: if on { PROCESS_POWER_THROTTLING_EXECUTION_SPEED } else { 0 },
    };
    unsafe {
        SetProcessInformation(
            h.0,
            ProcessPowerThrottling,
            &state as *const _ as *const c_void,
            std::mem::size_of::<PROCESS_POWER_THROTTLING_STATE>() as u32,
        )
    }
    .map_err(|e| friendly(e.message(), pid))?;
    let prio = if on { IDLE_PRIORITY_CLASS } else { NORMAL_PRIORITY_CLASS };
    unsafe { SetPriorityClass(h.0, prio) }.map_err(|e| friendly(e.message(), pid))
}

pub fn get_efficiency(pid: u32) -> Option<bool> {
    let h = open(pid, PROCESS_QUERY_LIMITED_INFORMATION).ok()?;
    let mut state = PROCESS_POWER_THROTTLING_STATE {
        Version: PROCESS_POWER_THROTTLING_CURRENT_VERSION,
        ControlMask: 0,
        StateMask: 0,
    };
    unsafe {
        GetProcessInformation(
            h.0,
            ProcessPowerThrottling,
            &mut state as *mut _ as *mut c_void,
            std::mem::size_of::<PROCESS_POWER_THROTTLING_STATE>() as u32,
        )
    }
    .ok()?;
    Some(state.StateMask & PROCESS_POWER_THROTTLING_EXECUTION_SPEED != 0)
}

/// (process mask, system mask) — one bit per logical CPU.
pub fn get_affinity(pid: u32) -> Option<(usize, usize)> {
    let h = open(pid, PROCESS_QUERY_LIMITED_INFORMATION).ok()?;
    let (mut p, mut s) = (0usize, 0usize);
    unsafe { GetProcessAffinityMask(h.0, &mut p, &mut s) }.ok()?;
    Some((p, s))
}

pub fn set_affinity(pid: u32, mask: usize) -> Result<(), String> {
    if mask == 0 {
        return Err("Pick at least one processor.".into());
    }
    let h = open(pid, PROCESS_SET_INFORMATION)?;
    unsafe { SetProcessAffinityMask(h.0, mask) }.map_err(|e| friendly(e.message(), pid))
}
