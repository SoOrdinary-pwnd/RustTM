//! Single instance. A second launch hands its request (`--page`, `--locks`) to the running
//! window over WM_COPYDATA and brings it to the front.
//!
//! The running instance listens on a hidden message-only window ("RustTM.Instance") on its
//! own thread, so this works without touching the egui/winit window. The listener accepts the
//! message from non-elevated senders too (an elevated RustTM still gets Explorer's
//! "What's locking this?"); the only things a message can do are switch page and start a
//! read-only scan.

use std::ffi::c_void;

use windows::Win32::Foundation::{CloseHandle, ERROR_ALREADY_EXISTS, GetLastError, HANDLE, HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Threading::CreateMutexW;
use windows::Win32::UI::WindowsAndMessaging::{
    ChangeWindowMessageFilterEx, CreateWindowExW, DefWindowProcW, DispatchMessageW, FindWindowExW, FindWindowW,
    GetMessageW, GetWindowThreadProcessId, HWND_MESSAGE, IsIconic, MSG, MSGFLT_ALLOW, RegisterClassW, SMTO_ABORTIFHUNG,
    SW_RESTORE, SW_SHOW, SendMessageTimeoutW, SetForegroundWindow, ShowWindow, TranslateMessage, WINDOW_EX_STYLE,
    WINDOW_STYLE, WM_COPYDATA, WNDCLASSW,
};
use windows::core::{PCWSTR, w};

use super::launch_args;

const LISTENER_CLASS: PCWSTR = w!("RustTM.Instance");
/// "RTM1": identifies our WM_COPYDATA payload.
const COPYDATA_MAGIC: usize = 0x5254_4D31;
const MAX_PAYLOAD: u32 = 64 * 1024;

#[repr(C)]
struct CopyData {
    dw_data: usize,
    cb_data: u32,
    lp_data: *const c_void,
}

pub struct InstanceGuard(HANDLE);

/// Is a RustTM window already running (elevated or not)? Its listener window is visible to
/// every process of the user.
pub fn running() -> bool {
    unsafe { FindWindowExW(Some(HWND_MESSAGE), None, LISTENER_CLASS, PCWSTR::null()) }.is_ok_and(|h| !h.is_invalid())
}

impl Drop for InstanceGuard {
    fn drop(&mut self) {
        unsafe {
            let _ = CloseHandle(self.0);
        }
    }
}

/// Returns `Some(guard)` if we are the first instance (and starts the listener, sets the
/// AppUserModelID and refreshes the jump list). Otherwise forwards this launch's request to
/// the running instance, focuses it and returns `None`.
/// `wait_for_previous`: used after "Restart as administrator", where the old instance is still
/// closing for a moment.
pub fn acquire(window_title: &str, wait_for_previous: bool) -> Option<InstanceGuard> {
    // Before any window exists, so the taskbar button matches the pinned icon / jump list.
    super::shell_integration::set_process_app_id();
    let tries = if wait_for_previous { 25 } else { 1 };
    for attempt in 0..tries {
        let Ok(h) = (unsafe { CreateMutexW(None, true, w!("Local\\RustTM.SingleInstance")) }) else {
            // Typically: the running copy is elevated and we may not open its mutex. It still
            // exists, so hand over and bring that window forward.
            hand_over(window_title);
            return None;
        };
        if unsafe { GetLastError() } != ERROR_ALREADY_EXISTS {
            start_listener();
            std::thread::spawn(super::shell_integration::refresh_jump_list_if_needed);
            return Some(InstanceGuard(h));
        }
        if attempt + 1 < tries {
            unsafe {
                let _ = CloseHandle(h);
            }
            std::thread::sleep(std::time::Duration::from_millis(200));
            continue;
        }
        hand_over(window_title);
        unsafe {
            let _ = CloseHandle(h);
        }
        return None;
    }
    None
}

fn hand_over(window_title: &str) {
    let reqs = launch_args::startup_requests();
    if !reqs.is_empty() {
        forward(&launch_args::encode(&reqs));
    }
    // `--minimized` (sign-in) while RustTM already runs: leave the window as it is.
    if !launch_args::start_minimized() {
        focus_existing(window_title);
    }
}

/// Send requests to the running instance's listener.
fn forward(text: &str) -> bool {
    let data: Vec<u16> = text.encode_utf16().collect();
    let bytes = (data.len() * 2) as u32;
    if bytes == 0 || bytes > MAX_PAYLOAD {
        return false;
    }
    unsafe {
        let Ok(target) = FindWindowExW(Some(HWND_MESSAGE), None, LISTENER_CLASS, PCWSTR::null()) else {
            return false;
        };
        let cds = CopyData { dw_data: COPYDATA_MAGIC, cb_data: bytes, lp_data: data.as_ptr() as *const c_void };
        let mut result = 0usize;
        let r = SendMessageTimeoutW(
            target,
            WM_COPYDATA,
            WPARAM(0),
            LPARAM(&cds as *const CopyData as isize),
            SMTO_ABORTIFHUNG,
            3000,
            Some(&mut result),
        );
        r.0 != 0 && result == 1
    }
}

unsafe extern "system" fn listener_proc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if msg == WM_COPYDATA && lparam.0 != 0 {
        let cds = unsafe { &*(lparam.0 as *const CopyData) };
        if cds.dw_data != COPYDATA_MAGIC || cds.cb_data > MAX_PAYLOAD || cds.cb_data % 2 != 0 || cds.lp_data.is_null() {
            return LRESULT(0);
        }
        let units = unsafe { std::slice::from_raw_parts(cds.lp_data as *const u16, cds.cb_data as usize / 2) };
        let text = String::from_utf16_lossy(units);
        launch_args::post(launch_args::decode(&text));
        return LRESULT(1);
    }
    unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
}

