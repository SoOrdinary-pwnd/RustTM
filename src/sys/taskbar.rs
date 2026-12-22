//! Hiding Windows' taskbar while RustTM's dock replaces it, and always bringing it back.
//!
//! What has to be put back is written to `%APPDATA%\RustTM\taskbar-hidden` before anything is
//! touched. Three things restore from it: the companion when it quits or the dock is turned
//! off, a tiny guard process (`rusttm.exe --taskbar-guard <pid>`) when the companion dies any
//! other way, and the next start of RustTM when even that didn't happen (power cut).

use std::path::PathBuf;

use windows::Win32::Foundation::{CloseHandle, HWND, LPARAM};
use windows::Win32::System::Threading::{INFINITE, OpenProcess, PROCESS_SYNCHRONIZE, WaitForSingleObject};
use windows::Win32::UI::Accessibility::{HWINEVENTHOOK, SetWinEventHook, UnhookWinEvent};
use windows::Win32::UI::Shell::{ABM_GETSTATE, ABM_SETSTATE, ABS_AUTOHIDE, APPBARDATA, SHAppBarMessage};
use windows::Win32::UI::WindowsAndMessaging::{
    EVENT_OBJECT_SHOW, FindWindowExW, GetClassNameW, GetWindowThreadProcessId, OBJID_WINDOW, SW_HIDE, SW_SHOWNA, ShowWindow,
    WINEVENT_OUTOFCONTEXT,
};
use windows::core::{PCWSTR, w};

pub const GUARD_FLAG: &str = "--taskbar-guard";

fn marker() -> Option<PathBuf> {
    std::env::var("APPDATA").ok().map(|a| PathBuf::from(a).join("RustTM").join("taskbar-hidden"))
}

fn of_class(class: PCWSTR) -> Vec<HWND> {
    let mut v = Vec::new();
    let mut last = None;
    while let Ok(h) = unsafe { FindWindowExW(None, last, class, PCWSTR::null()) } {
        if h.is_invalid() || v.len() > 32 {
            break;
        }
        v.push(h);
        last = Some(h);
    }
    v
}

fn main_bar() -> Option<HWND> {
    of_class(w!("Shell_TrayWnd")).into_iter().next()
}

fn bars() -> Vec<HWND> {
    let mut v = of_class(w!("Shell_TrayWnd"));
    v.extend(of_class(w!("Shell_SecondaryTrayWnd")));
    v
}

fn data(h: HWND, l: isize) -> APPBARDATA {
    APPBARDATA { cbSize: std::mem::size_of::<APPBARDATA>() as u32, hWnd: h, lParam: LPARAM(l), ..Default::default() }
}

fn autohide(h: HWND) -> bool {
    unsafe { SHAppBarMessage(ABM_GETSTATE, &mut data(h, 0)) as u32 & ABS_AUTOHIDE != 0 }
}

fn set_autohide(h: HWND, on: bool) {
    unsafe {
        SHAppBarMessage(ABM_SETSTATE, &mut data(h, if on { ABS_AUTOHIDE as isize } else { 0 }));
    }
}

/// Does the taskbar hide by itself (as the user has set it up)?
pub fn hides_itself() -> bool {
    match marker().and_then(|p| std::fs::read(p).ok()) {
        Some(was) => was.first() == Some(&b'1'),
        None => main_bar().is_some_and(autohide),
    }
}

/// Hide the bars (again: Explorer shows them on its own now and then).
pub fn rehide() {
    for h in bars() {
        unsafe {
            let _ = ShowWindow(h, SW_HIDE);
        }
    }
}

/// Hide Windows' taskbar. Nothing is touched when the marker can't be written.
pub fn hide() -> Result<(), String> {
    let main = main_bar().ok_or("Windows' taskbar wasn't found")?;
    let p = marker().ok_or("No settings folder")?;
    // A marker that is already there holds the user's own setting: keep it.
    if !p.exists() {
        let _ = p.parent().map(std::fs::create_dir_all);
        std::fs::write(&p, if autohide(main) { b"1" } else { b"0" }).map_err(|e| format!("Can't save the taskbar's state: {e}"))?;
    }
    // Auto-hide gives its strip of the screen back; hiding the window keeps it from sliding in.
    set_autohide(main, true);
    rehide();
    Ok(())
}

