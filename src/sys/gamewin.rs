//! Win32 helpers for Gaming Mode: fullscreen detection, process identity, local time and the
//! global hotkey thread.

use std::sync::Arc;
use std::sync::atomic::{AtomicU8, AtomicU32, Ordering};
use std::time::{Duration, Instant};

use windows::Win32::Foundation::{CloseHandle, FILETIME, LPARAM, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{GetMonitorInfoW, MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromWindow};
use windows::Win32::System::Threading::{GetCurrentThreadId, GetProcessTimes, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION};
use windows::Win32::UI::Input::KeyboardAndMouse::{HOT_KEY_MODIFIERS, MOD_ALT, MOD_CONTROL, MOD_NOREPEAT, MOD_SHIFT, MOD_WIN, RegisterHotKey, UnregisterHotKey};
use windows::Win32::UI::WindowsAndMessaging::{
    GWL_EXSTYLE, GWL_STYLE, GetClassNameW, GetForegroundWindow, GetMessageW, GetWindowLongPtrW, GetWindowRect,
    GetWindowThreadProcessId, IsIconic, IsZoomed, MSG, PM_NOREMOVE, PeekMessageW, PostThreadMessageW, WM_HOTKEY, WM_QUIT,
    WM_USER, WS_CAPTION, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TRANSPARENT, WS_THICKFRAME,
};

/// PID of the foreground window if it covers its whole monitor (exclusive or borderless
/// fullscreen). The desktop and taskbar don't count, nor do maximized windows with a title bar.
pub fn fullscreen_foreground() -> Option<u32> {
    unsafe {
        let hwnd = GetForegroundWindow();
        if hwnd.is_invalid() || IsIconic(hwnd).as_bool() {
            return None;
        }
        let mut cls = [0u16; 64];
        let n = GetClassNameW(hwnd, &mut cls);
        let class = String::from_utf16_lossy(&cls[..n.max(0) as usize]);
        if matches!(class.as_str(), "Progman" | "WorkerW" | "Shell_TrayWnd" | "Shell_SecondaryTrayWnd" | "ForegroundStaging" | "XamlExplorerHostIslandWindow" | "MultitaskingViewFrame") {
            return None;
        }
        // See-through overlays and helper windows (screen capture, colour pickers, remote
        // control …) cover the screen too, but nothing is being watched or played in them.
        let ex = GetWindowLongPtrW(hwnd, GWL_EXSTYLE) as u32;
        if ex & (WS_EX_TRANSPARENT.0 | WS_EX_TOOLWINDOW.0 | WS_EX_NOACTIVATE.0) != 0 {
            return None;
        }
        let mut r = RECT::default();
        GetWindowRect(hwnd, &mut r).ok()?;
        let mon = MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST);
        let mut mi = MONITORINFO { cbSize: std::mem::size_of::<MONITORINFO>() as u32, ..Default::default() };
        if !GetMonitorInfoW(mon, &mut mi).as_bool() {
            return None;
        }
        let m = mi.rcMonitor;
        let style = GetWindowLongPtrW(hwnd, GWL_STYLE) as u32;
        let has_caption = style & WS_CAPTION.0 == WS_CAPTION.0;
        let exact = r == m;
        let covers = r.left <= m.left && r.top <= m.top && r.right >= m.right && r.bottom >= m.bottom;
        if !(exact || (covers && !has_caption)) {
            return None;
        }
        // An ordinary maximised window fills the screen as well when no taskbar takes room.
        if IsZoomed(hwnd).as_bool() && style & WS_THICKFRAME.0 != 0 {
            return None;
        }
        let mut pid = 0u32;
        GetWindowThreadProcessId(hwnd, Some(&mut pid));
        (pid != 0).then_some(pid)
    }
}

/// CPU time a process has used so far (kernel + user, in 100 ns units).
pub fn process_cpu_time(pid: u32) -> Option<u64> {
    unsafe {
        let h = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
        let (mut c, mut e, mut k, mut u) = (FILETIME::default(), FILETIME::default(), FILETIME::default(), FILETIME::default());
        let r = GetProcessTimes(h, &mut c, &mut e, &mut k, &mut u);
        let _ = CloseHandle(h);
        r.ok()?;
        let ft = |f: FILETIME| (f.dwHighDateTime as u64) << 32 | f.dwLowDateTime as u64;
        Some(ft(k) + ft(u))
    }
}

/// Is the mouse pointer visible? Games hide it while you play and show it in menus.
pub fn cursor_visible() -> bool {
    use windows::Win32::UI::WindowsAndMessaging::{CURSOR_SHOWING, CURSORINFO, GetCursorInfo};
    let mut ci = CURSORINFO { cbSize: std::mem::size_of::<CURSORINFO>() as u32, ..Default::default() };
    unsafe { GetCursorInfo(&mut ci) }.is_ok() && ci.flags.0 & CURSOR_SHOWING.0 != 0
}

/// Process creation time (FILETIME as u64). Used to tell a process apart from a later one
/// that got the same PID.
pub fn process_created(pid: u32) -> Option<u64> {
    unsafe {
        let h = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
        let (mut c, mut e, mut k, mut u) = (FILETIME::default(), FILETIME::default(), FILETIME::default(), FILETIME::default());
        let r = GetProcessTimes(h, &mut c, &mut e, &mut k, &mut u);
        let _ = CloseHandle(h);
        r.ok()?;
        Some((c.dwHighDateTime as u64) << 32 | c.dwLowDateTime as u64)
    }
}

#[repr(C)]
#[derive(Default)]
struct SystemTime {
    year: u16,
    month: u16,
    day_of_week: u16,
    day: u16,
    hour: u16,
    minute: u16,
    second: u16,
    millis: u16,
}

