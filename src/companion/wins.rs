//! Open windows for the dock, which program each belongs to, and the pins it starts with.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use windows::Win32::Foundation::{CloseHandle, HWND, LPARAM, RECT, WPARAM};
use windows::Win32::Graphics::Dwm::{DWMWA_CLOAKED, DWMWA_EXTENDED_FRAME_BOUNDS, DwmGetWindowAttribute};
use windows::Win32::Graphics::Gdi::{MONITOR_DEFAULTTONEAREST, MonitorFromRect};
use windows::Win32::Storage::EnhancedStorage::PKEY_AppUserModel_ID;
use windows::Win32::System::Threading::{OpenProcess, PROCESS_NAME_WIN32, PROCESS_QUERY_INFORMATION, PROCESS_QUERY_LIMITED_INFORMATION, QueryFullProcessImageNameW};
use windows::Win32::UI::Shell::PropertiesSystem::{IPropertyStore, SHGetPropertyStoreForWindow};
use windows::Win32::UI::WindowsAndMessaging::{
    EnumWindows, GW_OWNER, GWL_EXSTYLE, GetClassNameW, GetForegroundWindow, GetWindow, GetWindowLongPtrW, GetWindowPlacement, GetWindowRect, GetWindowTextW,
    GetWindowThreadProcessId, IsIconic, IsWindowVisible, PostMessageW, SC_CLOSE, SW_MINIMIZE, SW_RESTORE, SetForegroundWindow, ShowWindowAsync,
    SwitchToThisWindow, WINDOWPLACEMENT, WM_SYSCOMMAND, WPF_RESTORETOMAXIMIZED, WS_EX_APPWINDOW, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW,
};
use windows::core::{BOOL, PWSTR};

use super::config::Shortcut;

pub const EXPLORER: &str = r"C:\Windows\explorer.exe";

#[derive(Clone, Debug, PartialEq)]
pub struct Win {
    pub hwnd: isize,
    pub title: String,
    /// Which program: the exe's path, or `shell:AppsFolder\<id>` for Store apps. Lower case.
    pub key: String,
    /// The same, as it can be opened.
    pub target: String,
}

fn h(v: isize) -> HWND {
    HWND(v as *mut _)
}

pub fn class_of(w: HWND) -> String {
    let mut b = [0u16; 64];
    let n = unsafe { GetClassNameW(w, &mut b) }.max(0) as usize;
    String::from_utf16_lossy(&b[..n.min(b.len())])
}

/// Path of a program, also when it runs as administrator.
pub fn exe_of(pid: u32) -> Option<String> {
    unsafe {
        let p = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
        let mut buf = [0u16; 1024];
        let mut n = buf.len() as u32;
        let r = QueryFullProcessImageNameW(p, PROCESS_NAME_WIN32, PWSTR(buf.as_mut_ptr()), &mut n);
        let _ = CloseHandle(p);
        r.ok().map(|_| String::from_utf16_lossy(&buf[..n as usize]))
    }
}

fn app_id(w: HWND) -> Option<String> {
    unsafe {
        let s: IPropertyStore = SHGetPropertyStoreForWindow(w).ok()?;
        let v = s.GetValue(&PKEY_AppUserModel_ID).ok()?.to_string();
        (!v.is_empty()).then_some(v)
    }
}

/// Would Alt+Tab / the taskbar show it?
fn is_app_window(w: HWND) -> bool {
    unsafe {
        if !IsWindowVisible(w).as_bool() {
            return false;
        }
        let ex = GetWindowLongPtrW(w, GWL_EXSTYLE) as u32;
        let app = ex & WS_EX_APPWINDOW.0 != 0;
        if !app && (ex & (WS_EX_TOOLWINDOW.0 | WS_EX_NOACTIVATE.0) != 0 || GetWindow(w, GW_OWNER).is_ok_and(|o| !o.is_invalid())) {
            return false;
        }
        let mut cloaked = 0u32;
        let _ = DwmGetWindowAttribute(w, DWMWA_CLOAKED, (&raw mut cloaked).cast(), 4);
        cloaked == 0
    }
}

/// Program of each window seen so far: asking again on every change would open every process.
#[derive(Default)]
pub struct Known(HashMap<isize, (u32, String)>);

