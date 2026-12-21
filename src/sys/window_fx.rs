//! Window cosmetics through DWM / Win32: themed title bar, Mica, and the Gaming overlay's
//! no-focus / click-through / opacity / corner placement.

use std::ffi::c_void;

use windows::Win32::Foundation::{COLORREF, HWND, POINT, RECT};
use windows::Win32::Graphics::Dwm::{
    DWMSBT_AUTO, DWMSBT_MAINWINDOW, DWMWA_CAPTION_COLOR, DWMWA_SYSTEMBACKDROP_TYPE, DWMWA_TEXT_COLOR,
    DWMWA_USE_IMMERSIVE_DARK_MODE, DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_ROUND, DWMWINDOWATTRIBUTE,
    DwmSetWindowAttribute,
};
use windows::Win32::Graphics::Gdi::{GetMonitorInfoW, MONITOR_DEFAULTTONEAREST, MONITOR_DEFAULTTOPRIMARY, MONITORINFO, MonitorFromPoint, MonitorFromWindow};
use windows::Win32::UI::WindowsAndMessaging::{
    FindWindowW, GWL_EXSTYLE, GetForegroundWindow, GetWindowLongPtrW, GetWindowRect, GetWindowThreadProcessId,
    HWND_TOPMOST, LWA_ALPHA, SWP_NOACTIVATE, SWP_NOSIZE, SetLayeredWindowAttributes, SetWindowLongPtrW, SetWindowPos,
    WS_EX_APPWINDOW, WS_EX_LAYERED, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_EX_TRANSPARENT,
};
use windows::core::{HRESULT, HSTRING, PCWSTR};

use crate::settings::Corner;

pub const MAIN_TITLE: &str = "RustTM";

#[repr(C)]
struct Margins {
    left: i32,
    right: i32,
    top: i32,
    bottom: i32,
}

#[link(name = "dwmapi")]
unsafe extern "system" {
    fn DwmExtendFrameIntoClientArea(hwnd: HWND, margins: *const Margins) -> HRESULT;
}

/// Top-level window of this process with exactly this title.
pub fn own_window(title: &str) -> Option<HWND> {
    let t = HSTRING::from(title);
    let hwnd = unsafe { FindWindowW(PCWSTR::null(), &t) }.ok()?;
    if hwnd.is_invalid() {
        return None;
    }
    let mut pid = 0u32;
    unsafe { GetWindowThreadProcessId(hwnd, Some(&mut pid)) };
    (pid == std::process::id()).then_some(hwnd)
}

fn set_attr<T>(hwnd: HWND, attr: DWMWINDOWATTRIBUTE, value: &T) -> bool {
    unsafe { DwmSetWindowAttribute(hwnd, attr, value as *const T as *const c_void, std::mem::size_of::<T>() as u32) }
        .is_ok()
}

fn colorref(c: [u8; 3]) -> COLORREF {
    COLORREF(c[0] as u32 | (c[1] as u32) << 8 | (c[2] as u32) << 16)
}

/// Dark/light title bar, caption tinted to the theme (Windows 11; silently ignored on 10),
/// and the Mica backdrop when `mica` is set.
pub fn style_main_window(dark: bool, caption: [u8; 3], text: [u8; 3], mica: bool) {
    let Some(hwnd) = own_window(MAIN_TITLE) else { return };
    let dark_flag: i32 = dark as i32;
    set_attr(hwnd, DWMWA_USE_IMMERSIVE_DARK_MODE, &dark_flag);
    const COLOR_DEFAULT: COLORREF = COLORREF(0xFFFF_FFFF);
    if mica {
        set_attr(hwnd, DWMWA_CAPTION_COLOR, &COLOR_DEFAULT);
        set_attr(hwnd, DWMWA_TEXT_COLOR, &COLOR_DEFAULT);
        set_attr(hwnd, DWMWA_SYSTEMBACKDROP_TYPE, &DWMSBT_MAINWINDOW);
        let m = Margins { left: -1, right: -1, top: -1, bottom: -1 };
        unsafe {
            let _ = DwmExtendFrameIntoClientArea(hwnd, &m);
        }
    } else {
        set_attr(hwnd, DWMWA_SYSTEMBACKDROP_TYPE, &DWMSBT_AUTO);
        let m = Margins { left: 0, right: 0, top: 0, bottom: 0 };
        unsafe {
            let _ = DwmExtendFrameIntoClientArea(hwnd, &m);
        }
        set_attr(hwnd, DWMWA_CAPTION_COLOR, &colorref(caption));
        set_attr(hwnd, DWMWA_TEXT_COLOR, &colorref(text));
    }
}

