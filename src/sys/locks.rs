//! "What's locking this?": which processes have a file or folder open.
//!
//! Two sources, merged per process:
//! - the kernel's own list of processes using each file / directory handle
//!   (`NtQueryInformationFile(FileProcessIdsUsingFileInformation)`), which also gives the
//!   exact file and catches folders kept open (Explorer windows, a console's current directory);
//! - the Restart Manager (`RmGetList`), the same API installers use, which adds the friendly app
//!   name, whether it's a windowed app / service / Explorer / critical process.
//!
//! Plus programs whose exe lives inside the folder.

use std::collections::{BTreeMap, HashMap};
use std::ffi::c_void;
use std::os::windows::ffi::OsStrExt;
use std::os::windows::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::time::Duration;

use windows::Win32::Foundation::{CloseHandle, ERROR_MORE_DATA, ERROR_SUCCESS, HANDLE, HWND, LPARAM, WAIT_OBJECT_0, WPARAM};
use windows::Win32::Storage::FileSystem::{
    CreateFileW, FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT, FILE_READ_ATTRIBUTES, FILE_SHARE_DELETE,
    FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING,
};
use windows::Win32::System::RestartManager::{
    CCH_RM_SESSION_KEY, RM_APP_TYPE, RM_PROCESS_INFO, RmConsole, RmCritical, RmEndSession, RmExplorer, RmGetList,
    RmMainWindow, RmOtherWindow, RmRegisterResources, RmService, RmStartSession,
};
use windows::Win32::System::Threading::{
    GetExitCodeProcess, OpenProcess, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SYNCHRONIZE,
    QueryFullProcessImageNameW, WaitForSingleObject,
};
use windows::Win32::UI::WindowsAndMessaging::{
    EnumWindows, GW_OWNER, GetWindow, GetWindowThreadProcessId, IsWindowVisible, PostMessageW, WM_CLOSE,
};
use windows::core::{BOOL, PCWSTR, PWSTR};

/// Most files registered / queried in a folder.
const MAX_FILES: usize = 4000;
const MAX_DIRS: usize = 1500;
/// Restart Manager gets slow with huge lists; the kernel query covers the rest.
const MAX_RM_FILES: usize = 1000;
const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum AppKind {
    /// Has a main window.
    Window,
    /// Has some other window.
    OtherWindow,
    Explorer,
    Console,
    Service,
    Background,
    /// Windows needs it (ending it would restart / crash Windows).
    Critical,
}

impl AppKind {
    pub fn label(self) -> &'static str {
        match self {
            AppKind::Window | AppKind::OtherWindow => "App",
            AppKind::Explorer => "Windows Explorer",
            AppKind::Console => "Console",
            AppKind::Service => "Service",
            AppKind::Background => "Background",
            AppKind::Critical => "Critical system process",
        }
    }
    fn from_rm(t: RM_APP_TYPE) -> Self {
        const MAP: [(RM_APP_TYPE, AppKind); 6] = [
            (RmMainWindow, AppKind::Window),
            (RmOtherWindow, AppKind::OtherWindow),
            (RmService, AppKind::Service),
            (RmExplorer, AppKind::Explorer),
            (RmConsole, AppKind::Console),
            (RmCritical, AppKind::Critical),
        ];
        MAP.iter().find(|(k, _)| *k == t).map(|(_, v)| *v).unwrap_or(AppKind::Background)
    }
}

#[derive(Clone, Debug)]
pub struct Locker {
    pub pid: u32,
    /// Exe file name ("WINWORD.EXE").
    pub name: String,
    pub exe: Option<PathBuf>,
    /// Restart Manager's friendly name (window title / service display name), may be empty.
    pub app_name: String,
    /// Service short name when it's a service.
    pub service: String,
    pub kind: AppKind,
    /// Files / folders it has open (empty = Restart Manager knows it uses one but not which).
    pub files: Vec<PathBuf>,
    /// The program itself is stored inside the scanned folder.
    pub runs_from_inside: bool,
}

#[derive(Clone, Debug)]
pub struct ScanResult {
    pub target: PathBuf,
    pub is_dir: bool,
    /// Files + folders checked.
    pub checked: usize,
    /// Folder had more than we check.
    pub truncated: bool,
    pub lockers: Vec<Locker>,
    /// Some processes couldn't be inspected (run as administrator to see everything).
    pub partial: bool,
}

fn wide(p: &Path) -> Vec<u16> {
    p.as_os_str().encode_wide().chain(std::iter::once(0)).collect()
}

// ---------------- kernel: who has this handle open ----------------

#[repr(C)]
struct IoStatusBlock {
    status: usize,
    info: usize,
}