impl Known {
    /// Every app window, oldest first (so icons keep their place).
    pub fn list(&mut self) -> Vec<Win> {
        unsafe extern "system" fn cb(w: HWND, lp: LPARAM) -> BOOL {
            let v = unsafe { &mut *(lp.0 as *mut Vec<HWND>) };
            v.push(w);
            BOOL(1)
        }
        let mut all: Vec<HWND> = Vec::new();
        unsafe {
            let _ = EnumWindows(Some(cb), LPARAM(&mut all as *mut _ as isize));
        }
        let mut out = Vec::new();
        for w in all {
            if !is_app_window(w) {
                continue;
            }
            let mut b = [0u16; 256];
            let n = unsafe { GetWindowTextW(w, &mut b) }.max(0) as usize;
            if n == 0 {
                continue;
            }
            let mut pid = 0;
            unsafe { GetWindowThreadProcessId(w, Some(&mut pid)) };
            let id = w.0 as isize;
            let target = match self.0.get(&id) {
                Some((p, t)) if *p == pid => t.clone(),
                _ => {
                    let exe = exe_of(pid).unwrap_or_default();
                    // Store apps all live in one frame process: their app id tells them apart.
                    let t = if exe.to_lowercase().ends_with("\\applicationframehost.exe") {
                        app_id(w).map(|i| format!(r"shell:AppsFolder\{i}")).unwrap_or_default()
                    } else {
                        exe
                    };
                    self.0.insert(id, (pid, t.clone()));
                    t
                }
            };
            if target.is_empty() || class_of(w) == "Progman" {
                continue;
            }
            out.push(Win { hwnd: id, title: String::from_utf16_lossy(&b[..n.min(b.len())]), key: target.to_lowercase(), target });
        }
        self.0.retain(|id, _| out.iter().any(|w| w.hwnd == *id));
        out.sort_by_key(|w| w.hwnd);
        out
    }
}

/// The window in front, or the one that owns it.
pub fn foreground() -> isize {
    unsafe { GetForegroundWindow() }.0 as isize
}

pub fn minimized(w: isize) -> bool {
    unsafe { IsIconic(h(w)).as_bool() }
}

/// Does this window belong to a program with more rights than we have? Windows then blocks the
/// keys and window messages we send while it is in front.
pub fn above_us(w: isize) -> bool {
    let mut pid = 0;
    unsafe {
        GetWindowThreadProcessId(h(w), Some(&mut pid));
        match OpenProcess(PROCESS_QUERY_INFORMATION, false, pid) {
            Ok(p) => {
                let _ = CloseHandle(p);
                false
            }
            Err(_) => pid != 0,
        }
    }
}

/// Bring a window to the front. Works for windows of elevated apps too.
pub fn activate(w: isize) {
    unsafe {
        if minimized(w) {
            let _ = ShowWindowAsync(h(w), SW_RESTORE);
        }
        if !SetForegroundWindow(h(w)).as_bool() || minimized(w) {
            SwitchToThisWindow(h(w), true);
        }
    }
}

/// Ask a window to close, like its X does (it can still ask to save).
pub fn close(w: isize) {
    unsafe {
        let _ = PostMessageW(Some(h(w)), WM_SYSCOMMAND, WPARAM(SC_CLOSE as usize), LPARAM(0));
    }
}

pub fn minimise(w: isize) {
    unsafe {
        let _ = ShowWindowAsync(h(w), SW_MINIMIZE);
    }
}

/// Where a minimised window will be once it is open again.
pub fn restored_bounds(w: isize) -> Option<RECT> {
    let mut p = WINDOWPLACEMENT { length: std::mem::size_of::<WINDOWPLACEMENT>() as u32, ..Default::default() };
    unsafe { GetWindowPlacement(h(w), &mut p) }.ok()?;
    let mon = unsafe { MonitorFromRect(&p.rcNormalPosition, MONITOR_DEFAULTTONEAREST) };
    let (screen, area) = super::surface::monitor_info(mon);
    if p.flags.contains(WPF_RESTORETOMAXIMIZED) {
        return Some(area);
    }
    // These coordinates leave out a taskbar at the top or left.
    let (dx, dy) = (area.left - screen.left, area.top - screen.top);
    let r = p.rcNormalPosition;
    let r = RECT { left: r.left + dx, top: r.top + dy, right: r.right + dx, bottom: r.bottom + dy };
    (r.right > r.left && r.bottom > r.top).then_some(r)
}

/// The visible part of a window (without its shadow), in pixels.
pub fn bounds(w: isize) -> Option<RECT> {
    let mut r = RECT::default();
    unsafe {
        if DwmGetWindowAttribute(h(w), DWMWA_EXTENDED_FRAME_BOUNDS, (&raw mut r).cast(), std::mem::size_of::<RECT>() as u32).is_err() {
            GetWindowRect(h(w), &mut r).ok()?;
        }
    }
    (r.right > r.left && r.bottom > r.top).then_some(r)
}