/// Put the taskbar back as it was. Does nothing when it isn't hidden by us.
pub fn restore() {
    let Some(p) = marker() else { return };
    let Ok(was) = std::fs::read(&p) else { return };
    let Some(main) = main_bar() else { return };
    for h in bars() {
        unsafe {
            let _ = ShowWindow(h, SW_SHOWNA);
        }
    }
    set_autohide(main, was.first() == Some(&b'1'));
    let _ = std::fs::remove_file(p);
}

/// Is it hidden by us (or was, by a RustTM that never got to restore it)?
pub fn hidden() -> bool {
    marker().is_some_and(|p| p.exists())
}

/// A process was ended. If that was the companion together with its guard, nobody is left to
/// bring the taskbar back: do it from here.
pub fn rescue() {
    if hidden() {
        let _ = std::thread::Builder::new().name("taskbar-rescue".into()).spawn(|| {
            std::thread::sleep(std::time::Duration::from_secs(3));
            if hidden() && !super::companion::is_running() {
                restore();
            }
        });
    }
}

/// Start the guard for this process.
pub fn start_guard() -> Option<std::process::Child> {
    let exe = std::env::current_exe().ok()?;
    std::process::Command::new(exe).args([GUARD_FLAG, &std::process::id().to_string()]).spawn().ok()
}

/// `--taskbar-guard <pid>`: wait for that process to end, then restore. Exit code when this
/// launch was one.
pub fn run_guard() -> Option<i32> {
    let mut a = std::env::args().skip(1);
    if a.next()?.as_str() != GUARD_FLAG {
        return None;
    }
    let Some(pid) = a.next().and_then(|p| p.parse::<u32>().ok()).filter(|p| *p != 0) else { return Some(1) };
    unsafe {
        // Can't be opened: it is gone already.
        if let Ok(h) = OpenProcess(PROCESS_SYNCHRONIZE, false, pid) {
            // It may wait for weeks: take up as little as possible.
            super::winutil::trim_memory();
            WaitForSingleObject(h, INFINITE);
            let _ = CloseHandle(h);
        }
    }
    // A clean exit has restored it and removed the marker. Otherwise give a restarted
    // companion (an update) a moment to take over.
    for _ in 0..8 {
        if !hidden() {
            return Some(0);
        }
        std::thread::sleep(std::time::Duration::from_millis(250));
        if super::companion::is_running() {
            return Some(0);
        }
    }
    // Explorer may be restarting at this very moment: keep trying for a minute.
    for _ in 0..120 {
        restore();
        if !hidden() || super::companion::is_running() {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(500));
    }
    Some(0)
}

/// Hides the taskbar the moment Explorer shows it, for as long as this lives.
pub struct Keeper(HWINEVENTHOOK);

impl Keeper {
    pub fn start() -> Option<Self> {
        let mut pid = 0;
        unsafe {
            GetWindowThreadProcessId(main_bar()?, Some(&mut pid));
            if pid == 0 {
                return None; // 0 would watch every process
            }
            let h = SetWinEventHook(EVENT_OBJECT_SHOW, EVENT_OBJECT_SHOW, None, Some(on_show), pid, 0, WINEVENT_OUTOFCONTEXT);
            (!h.is_invalid()).then_some(Self(h))
        }
    }
}

impl Drop for Keeper {
    fn drop(&mut self) {
        unsafe {
            let _ = UnhookWinEvent(self.0);
        }
    }
}

unsafe extern "system" fn on_show(_: HWINEVENTHOOK, _: u32, h: HWND, object: i32, child: i32, _: u32, _: u32) {
    if object != OBJID_WINDOW.0 || child != 0 {
        return;
    }
    let mut buf = [0u16; 32];
    let n = unsafe { GetClassNameW(h, &mut buf) }.max(0) as usize;
    let class = String::from_utf16_lossy(&buf[..n.min(buf.len())]);
    if class == "Shell_TrayWnd" || class == "Shell_SecondaryTrayWnd" {
        unsafe {
            let _ = ShowWindow(h, SW_HIDE);
        }
    }
}
