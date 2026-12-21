//! Closing a running RustTM before its files are replaced.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use windows::Win32::Foundation::{CloseHandle, HWND, LPARAM, WPARAM};
use windows::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW, TH32CS_SNAPPROCESS,
};
use windows::Win32::System::Threading::{
    OpenProcess, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SYNCHRONIZE, PROCESS_TERMINATE,
    QueryFullProcessImageNameW, TerminateProcess, WaitForSingleObject,
};
use windows::Win32::UI::WindowsAndMessaging::{
    EnumWindows, FindWindowW, GetWindowTextW, GetWindowThreadProcessId, PostMessageW, RegisterWindowMessageW,
    WM_CLOSE,
};
use windows::core::{BOOL, PCWSTR, PWSTR, w};

/// The background companion's hidden window and command message (src/sys/companion.rs).
const COMPANION_CLASS: PCWSTR = w!("RustTM.Companion");
const COMPANION_MESSAGE: PCWSTR = w!("RustTM.Companion.Command");
const COMPANION_EXIT: usize = 8;

fn image_path(pid: u32) -> Option<PathBuf> {
    unsafe {
        let h = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
        let mut buf = vec![0u16; 1024];
        let mut len = buf.len() as u32;
        let r = QueryFullProcessImageNameW(h, PROCESS_NAME_WIN32, PWSTR(buf.as_mut_ptr()), &mut len);
        let _ = CloseHandle(h);
        r.ok()?;
        Some(PathBuf::from(String::from_utf16_lossy(&buf[..len as usize])))
    }
}

fn is_rusttm(p: &Path) -> bool {
    p.file_name().is_some_and(|n| n.eq_ignore_ascii_case("rusttm.exe"))
}

fn in_dir(p: &Path, dir: &Path) -> bool {
    p.parent().is_some_and(|d| d.as_os_str().eq_ignore_ascii_case(dir.as_os_str()))
}

/// PIDs of every running rusttm.exe whose file is in `dir`.
fn running_in(dir: &Path) -> Vec<u32> {
    let mut out = Vec::new();
    unsafe {
        let Ok(snap) = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) else { return out };
        let mut e = PROCESSENTRY32W { dwSize: std::mem::size_of::<PROCESSENTRY32W>() as u32, ..Default::default() };
        let mut ok = Process32FirstW(snap, &mut e).is_ok();
        while ok {
            let len = e.szExeFile.iter().position(|&c| c == 0).unwrap_or(e.szExeFile.len());
            let name = String::from_utf16_lossy(&e.szExeFile[..len]);
            if name.eq_ignore_ascii_case("rusttm.exe")
                && let Some(p) = image_path(e.th32ProcessID)
                && in_dir(&p, dir)
            {
                out.push(e.th32ProcessID);
            }
            ok = Process32NextW(snap, &mut e).is_ok();
        }
        let _ = CloseHandle(snap);
    }
    out
}

unsafe extern "system" fn close_main_window(hwnd: HWND, _: LPARAM) -> BOOL {
    let mut title = [0u16; 256];
    let n = unsafe { GetWindowTextW(hwnd, &mut title) };
    // Never trust the returned length beyond our buffer.
    let n = (n.max(0) as usize).min(title.len());
    if n > 0 && String::from_utf16_lossy(&title[..n]) == "RustTM" {
        let mut pid = 0u32;
        unsafe { GetWindowThreadProcessId(hwnd, Some(&mut pid)) };
        // Only RustTM's own window (a File Explorer window on a folder named "RustTM" has the
        // same title).
        if image_path(pid).as_deref().is_some_and(is_rusttm) {
            let _ = unsafe { PostMessageW(Some(hwnd), WM_CLOSE, WPARAM(0), LPARAM(0)) };
        }
    }
    BOOL(1)
}

/// Politely close RustTM's window and the background companion (any copy), then end copies
/// running from `dir` that are still there after a few seconds. Returns how many could not
/// be ended (e.g. an elevated RustTM) — their files are moved aside instead.
pub fn close_running(dir: &Path) -> usize {
    unsafe {
        if let Ok(companion) = FindWindowW(COMPANION_CLASS, PCWSTR::null()) {
            let msg = RegisterWindowMessageW(COMPANION_MESSAGE);
            if msg != 0 {
                let _ = PostMessageW(Some(companion), msg, WPARAM(COMPANION_EXIT), LPARAM(0));
            }
        }
        let _ = EnumWindows(Some(close_main_window), LPARAM(0));
    }
    let start = Instant::now();
    while start.elapsed() < Duration::from_secs(5) {
        if running_in(dir).is_empty() {
            return 0;
        }
        std::thread::sleep(Duration::from_millis(150));
    }
    let mut stuck = 0;
    for pid in running_in(dir) {
        unsafe {
            match OpenProcess(PROCESS_TERMINATE | PROCESS_SYNCHRONIZE, false, pid) {
                Ok(h) => {
                    let _ = TerminateProcess(h, 1);
                    let _ = WaitForSingleObject(h, 3000);
                    let _ = CloseHandle(h);
                }
                Err(_) => stuck += 1,
            }
        }
    }
    stuck
}