/// Does the pin `target` stand for the program `key` (lower case)?
/// `resolved`: what a pinned shortcut points to, with its arguments.
pub fn matches(target: &str, resolved: Option<&(PathBuf, String)>, key: &str) -> bool {
    let t = target.to_lowercase();
    if t == key || (t == super::config::RUSTTM_TARGET && key.ends_with("\\rusttm.exe")) {
        return true;
    }
    let Some((exe, args)) = resolved else { return false };
    let exe = exe.to_string_lossy().to_lowercase();
    if exe == key {
        return true;
    }
    // Discord, Slack …: the shortcut starts an updater that starts the program, which sits in
    // a folder next to it and is named in the arguments.
    let (Some(dir), Some(name)) = (Path::new(&exe).parent(), Path::new(key).file_name()) else { return false };
    !args.is_empty() && Path::new(key).starts_with(dir) && args.to_lowercase().split([' ', '"', '\\']).any(|a| Path::new(a).file_name() == Some(name))
}

/// What is pinned to Windows' taskbar now, as the dock's first pins. Needs COM.
pub fn taskbar_pins() -> Vec<Shortcut> {
    let mut v = vec![Shortcut { name: "File Explorer".into(), target: EXPLORER.into() }];
    let Ok(a) = std::env::var("APPDATA") else { return v };
    let dir = PathBuf::from(a).join(r"Microsoft\Internet Explorer\Quick Launch\User Pinned\TaskBar");
    let mut files: Vec<PathBuf> = std::fs::read_dir(dir).map(|d| d.flatten().map(|e| e.path()).collect()).unwrap_or_default();
    files.sort();
    for f in files {
        let name = f.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
        let lnk = f.extension().is_some_and(|e| e.eq_ignore_ascii_case("lnk"));
        if !lnk || name.eq_ignore_ascii_case("file explorer") || v.len() >= 12 {
            continue;
        }
        // Leftovers of uninstalled programs stay out.
        if crate::sys::fileinfo::resolve_shortcut(&f).is_some_and(|(p, _)| p.is_file()) {
            v.push(Shortcut { name, target: f.display().to_string() });
        }
    }
    v
}

/// Programs that have put an icon next to the clock (Windows 11 keeps this list): file name in
/// lower case, and the text the icon first showed. `None` on Windows 10.
pub fn tray_programs() -> Option<Vec<(String, String)>> {
    use winreg::RegKey;
    use winreg::enums::HKEY_CURRENT_USER;
    let k = RegKey::predef(HKEY_CURRENT_USER).open_subkey(r"Control Panel\NotifyIconSettings").ok()?;
    let mut v = Vec::new();
    for n in k.enum_keys().flatten().take(500) {
        let Ok(s) = k.open_subkey(&n) else { continue };
        let Ok(p) = s.get_value::<String, _>("ExecutablePath") else { continue };
        // Only the name: the folder changes with every update of many apps.
        let file = p.rsplit('\\').next().unwrap_or("").to_lowercase();
        let tip: String = s.get_value("InitialTooltip").unwrap_or_default();
        if !file.is_empty() {
            v.push((file, tip.lines().next().unwrap_or("").trim().chars().take(60).collect()));
        }
    }
    Some(v)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pins_match_their_windows() {
        let r = |p: &str, a: &str| Some((PathBuf::from(p), a.to_string()));
        assert!(matches("rusttm:", None, r"c:\p\rusttm.exe") && !matches("rusttm:", None, r"c:\p\notrusttm.exe"));
        assert!(matches(r"C:\Apps\Steam.exe", None, r"c:\apps\steam.exe"));
        assert!(matches(r"C:\pins\Chrome.lnk", r(r"C:\G\chrome.exe", "").as_ref(), r"c:\g\chrome.exe"));
        let d = r(r"C:\L\Discord\Update.exe", "--processStart Discord.exe");
        assert!(matches(r"C:\pins\Discord.lnk", d.as_ref(), r"c:\l\discord\app-1.0.9\discord.exe"));
        assert!(!matches(r"C:\pins\Discord.lnk", d.as_ref(), r"c:\evil\discord.exe"));
        assert!(!matches(r"C:\pins\Discord.lnk", d.as_ref(), r"c:\l\discord\app-1.0.9\other.exe"));
    }
}
