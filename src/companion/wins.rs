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
    EnumWindows, GW_OWNER, GWL_EXSTYLE, GWL_STYLE, GetClassNameW, GetForegroundWindow, GetWindow, GetWindowLongPtrW, GetWindowPlacement, GetWindowRect, GetWindowTextW,
    GetWindowThreadProcessId, IsIconic, IsWindowVisible, PostMessageW, SC_CLOSE, SW_MINIMIZE, SW_RESTORE, SetForegroundWindow, ShowWindowAsync,
    SwitchToThisWindow, WINDOWPLACEMENT, WM_SYSCOMMAND, WPF_RESTORETOMAXIMIZED, WS_CAPTION, WS_THICKFRAME, WS_EX_APPWINDOW, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW,
};
use windows::core::{BOOL, PWSTR};

use super::config::Shortcut;

pub const EXPLORER: &str = r"C:\Windows\explorer.exe";
/// Windows' "Do you want to allow this app to make changes?". Asked for by a program that isn't
/// in front, it waits minimised in the taskbar (the one the dock hides) until it is clicked.
pub const UAC: &str = r"C:\Windows\System32\consent.exe";

pub fn is_uac(target: &str) -> bool {
    target.eq_ignore_ascii_case(UAC)
}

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

/// `exe_of`, and [`UAC`] for the permission prompt: it belongs to Windows itself and doesn't let
/// itself be opened, but its name is in the list of processes.
fn program(pid: u32) -> String {
    use windows::Win32::System::Diagnostics::ToolHelp::{CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW, TH32CS_SNAPPROCESS};
    if let Some(p) = exe_of(pid) {
        return p;
    }
    let mut e = PROCESSENTRY32W { dwSize: std::mem::size_of::<PROCESSENTRY32W>() as u32, ..Default::default() };
    let mut found = false;
    unsafe {
        let Ok(s) = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) else { return String::new() };
        let mut more = Process32FirstW(s, &mut e).is_ok();
        while more && !found {
            if e.th32ProcessID == pid {
                let n = e.szExeFile.iter().position(|c| *c == 0).unwrap_or(e.szExeFile.len());
                found = String::from_utf16_lossy(&e.szExeFile[..n]).eq_ignore_ascii_case("consent.exe");
                break;
            }
            more = Process32NextW(s, &mut e).is_ok();
        }
        let _ = CloseHandle(s);
    }
    if found { UAC.to_string() } else { String::new() }
}

fn app_id(w: HWND) -> Option<String> {
    unsafe {
        let s: IPropertyStore = SHGetPropertyStoreForWindow(w).ok()?;
        let v = s.GetValue(&PKEY_AppUserModel_ID).ok()?.to_string();
        (!v.is_empty()).then_some(v)
    }
}