fn start_listener() {
    std::thread::Builder::new()
        .name("instance-listener".into())
        .stack_size(64 * 1024)
        .spawn(|| unsafe {
            let Ok(module) = GetModuleHandleW(None) else { return };
            let wc = WNDCLASSW {
                lpfnWndProc: Some(listener_proc),
                hInstance: module.into(),
                lpszClassName: LISTENER_CLASS,
                ..Default::default()
            };
            if RegisterClassW(&wc) == 0 {
                return;
            }
            let Ok(hwnd) = CreateWindowExW(
                WINDOW_EX_STYLE::default(),
                LISTENER_CLASS,
                PCWSTR::null(),
                WINDOW_STYLE::default(),
                0,
                0,
                0,
                0,
                Some(HWND_MESSAGE),
                None,
                Some(module.into()),
                None,
            ) else {
                return;
            };
            // Let a non-elevated second launch reach an elevated RustTM.
            let _ = ChangeWindowMessageFilterEx(hwnd, WM_COPYDATA, MSGFLT_ALLOW, None);
            let mut msg = MSG::default();
            while GetMessageW(&mut msg, None, 0, 0).as_bool() {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        })
        .ok();
}

/// RustTM's own main window (found by title, checked to belong to this process).
pub fn main_window(window_title: &str) -> Option<isize> {
    let title = windows::core::HSTRING::from(window_title);
    unsafe {
        let hwnd = FindWindowW(PCWSTR::null(), &title).ok()?;
        let mut pid = 0u32;
        GetWindowThreadProcessId(hwnd, Some(&mut pid));
        (pid == std::process::id()).then_some(hwnd.0 as isize)
    }
}

/// Bring the running RustTM window to the front; un-minimize it but keep it maximized if it was.
fn focus_existing(window_title: &str) {
    let title = windows::core::HSTRING::from(window_title);
    unsafe {
        if let Ok(hwnd) = FindWindowW(PCWSTR::null(), &title) {
            let _ = ShowWindow(hwnd, if IsIconic(hwnd).as_bool() { SW_RESTORE } else { SW_SHOW });
            let _ = SetForegroundWindow(hwnd);
        }
    }
}
