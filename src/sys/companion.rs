//! Talking to the background companion (`rusttm.exe --background`) from any RustTM process.
//!
//! The companion owns a hidden top-level window of class [`WINDOW_CLASS`] and a named mutex
//! [`MUTEX_NAME`]. Commands are posted to that window as a registered window message
//! ([`MESSAGE_NAME`]) with the command code in `wParam`; the companion allows that message
//! through UIPI, so it works even when one side runs elevated.

use windows::Win32::Foundation::{CloseHandle, LPARAM, WPARAM};
use windows::Win32::System::Threading::{OpenMutexW, SYNCHRONIZATION_SYNCHRONIZE};
use windows::Win32::UI::WindowsAndMessaging::{FindWindowW, PostMessageW, RegisterWindowMessageW};
use windows::core::{PCWSTR, w};

pub const WINDOW_CLASS: PCWSTR = w!("RustTM.Companion");
pub const MUTEX_NAME: PCWSTR = w!("Local\\RustTM.Companion");
pub const MESSAGE_NAME: PCWSTR = w!("RustTM.Companion.Command");

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Cmd {
    /// Show the compact CPU/GPU/RAM mini monitor.
    ShowMini,
    /// Show / hide the Dynamic Island.
    ShowIsland,
    HideIsland,
    HideMini,
    ToggleMini,
    ToggleIsland,
    /// The dock that takes the taskbar's place.
    ToggleDock,
    /// Re-read `companion.toml` (sent by the Settings page after a change).
    Reload,
    /// Put the Dynamic Island back at the top centre of the main display.
    ResetIsland,
    /// Quit the companion (tray icon, island and mini monitor go away).
    Exit,
    /// The main app's theme may have changed: re-read `settings.toml` and cross-fade the
    /// island / mini monitor colours.
    Theme,
    /// Open (or close) RustTM's Start menu: the Windows key was tapped.
    Start,
}

impl Cmd {
    pub fn code(self) -> usize {
        match self {
            Cmd::ShowMini => 1,
            Cmd::ShowIsland => 2,
            Cmd::HideIsland => 3,
            Cmd::HideMini => 4,
            Cmd::ToggleMini => 5,
            Cmd::ToggleIsland => 6,
            Cmd::Reload => 7,
            Cmd::Exit => 8,
            Cmd::ResetIsland => 9,
            Cmd::Theme => 10,
            Cmd::ToggleDock => 11,
            Cmd::Start => 12,
        }
    }

    pub fn from_code(c: usize) -> Option<Self> {
        Some(match c {
            1 => Cmd::ShowMini,
            2 => Cmd::ShowIsland,
            3 => Cmd::HideIsland,
            4 => Cmd::HideMini,
            5 => Cmd::ToggleMini,
            6 => Cmd::ToggleIsland,
            7 => Cmd::Reload,
            8 => Cmd::Exit,
            9 => Cmd::ResetIsland,
            10 => Cmd::Theme,
            11 => Cmd::ToggleDock,
            12 => Cmd::Start,
            _ => return None,
        })
    }
}

/// The registered message id (same value in every process of this session).
pub fn message_id() -> u32 {
    unsafe { RegisterWindowMessageW(MESSAGE_NAME) }
}

fn companion_window() -> Option<windows::Win32::Foundation::HWND> {
    let h = unsafe { FindWindowW(WINDOW_CLASS, PCWSTR::null()) }.ok()?;
    (!h.is_invalid()).then_some(h)
}

/// Start the companion process (no-op if it is already running).
pub fn start() -> bool {
    if is_running() {
        return true;
    }
    let Ok(exe) = std::env::current_exe() else { return false };
    // Never elevated, even when this RustTM is: apps opened from the island stay normal.
    super::winutil::spawn_unelevated(&exe, "--background")
}

/// Send a command to the companion, starting it first if it isn't running.
/// Returns false if the companion couldn't be reached or started.
pub fn send(cmd: Cmd) -> bool {
    let msg = message_id();
    if msg == 0 {
        return false;
    }
    let mut hwnd = companion_window();
    if hwnd.is_none() {
        if matches!(cmd, Cmd::Exit | Cmd::Reload | Cmd::HideIsland | Cmd::HideMini | Cmd::ResetIsland | Cmd::Theme) {
            // Nothing to do when it isn't running.
            return cmd != Cmd::Exit || !is_running();
        }
        if !start() {
            return false;
        }
        for _ in 0..40 {
            std::thread::sleep(std::time::Duration::from_millis(100));
            hwnd = companion_window();
            if hwnd.is_some() {
                break;
            }
        }
    }
    let Some(h) = hwnd else { return false };
    unsafe { PostMessageW(Some(h), msg, WPARAM(cmd.code()), LPARAM(0)) }.is_ok()
}

/// Post a command only if the companion is running (never starts it, never waits).
/// Cheap: one window lookup.
pub fn notify(cmd: Cmd) -> bool {
    let msg = message_id();
    match companion_window() {
        Some(h) if msg != 0 => unsafe { PostMessageW(Some(h), msg, WPARAM(cmd.code()), LPARAM(0)) }.is_ok(),
        _ => false,
    }
}

/// Is the background companion running right now?
pub fn is_running() -> bool {
    match unsafe { OpenMutexW(SYNCHRONIZATION_SYNCHRONIZE, false, MUTEX_NAME) } {
        Ok(h) => {
            unsafe {
                let _ = CloseHandle(h);
            }
            true
        }
        Err(_) => companion_window().is_some(),
    }
}
