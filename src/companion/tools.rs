//! The Tools tab's actions. Slow ones run on their own thread and report with a short note.

use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::Graphics::Dwm::DwmFlush;
use windows::Win32::Graphics::Gdi::{GetDC, GetPixel, ReleaseDC};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Power::{ES_CONTINUOUS, ES_DISPLAY_REQUIRED, ES_SYSTEM_REQUIRED, SetThreadExecutionState};
use windows::Win32::UI::Input::KeyboardAndMouse::{SetFocus, VK_ESCAPE, VK_LWIN, VK_R, VK_SHIFT};
use windows::Win32::UI::Shell::{SHERB_NOCONFIRMATION, SHERB_NOPROGRESSUI, SHERB_NOSOUND, SHEmptyRecycleBinW};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, GetCursorPos, GetSystemMetrics, IDC_CROSS, LWA_ALPHA, LoadCursorW, PostMessageW,
    RegisterClassExW, SM_CXVIRTUALSCREEN, SM_CYVIRTUALSCREEN, SM_XVIRTUALSCREEN, SM_YVIRTUALSCREEN, SW_HIDE, SW_SHOW,
    SetForegroundWindow, SetLayeredWindowAttributes, ShowWindow, WM_KEYDOWN, WM_KILLFOCUS, WM_LBUTTONUP, WM_RBUTTONUP, WNDCLASSEXW,
    WS_EX_LAYERED, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_POPUP,
};
use windows::core::{PCWSTR, w};

use super::hub::Tool;
use crate::sys::{shell_integration, tempclean, winutil};

/// Run `t`; everything except the colour picker (which needs the host's message loop).
pub fn run(t: Tool, note: impl Fn(String) + Send + 'static) {
    match t {
        Tool::Screenshot => winutil::open_target("ms-screenclip:"),
        Tool::Record => super::clips::send_keys(&[VK_LWIN, VK_SHIFT, VK_R]),
        Tool::Unlock => {
            super::launch::allow_foreground();
            if let Ok(exe) = std::env::current_exe() {
                let _ = std::process::Command::new(exe).args(["--page", "tools"]).spawn();
            }
        }
        Tool::PickColor => {}
        _ => {
            note(
                match t {
                    Tool::CleanTemp => "Cleaning…",
                    Tool::RestartExplorer => "Restarting the taskbar…",
                    _ => "Working…",
                }
                .into(),
            );
            let _ = std::thread::Builder::new().name("companion-tool".into()).spawn(move || {
                note(match t {
                    Tool::CleanTemp => tempclean::request_clean(tempclean::Which::User).unwrap_or_else(|e| e),
                    Tool::EmptyBin => {
                        let flags = SHERB_NOCONFIRMATION | SHERB_NOPROGRESSUI | SHERB_NOSOUND;
                        // It also "fails" when the bin is empty already.
                        match unsafe { SHEmptyRecycleBinW(None, PCWSTR::null(), flags) } {
                            Ok(()) => "Recycle Bin emptied".into(),
                            Err(_) => "The Recycle Bin is already empty".into(),
                        }
                    }
                    Tool::RestartExplorer => shell_integration::restart_explorer().map(|_| "Taskbar restarted".into()).unwrap_or_else(|e| e),
                    _ => winutil::run_hidden("ipconfig", &["/flushdns"])
                        .map(|_| "DNS cache cleared".into())
                        .unwrap_or_else(|e| format!("Couldn't clear the DNS cache: {e}")),
                });
            });
        }
    }
}

/// Keep the PC and its screen on. Lasts as long as the calling thread, so call it from the
/// companion's main thread.
pub fn keep_awake(on: bool) {
    unsafe {
        SetThreadExecutionState(if on { ES_CONTINUOUS | ES_SYSTEM_REQUIRED | ES_DISPLAY_REQUIRED } else { ES_CONTINUOUS });
    }
}

const PICKER: PCWSTR = w!("RustTM.Companion.Picker");

/// An all but invisible window over every screen: the next click picks the colour under it
/// (instead of reaching the app below). Esc or right-click cancels. The result comes back as
/// `msg` with the colour (0xBBGGRR) in WPARAM.
pub fn pick_color(host: HWND, msg: u32) {
    use std::sync::atomic::{AtomicIsize, AtomicU32, Ordering};
    static HOST: AtomicIsize = AtomicIsize::new(0);
    static MSG_ID: AtomicU32 = AtomicU32::new(0);

    unsafe extern "system" fn proc_(h: HWND, m: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
        unsafe {
            match m {
                WM_LBUTTONUP => {
                    let mut p = Default::default();
                    let _ = GetCursorPos(&mut p);
                    let _ = ShowWindow(h, SW_HIDE);
                    let _ = DwmFlush();
                    let _ = DwmFlush();
                    let dc = GetDC(None);
                    let c = GetPixel(dc, p.x, p.y);
                    ReleaseDC(None, dc);
                    let host = HWND(HOST.load(Ordering::Relaxed) as *mut _);
                    if c.0 != u32::MAX {
                        let _ = PostMessageW(Some(host), MSG_ID.load(Ordering::Relaxed), WPARAM(c.0 as usize), LPARAM(0));
                    }
                    let _ = DestroyWindow(h);
                    LRESULT(0)
                }
                WM_RBUTTONUP | WM_KILLFOCUS => {
                    let _ = DestroyWindow(h);
                    LRESULT(0)
                }
                WM_KEYDOWN if wp.0 == VK_ESCAPE.0 as usize => {
                    let _ = DestroyWindow(h);
                    LRESULT(0)
                }
                _ => DefWindowProcW(h, m, wp, lp),
            }
        }
    }

    HOST.store(host.0 as isize, Ordering::Relaxed);
    MSG_ID.store(msg, Ordering::Relaxed);
    unsafe {
        let Ok(inst) = GetModuleHandleW(None) else { return };
        let wc = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(proc_),
            hInstance: inst.into(),
            hCursor: LoadCursorW(None, IDC_CROSS).unwrap_or_default(),
            lpszClassName: PICKER,
            ..Default::default()
        };
        RegisterClassExW(&wc); // fails harmlessly the second time
        let m = |i| GetSystemMetrics(i);
        let Ok(h) = CreateWindowExW(
            WS_EX_LAYERED | WS_EX_TOPMOST | WS_EX_TOOLWINDOW,
            PICKER,
            w!("Pick a colour"),
            WS_POPUP,
            m(SM_XVIRTUALSCREEN),
            m(SM_YVIRTUALSCREEN),
            m(SM_CXVIRTUALSCREEN),
            m(SM_CYVIRTUALSCREEN),
            None,
            None,
            Some(inst.into()),
            None,
        ) else {
            return;
        };
        let _ = SetLayeredWindowAttributes(h, COLORREF(0), 1, LWA_ALPHA);
        let _ = ShowWindow(h, SW_SHOW);
        let _ = SetForegroundWindow(h);
        let _ = SetFocus(Some(h));
    }
}