#[link(name = "kernel32")]
unsafe extern "system" {
    fn GetLocalTime(st: *mut SystemTime);
}

/// Local wall-clock time "HH:MM:SS".
pub fn local_hms() -> String {
    let mut st = SystemTime::default();
    unsafe { GetLocalTime(&mut st) };
    format!("{:02}:{:02}:{:02}", st.hour, st.minute, st.second)
}

/// Local wall-clock time "HH:MM".
pub fn local_hm() -> String {
    let mut st = SystemTime::default();
    unsafe { GetLocalTime(&mut st) };
    format!("{:02}:{:02}", st.hour, st.minute)
}

// ---------------- global hotkey ----------------

/// Hotkey choices offered in the UI.
pub const HOTKEY_PRESETS: &[&str] =
    &["Ctrl+Shift+G", "Ctrl+Alt+G", "Ctrl+Shift+F10", "Ctrl+Shift+F12", "Ctrl+Alt+Home", "Pause"];

/// "Ctrl+Shift+G" → (modifiers, virtual key).
pub fn parse_hotkey(s: &str) -> Option<(u32, u32)> {
    let mut mods = 0u32;
    let mut vk = None;
    for part in s.split('+').map(|p| p.trim().to_ascii_lowercase()) {
        match part.as_str() {
            "ctrl" | "control" => mods |= MOD_CONTROL.0,
            "shift" => mods |= MOD_SHIFT.0,
            "alt" => mods |= MOD_ALT.0,
            "win" => mods |= MOD_WIN.0,
            "pause" => vk = Some(0x13),
            "home" => vk = Some(0x24),
            "end" => vk = Some(0x23),
            "insert" => vk = Some(0x2D),
            "scrolllock" => vk = Some(0x91),
            k if k.len() == 1 && k.as_bytes()[0].is_ascii_alphanumeric() => {
                vk = Some(k.as_bytes()[0].to_ascii_uppercase() as u32)
            }
            k if k.starts_with('f') && k.len() <= 3 => {
                let n: u32 = k[1..].parse().ok()?;
                if !(1..=24).contains(&n) {
                    return None;
                }
                vk = Some(0x70 + n - 1);
            }
            _ => return None,
        }
    }
    vk.map(|v| (mods, v))
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum HotkeyStatus {
    Starting,
    Active,
    /// Another app already uses this combination (or it is invalid).
    Failed,
}

/// A thread that owns a `RegisterHotKey` registration and a message loop.
/// Dropping it unregisters the hotkey and ends the thread.
pub struct Hotkey {
    pub combo: String,
    tid: Arc<AtomicU32>,
    state: Arc<AtomicU8>,
    presses: Arc<AtomicU32>,
    seen: u32,
}

const ST_STARTING: u8 = 0;
const ST_ACTIVE: u8 = 1;
const ST_FAILED: u8 = 2;

impl Hotkey {
    pub fn start(combo: &str, ctx: egui::Context) -> Self {
        let tid = Arc::new(AtomicU32::new(0));
        let state = Arc::new(AtomicU8::new(ST_STARTING));
        let presses = Arc::new(AtomicU32::new(0));
        let parsed = parse_hotkey(combo);
        let (t, s, p) = (tid.clone(), state.clone(), presses.clone());
        let spawned = std::thread::Builder::new().name("rusttm-hotkey".into()).spawn(move || unsafe {
            let mut msg = MSG::default();
            // Make sure this thread has a message queue before anyone posts to it.
            let _ = PeekMessageW(&mut msg, None, WM_USER, WM_USER, PM_NOREMOVE);
            t.store(GetCurrentThreadId(), Ordering::Release);
            let Some((mods, vk)) = parsed else {
                s.store(ST_FAILED, Ordering::Release);
                ctx.request_repaint();
                return;
            };
            if RegisterHotKey(None, 1, HOT_KEY_MODIFIERS(mods) | MOD_NOREPEAT, vk).is_err() {
                s.store(ST_FAILED, Ordering::Release);
                ctx.request_repaint();
                return;
            }
            s.store(ST_ACTIVE, Ordering::Release);
            ctx.request_repaint();
            while GetMessageW(&mut msg, None, 0, 0).0 > 0 {
                if msg.message == WM_HOTKEY {
                    p.fetch_add(1, Ordering::AcqRel);
                    ctx.request_repaint();
                }
            }
            let _ = UnregisterHotKey(None, 1);
        });
        if spawned.is_err() {
            state.store(ST_FAILED, Ordering::Release);
        }
        Self { combo: combo.to_string(), tid, state, presses, seen: 0 }
    }

    pub fn status(&self) -> HotkeyStatus {
        match self.state.load(Ordering::Acquire) {
            ST_ACTIVE => HotkeyStatus::Active,
            ST_FAILED => HotkeyStatus::Failed,
            _ => HotkeyStatus::Starting,
        }
    }

    /// True once per press since the last call.
    pub fn take_press(&mut self) -> bool {
        let n = self.presses.load(Ordering::Acquire);
        if n != self.seen {
            self.seen = n;
            true
        } else {
            false
        }
    }
}

impl Drop for Hotkey {
    fn drop(&mut self) {
        // The thread publishes its id right after it starts; wait briefly for that.
        let t0 = Instant::now();
        while self.tid.load(Ordering::Acquire) == 0 && t0.elapsed() < Duration::from_millis(500) {
            std::thread::sleep(Duration::from_millis(5));
        }
        let tid = self.tid.load(Ordering::Acquire);
        if tid != 0 {
            unsafe {
                let _ = PostThreadMessageW(tid, WM_QUIT, WPARAM(0), LPARAM(0));
            }
        }
    }
}