#[link(name = "ntdll")]
unsafe extern "system" {
    fn NtQueryInformationFile(h: HANDLE, iosb: *mut IoStatusBlock, buf: *mut c_void, len: u32, class: u32) -> i32;
}

#[link(name = "kernel32")]
unsafe extern "system" {
    fn K32EnumProcesses(pids: *mut u32, cb: u32, needed: *mut u32) -> BOOL;
}

const FILE_PROCESS_IDS_USING_FILE_INFORMATION: u32 = 47;
const STATUS_INFO_LENGTH_MISMATCH: i32 = 0xC000_0004_u32 as i32;

/// PIDs that have `path` open. Works on locked files: only attribute access is requested.
fn pids_using(path: &Path) -> Option<Vec<u32>> {
    let name = wide(path);
    let h = unsafe {
        CreateFileW(
            PCWSTR(name.as_ptr()),
            FILE_READ_ATTRIBUTES.0,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            None,
            OPEN_EXISTING,
            FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT,
            None,
        )
    }
    .ok()?;
    let mut buf: Vec<usize> = vec![0; 512];
    let out = loop {
        let mut iosb = IoStatusBlock { status: 0, info: 0 };
        let st = unsafe {
            NtQueryInformationFile(
                h,
                &mut iosb,
                buf.as_mut_ptr() as *mut c_void,
                (buf.len() * std::mem::size_of::<usize>()) as u32,
                FILE_PROCESS_IDS_USING_FILE_INFORMATION,
            )
        };
        if st == STATUS_INFO_LENGTH_MISMATCH && buf.len() < 1 << 17 {
            buf = vec![0; buf.len() * 4];
            continue;
        }
        if st < 0 {
            break None;
        }
        // struct { ULONG count; ULONG_PTR pids[]; } — count sits in the first pointer-sized slot.
        let n = (buf[0] as u32) as usize;
        break Some(buf.iter().skip(1).take(n.min(buf.len() - 1)).map(|&p| p as u32).collect());
    };
    unsafe {
        let _ = CloseHandle(h);
    }
    out
}

// ---------------- Restart Manager ----------------

struct RmInfo {
    app_name: String,
    service: String,
    kind: AppKind,
}

fn utf16_str(buf: &[u16]) -> String {
    let n = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    String::from_utf16_lossy(&buf[..n])
}

fn restart_manager(files: &[PathBuf]) -> HashMap<u32, RmInfo> {
    let mut out = HashMap::new();
    if files.is_empty() {
        return out;
    }
    let mut session = 0u32;
    let mut key = [0u16; CCH_RM_SESSION_KEY as usize + 1];
    if unsafe { RmStartSession(&mut session, None, PWSTR(key.as_mut_ptr())) } != ERROR_SUCCESS {
        return out;
    }
    let names: Vec<Vec<u16>> = files.iter().take(MAX_RM_FILES).map(|p| wide(p)).collect();
    let ptrs: Vec<PCWSTR> = names.iter().map(|n| PCWSTR(n.as_ptr())).collect();
    if unsafe { RmRegisterResources(session, Some(&ptrs), None, None) } == ERROR_SUCCESS {
        let mut infos: Vec<RM_PROCESS_INFO> = Vec::new();
        for _ in 0..4 {
            let mut needed = 0u32;
            let mut count = infos.len() as u32;
            let mut reasons = 0u32;
            let ptr = if infos.is_empty() { None } else { Some(infos.as_mut_ptr()) };
            let r = unsafe { RmGetList(session, &mut needed, &mut count, ptr, &mut reasons) };
            if r == ERROR_MORE_DATA {
                infos = vec![unsafe { std::mem::zeroed() }; needed as usize + 4];
                continue;
            }
            if r == ERROR_SUCCESS {
                for i in infos.iter().take(count as usize) {
                    out.insert(
                        i.Process.dwProcessId,
                        RmInfo {
                            app_name: utf16_str(&i.strAppName),
                            service: utf16_str(&i.strServiceShortName),
                            kind: AppKind::from_rm(i.ApplicationType),
                        },
                    );
                }
            }
            break;
        }
    }
    unsafe {
        let _ = RmEndSession(session);
    }
    out
}

// ---------------- processes ----------------

/// Full exe path of a process (None if it's gone or we may not look).
pub fn process_exe(pid: u32) -> Option<PathBuf> {
    unsafe {
        let h = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
        let mut buf = [0u16; 1024];
        let mut len = buf.len() as u32;
        let r = QueryFullProcessImageNameW(h, PROCESS_NAME_WIN32, PWSTR(buf.as_mut_ptr()), &mut len);
        let _ = CloseHandle(h);
        r.ok()?;
        Some(PathBuf::from(String::from_utf16_lossy(&buf[..len as usize])))
    }
}