/// Would Alt+Tab / the taskbar show it?
pub fn is_app_window(w: HWND) -> bool {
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

/// Will this window, not shown yet, be one that Alt+Tab lists?
pub fn may_open(w: HWND) -> bool {
    unsafe {
        let ex = GetWindowLongPtrW(w, GWL_EXSTYLE) as u32;
        let app = ex & WS_EX_APPWINDOW.0 != 0;
        let owned = GetWindow(w, GW_OWNER).is_ok_and(|o| !o.is_invalid());
        !is_splash(w) && (app || (ex & (WS_EX_TOOLWINDOW.0 | WS_EX_NOACTIVATE.0) == 0 && !owned))
    }
}

/// A splash screen: no frame, no title bar. The real window is still to come.
pub fn is_splash(w: HWND) -> bool {
    let s = unsafe { GetWindowLongPtrW(w, GWL_STYLE) } as u32;
    s & WS_CAPTION.0 != WS_CAPTION.0 && s & WS_THICKFRAME.0 == 0
}

fn top_windows() -> Vec<HWND> {
    unsafe extern "system" fn cb(w: HWND, lp: LPARAM) -> BOOL {
        let v = unsafe { &mut *(lp.0 as *mut Vec<HWND>) };
        v.push(w);
        BOOL(1)
    }
    let mut all: Vec<HWND> = Vec::new();
    unsafe {
        let _ = EnumWindows(Some(cb), LPARAM(&mut all as *mut _ as isize));
    }
    all
}

/// Permission prompts that are waiting. Windows doesn't report windows of programs with more
/// rights than we have, so the dock looks for them now and then.
pub fn uac_prompts() -> Vec<isize> {
    let ask = |w: &HWND| {
        let mut pid = 0;
        unsafe { GetWindowThreadProcessId(*w, Some(&mut pid)) };
        is_uac(&program(pid))
    };
    top_windows().into_iter().filter(|w| is_app_window(*w)).filter(ask).map(|w| w.0 as isize).collect()
}

/// What is known of the windows seen so far.
#[derive(Default)]
pub struct Known {
    /// Program of each: asking again on every change would open every process.
    programs: HashMap<isize, (u32, String)>,
    order: Order,
}

/// In which order apps and windows turned up, so icons keep their place. (Window handles don't
/// tell: Windows uses old ones again.)
#[derive(Default)]
struct Order {
    apps: HashMap<String, u64>,
    wins: HashMap<isize, u64>,
    next: u64,
}

impl Order {
    fn sort(&mut self, v: &mut [Win]) {
        self.apps.retain(|k, _| v.iter().any(|w| w.key == *k));
        self.wins.retain(|h, _| v.iter().any(|w| w.hwnd == *h));
        v.sort_by_key(|w| w.hwnd);
        for w in v.iter() {
            self.next += 1;
            self.apps.entry(w.key.clone()).or_insert(self.next);
            self.wins.entry(w.hwnd).or_insert(self.next);
        }
        v.sort_by_key(|w| (self.apps.get(&w.key).copied(), self.wins.get(&w.hwnd).copied()));
    }
}

impl Known {
    /// Every app window, oldest first (so icons keep their place).
    pub fn list(&mut self) -> Vec<Win> {
        let mut out: Vec<Win> = Vec::new();
        for w in top_windows() {
            if is_app_window(w)
                && let Some(w) = self.look(w)
                && !w.title.is_empty()
                && !w.target.is_empty()
            {
                out.push(w);
            }
        }
        self.programs.retain(|id, _| out.iter().any(|w| w.hwnd == *id));
        self.order.sort(&mut out);
        out
    }

    /// One window. A program that is still starting may not have given it a title yet.
    pub fn look(&mut self, w: HWND) -> Option<Win> {
        let mut b = [0u16; 256];
        let n = unsafe { GetWindowTextW(w, &mut b) }.max(0) as usize;
        let mut pid = 0;
        unsafe { GetWindowThreadProcessId(w, Some(&mut pid)) };
        let id = w.0 as isize;
        let target = match self.programs.get(&id) {
            Some((p, t)) if *p == pid => t.clone(),
            _ => {
                let exe = program(pid);
                // Store apps all live in one frame process: their app id tells them apart.
                let t = if exe.to_lowercase().ends_with("\\applicationframehost.exe") {
                    app_id(w).map(|i| format!(r"shell:AppsFolder\{i}")).unwrap_or_default()
                } else {
                    exe
                };
                if !t.is_empty() {
                    self.programs.insert(id, (pid, t.clone()));
                }
                t
            }
        };
        if class_of(w) == "Progman" {
            return None;
        }
        let mut title = String::from_utf16_lossy(&b[..n.min(b.len())]);
        if title.is_empty() && is_uac(&target) {
            title = "Windows is asking for permission".into();
        }
        Some(Win { hwnd: id, title, key: target.to_lowercase(), target })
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

/// Also the copy from before an update, when its window was left open.
fn is_rusttm(key: &str) -> bool {
    let name = key.rsplit('\\').next().unwrap_or("");
    name == "rusttm.exe" || (name.starts_with("rusttm.old-") && name.ends_with(".exe"))
}

/// Does the pin `target` stand for the program `key` (lower case)?
/// `resolved`: what a pinned shortcut points to, with its arguments.
pub fn matches(target: &str, resolved: Option<&(PathBuf, String)>, key: &str) -> bool {
    let t = target.to_lowercase();
    if t == key || (t == super::config::RUSTTM_TARGET && is_rusttm(key)) {
        return true;
    }
    // Apps from the Store that are ordinary programs: "Name_Publisher!App" lives in
    // …\\WindowsApps\\Name_version_cpu__Publisher\\.
    if let Some((name, publisher)) = t.strip_prefix("shell:appsfolder\\").and_then(|i| i.split_once('!')).and_then(|(f, _)| f.rsplit_once('_')) {
        let folder = key.split_once("\\windowsapps\\").and_then(|(_, k)| k.split('\\').next()).unwrap_or("");
        return !name.is_empty() && folder.starts_with(&format!("{name}_")) && folder.ends_with(&format!("_{publisher}"));
    }
    let Some((exe, args)) = resolved else { return false };
    let exe = exe.to_string_lossy().to_lowercase();
    if exe == key {
        return true;
    }
    // Discord, GitHub Desktop …: a small starter, or the version that was new when the shortcut
    // was made, stands for the program in the newest app-<version> folder next to it.
    let home = |p: &str| {
        let (dir, name) = p.rsplit_once('\\')?;
        let versioned = dir.rsplit_once('\\').filter(|(_, d)| d.starts_with("app-"));
        Some((versioned.map_or(dir, |(d, _)| d).to_string(), name.to_string(), versioned.is_some()))
    };
    if let (Some((d1, n1, _)), Some((d2, n2, true))) = (home(&exe), home(key))
        && d1 == d2
        && (n1 == n2 || (n1 == "update.exe" && !args.to_lowercase().contains(".exe")))
    {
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
    fn icons_keep_their_place() {
        let w = |hwnd: isize, key: &str| Win { hwnd, title: "t".into(), key: key.into(), target: key.into() };
        let mut o = Order::default();
        let ids = |v: &[Win]| v.iter().map(|w| w.hwnd).collect::<Vec<_>>();
        let mut v = vec![w(50, "a"), w(70, "b")];
        o.sort(&mut v);
        // A new window of b, and a new app, with lower numbers.
        let mut v = vec![w(10, "b"), w(20, "c"), w(50, "a"), w(70, "b")];
        o.sort(&mut v);
        assert_eq!(ids(&v), [50, 70, 10, 20]);
        // b's first window closes: b stays before c.
        let mut v = vec![w(10, "b"), w(20, "c"), w(50, "a")];
        o.sort(&mut v);
        assert_eq!(ids(&v), [50, 10, 20]);
        // Closed and opened again: at the end.
        let mut v = vec![w(10, "b"), w(20, "c")];
        o.sort(&mut v);
        let mut v = vec![w(5, "a"), w(10, "b"), w(20, "c")];
        o.sort(&mut v);
        assert_eq!(ids(&v), [10, 20, 5]);
    }

    #[test]
    fn pins_match_their_windows() {
        let r = |p: &str, a: &str| Some((PathBuf::from(p), a.to_string()));
        assert!(matches("rusttm:", None, r"c:\p\rusttm.exe") && !matches("rusttm:", None, r"c:\p\notrusttm.exe"));
        assert!(matches("rusttm:", None, r"c:\p\rusttm.old-123.exe") && !matches("rusttm:", None, r"c:\p\rusttm-setup.exe"));
        let pad = r"shell:AppsFolder\Microsoft.WindowsNotepad_8wekyb3d8bbwe!App";
        assert!(matches(pad, None, r"c:\program files\windowsapps\microsoft.windowsnotepad_11.2510.14.0_x64__8wekyb3d8bbwe\notepad\notepad.exe"));
        assert!(!matches(pad, None, r"c:\program files\windowsapps\microsoft.windowsnotepadx_1_x64__8wekyb3d8bbwe\n.exe") && !matches(pad, None, r"c:\windows\notepad.exe"));
        assert!(matches(r"C:\Apps\Steam.exe", None, r"c:\apps\steam.exe"));
        assert!(matches(r"C:\pins\Chrome.lnk", r(r"C:\G\chrome.exe", "").as_ref(), r"c:\g\chrome.exe"));
        let d = r(r"C:\L\Discord\Update.exe", "--processStart Discord.exe");
        assert!(matches(r"C:\pins\Discord.lnk", d.as_ref(), r"c:\l\discord\app-1.0.9\discord.exe"));
        assert!(matches(r"shell:AppsFolder\com.squirrel.Discord.Discord", r(r"C:\L\Discord\Update.exe", "").as_ref(), r"c:\l\discord\app-1.0.9\discord.exe"));
        for start in [r"C:\L\Discord\Discord.exe", r"C:\L\Discord\app-1.0.8\Discord.exe"] {
            assert!(matches(r"C:\pins\Discord.lnk", r(start, "").as_ref(), r"c:\l\discord\app-1.0.9\discord.exe"));
            assert!(!matches(r"C:\pins\Discord.lnk", r(start, "").as_ref(), r"c:\l\other\app-1.0.9\discord.exe"));
        }
        assert!(!matches(r"C:\pins\Discord.lnk", d.as_ref(), r"c:\evil\discord.exe"));
        assert!(!matches(r"C:\pins\Discord.lnk", d.as_ref(), r"c:\l\discord\app-1.0.9\other.exe"));
    }
}