fn monitor_rect_of(hwnd: Option<HWND>) -> RECT {
    unsafe {
        let mon = match hwnd {
            Some(h) => MonitorFromWindow(h, MONITOR_DEFAULTTONEAREST),
            None => MonitorFromPoint(POINT { x: 0, y: 0 }, MONITOR_DEFAULTTOPRIMARY),
        };
        let mut mi = MONITORINFO { cbSize: std::mem::size_of::<MONITORINFO>() as u32, ..Default::default() };
        if GetMonitorInfoW(mon, &mut mi).as_bool() { mi.rcMonitor } else { RECT { left: 0, top: 0, right: 1920, bottom: 1080 } }
    }
}

/// Monitor rectangle of the foreground window if it belongs to `pid`.
pub fn monitor_of_foreground(pid: u32) -> Option<RECT> {
    unsafe {
        let hwnd = GetForegroundWindow();
        if hwnd.is_invalid() {
            return None;
        }
        let mut fg = 0u32;
        GetWindowThreadProcessId(hwnd, Some(&mut fg));
        (fg == pid).then(|| monitor_rect_of(Some(hwnd)))
    }
}

pub fn primary_monitor() -> RECT {
    monitor_rect_of(None)
}

/// What was last applied to the overlay window, so Win32 calls only happen on changes.
#[derive(Default)]
pub struct OverlayFx {
    hwnd: Option<isize>,
    alpha: Option<u8>,
    rounded: bool,
}

impl OverlayFx {
    pub fn reset(&mut self) {
        *self = Self::default();
    }

    /// Keep the overlay a non-activating, topmost tool window (no taskbar button, never takes
    /// focus from the game), optionally click-through and translucent, placed in `corner` of `monitor`.
    pub fn update(&mut self, title: &str, corner: Corner, monitor: RECT, opacity: f32, click_through: bool) {
        let Some(hwnd) = own_window(title) else {
            self.reset();
            return;
        };
        if self.hwnd != Some(hwnd.0 as isize) {
            *self = Self { hwnd: Some(hwnd.0 as isize), ..Default::default() };
        }
        unsafe {
            let ex = GetWindowLongPtrW(hwnd, GWL_EXSTYLE) as u32;
            let alpha = (opacity.clamp(0.3, 1.0) * 255.0).round() as u8;
            let mut want = (ex | WS_EX_TOOLWINDOW.0 | WS_EX_NOACTIVATE.0 | WS_EX_TOPMOST.0) & !WS_EX_APPWINDOW.0;
            if click_through {
                want |= WS_EX_TRANSPARENT.0 | WS_EX_LAYERED.0;
            } else {
                want &= !WS_EX_TRANSPARENT.0;
            }
            if alpha < 255 {
                want |= WS_EX_LAYERED.0;
            }
            if want != ex {
                SetWindowLongPtrW(hwnd, GWL_EXSTYLE, want as isize);
                self.alpha = None;
            }
            // Only touch layered alpha when asked for translucency (keeps the default path identical
            // to what winit itself does for click-through windows).
            if alpha < 255 && self.alpha != Some(alpha) {
                let _ = SetLayeredWindowAttributes(hwnd, COLORREF(0), alpha, LWA_ALPHA);
                self.alpha = Some(alpha);
            } else if alpha == 255 && self.alpha.is_some_and(|a| a < 255) {
                let _ = SetLayeredWindowAttributes(hwnd, COLORREF(0), 255, LWA_ALPHA);
                self.alpha = Some(255);
            }
            if !self.rounded {
                set_attr(hwnd, DWMWA_WINDOW_CORNER_PREFERENCE, &DWMWCP_ROUND);
                self.rounded = true;
            }

            let mut r = RECT::default();
            if GetWindowRect(hwnd, &mut r).is_err() {
                return;
            }
            let (w, h) = (r.right - r.left, r.bottom - r.top);
            let margin = 16;
            let x = match corner {
                Corner::TopLeft | Corner::BottomLeft => monitor.left + margin,
                _ => monitor.right - margin - w,
            };
            let y = match corner {
                Corner::TopLeft | Corner::TopRight => monitor.top + margin,
                _ => monitor.bottom - margin - h,
            };
            // Re-assert topmost too (fullscreen games sometimes push above us).
            let _ = SetWindowPos(hwnd, Some(HWND_TOPMOST), x, y, 0, 0, SWP_NOSIZE | SWP_NOACTIVATE);
        }
    }
}