fn all_pids() -> Vec<u32> {
    let mut pids = vec![0u32; 4096];
    let mut needed = 0u32;
    let ok = unsafe { K32EnumProcesses(pids.as_mut_ptr(), (pids.len() * 4) as u32, &mut needed) };
    if !ok.as_bool() {
        return Vec::new();
    }
    pids.truncate(needed as usize / 4);
    pids
}

/// Is `p` inside folder `dir` (or equal to it)? Case-insensitive, component-wise.
fn inside(p: &Path, dir: &Path) -> bool {
    let mut a = p.components();
    for d in dir.components() {
        match a.next() {
            Some(c) if c.as_os_str().eq_ignore_ascii_case(d.as_os_str()) => {}
            _ => return false,
        }
    }
    true
}

/// Wait until the process has exited (handles are released then). True if it did.
pub fn wait_exit(pid: u32, wait: Duration) -> bool {
    unsafe {
        let Ok(h) = OpenProcess(PROCESS_SYNCHRONIZE, false, pid) else { return !is_alive(pid) };
        let r = WaitForSingleObject(h, wait.as_millis().min(60_000) as u32);
        let _ = CloseHandle(h);
        r == WAIT_OBJECT_0
    }
}

pub fn is_alive(pid: u32) -> bool {
    unsafe {
        let Ok(h) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) else { return false };
        let mut code = 0u32;
        let ok = GetExitCodeProcess(h, &mut code).is_ok();
        let _ = CloseHandle(h);
        ok && code == 259 // STILL_ACTIVE
    }
}

// ---------------- scan ----------------

fn is_reparse(m: &std::fs::Metadata) -> bool {
    m.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
}

/// Files and folders to check (breadth-first, no reparse points followed).
fn collect(root: &Path) -> (Vec<PathBuf>, Vec<PathBuf>, bool) {
    let mut files = Vec::new();
    let mut dirs = vec![root.to_path_buf()];
    let mut truncated = false;
    let mut i = 0;
    while i < dirs.len() {
        let Ok(rd) = std::fs::read_dir(&dirs[i]) else {
            i += 1;
            continue;
        };
        for e in rd.flatten() {
            let Ok(m) = e.metadata() else { continue };
            if is_reparse(&m) {
                continue;
            }
            if m.is_dir() {
                if dirs.len() < MAX_DIRS {
                    dirs.push(e.path());
                } else {
                    truncated = true;
                }
            } else if files.len() < MAX_FILES {
                files.push(e.path());
            } else {
                truncated = true;
            }
        }
        if truncated && files.len() >= MAX_FILES && dirs.len() >= MAX_DIRS {
            break;
        }
        i += 1;
    }
    (files, dirs, truncated)
}

/// Find everything that has `target` (a file or folder) open. Blocking — run on a worker.
pub fn scan(target: &Path) -> Result<ScanResult, String> {
    let meta = std::fs::symlink_metadata(target).map_err(|e| match e.kind() {
        std::io::ErrorKind::NotFound => format!("{} doesn't exist.", target.display()),
        _ => format!("Can't open {}: {e}", target.display()),
    })?;
    let target = target.canonicalize().map(strip_verbatim).unwrap_or_else(|_| target.to_path_buf());
    let is_dir = meta.is_dir();
    let (files, dirs, truncated) = if is_dir { collect(&target) } else { (vec![target.clone()], Vec::new(), false) };
    let me = std::process::id();

    // pid -> files it has open
    let mut using: BTreeMap<u32, Vec<PathBuf>> = BTreeMap::new();
    for p in files.iter().chain(dirs.iter()) {
        if let Some(pids) = pids_using(p) {
            for pid in pids {
                if pid != me && pid != 0 {
                    using.entry(pid).or_default().push(p.clone());
                }
            }
        }
    }
    let rm = restart_manager(&files);
    for pid in rm.keys() {
        if *pid != me {
            using.entry(*pid).or_default();
        }
    }

    // Programs stored inside the folder.
    let mut exes: HashMap<u32, PathBuf> = HashMap::new();
    let mut partial = false;
    let mut runs_inside: Vec<u32> = Vec::new();
    for pid in all_pids() {
        if pid == 0 || pid == 4 {
            continue;
        }
        match process_exe(pid) {
            Some(exe) => {
                if is_dir && inside(&exe, &target) {
                    runs_inside.push(pid);
                    using.entry(pid).or_default();
                }
                exes.insert(pid, exe);
            }
            None => {
                if using.contains_key(&pid) {
                    partial = true;
                }
            }
        }
    }

    // Processes with a real app window (for ones Restart Manager didn't describe).
    let windows = super::winutil::app_windows();
    let mut lockers: Vec<Locker> = using
        .into_iter()
        .map(|(pid, mut files)| {
            files.sort();
            files.dedup();
            let exe = exes.get(&pid).cloned();
            let name = exe
                .as_deref()
                .and_then(|e| e.file_name())
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_else(|| if pid == 4 { "System".into() } else { format!("PID {pid}") });
            let info = rm.get(&pid);
            let mut kind = info.map(|i| i.kind).unwrap_or(AppKind::Background);
            if kind == AppKind::Background && windows.contains_key(&pid) {
                kind = AppKind::Window;
            }
            if name.eq_ignore_ascii_case("explorer.exe") {
                kind = AppKind::Explorer;
            }
            if super::proc_ops::is_protected(pid, &name) {
                kind = AppKind::Critical;
            }
            let runs_from_inside = runs_inside.contains(&pid);
            if runs_from_inside && files.is_empty()
                && let Some(e) = &exe
            {
                files.push(e.clone());
            }
            Locker {
                pid,
                name,
                exe,
                app_name: info.map(|i| i.app_name.clone()).unwrap_or_default(),
                service: info.map(|i| i.service.clone()).unwrap_or_default(),
                kind,
                files,
                runs_from_inside,
            }
        })
        .collect();
    lockers.sort_by(|a, b| a.kind.cmp(&b.kind).then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase())));

    Ok(ScanResult { target, is_dir, checked: files.len() + dirs.len(), truncated, lockers, partial })
}

/// `\\?\C:\x` → `C:\x` (canonicalize adds the verbatim prefix).
fn strip_verbatim(p: PathBuf) -> PathBuf {
    let s = p.to_string_lossy();
    if let Some(rest) = s.strip_prefix(r"\\?\UNC\") {
        return PathBuf::from(format!(r"\\{rest}"));
    }
    if let Some(rest) = s.strip_prefix(r"\\?\") {
        return PathBuf::from(rest);
    }
    p
}

// ---------------- closing ----------------

/// Ask a program to close (like clicking its X): WM_CLOSE to its visible top-level windows, then
/// wait up to `wait`. Ok(true) = it exited; Ok(false) = still running (probably asking to save).
pub fn close_gracefully(pid: u32, wait: Duration) -> Result<bool, String> {
    struct Ctx {
        pid: u32,
        windows: Vec<isize>,
    }
    unsafe extern "system" fn cb(hwnd: HWND, lparam: LPARAM) -> BOOL {
        unsafe {
            let c = &mut *(lparam.0 as *mut Ctx);
            let mut pid = 0u32;
            GetWindowThreadProcessId(hwnd, Some(&mut pid));
            let owned = GetWindow(hwnd, GW_OWNER).map(|h| !h.is_invalid()).unwrap_or(false);
            if pid == c.pid && IsWindowVisible(hwnd).as_bool() && !owned {
                c.windows.push(hwnd.0 as isize);
            }
            BOOL(1)
        }
    }
    let mut c = Ctx { pid, windows: Vec::new() };
    unsafe {
        let _ = EnumWindows(Some(cb), LPARAM(&mut c as *mut Ctx as isize));
    }
    if c.windows.is_empty() {
        return Err("It has no window to close. Use “End process” instead.".into());
    }
    let posted = c
        .windows
        .iter()
        .filter(|h| unsafe { PostMessageW(Some(HWND(**h as *mut c_void)), WM_CLOSE, WPARAM(0), LPARAM(0)) }.is_ok())
        .count();
    if posted == 0 {
        // Windows blocks messages to apps running as administrator from a normal app.
        return Err("Access denied — it runs as administrator. Use “Retry as administrator”.".into());
    }
    let ms = wait.as_millis().min(60_000) as u32;
    unsafe {
        if let Ok(h) = OpenProcess(PROCESS_SYNCHRONIZE, false, pid) {
            let r = WaitForSingleObject(h, ms);
            let _ = CloseHandle(h);
            return Ok(r == WAIT_OBJECT_0);
        }
    }
    std::thread::sleep(wait);
    Ok(!is_alive(pid))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn inside_works() {
        assert!(inside(Path::new(r"C:\Games\X\a.exe"), Path::new(r"c:\games")));
        assert!(!inside(Path::new(r"C:\GamesX\a.exe"), Path::new(r"C:\Games")));
        assert_eq!(strip_verbatim(PathBuf::from(r"\\?\C:\a")), PathBuf::from(r"C:\a"));
    }
}
