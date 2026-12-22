//! Search worker: apps, open windows, Windows settings, files and sums, ranked together and
//! by what you opened before. File names are read into memory when search is first opened,
//! refreshed when it's opened again later, and dropped after ten minutes without a search.
//! Nothing typed leaves the PC unless "Search the web" is chosen.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{RecvTimeoutError, Sender, channel};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use windows::Win32::Foundation::{CloseHandle, HWND, LPARAM};
use windows::Win32::Graphics::Dwm::{DWMWA_CLOAKED, DwmGetWindowAttribute};
use windows::Win32::Storage::FileSystem::{GetDriveTypeW, GetLogicalDrives};
use windows::Win32::System::Threading::{OpenProcess, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION, QueryFullProcessImageNameW};
use windows::Win32::UI::WindowsAndMessaging::{
    EnumWindows, GW_OWNER, GWL_EXSTYLE, GetWindow, GetWindowLongPtrW, GetWindowTextW, GetWindowThreadProcessId, IsIconic, IsWindow,
    IsWindowVisible, SW_RESTORE, SetForegroundWindow, ShowWindow, WS_EX_TOOLWINDOW,
};
use windows::core::{BOOL, HSTRING, PWSTR};

use super::apps::{self, ComGuard};
use super::hub::{Found, FoundKind};
use super::index::{Index, calc, name_score, words};

pub enum SearchCmd {
    /// The search tab was opened.
    Open,
    Query(String),
    /// The file list was just read: search again.
    Refresh,
    /// This result was opened with this query: rank it higher next time.
    Used(String, Found),
}

#[derive(Default)]
pub struct SearchOut {
    pub query: String,
    pub found: Vec<Found>,
    pub indexing: bool,
}

const KEEP: Duration = Duration::from_secs(600);
const FRESH: Duration = Duration::from_secs(120);
const MAX_FOUND: usize = 24;

fn now_secs() -> u32 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs() as u32)
}

/// What was opened before: target → (times, last time, name, kind is app, last query).
#[derive(Default, serde::Serialize, serde::Deserialize)]
struct History(HashMap<String, Used>);

#[derive(Clone, Default, serde::Serialize, serde::Deserialize)]
struct Used {
    n: u32,
    at: u32,
    name: String,
    app: bool,
    q: String,
}

fn history_path() -> Option<PathBuf> {
    std::env::var("APPDATA").ok().map(|a| PathBuf::from(a).join("RustTM").join("search-history.json"))
}

impl History {
    fn load() -> Self {
        history_path().and_then(|p| std::fs::read(p).ok()).and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default()
    }

    fn add(&mut self, q: &str, f: &Found) {
        let e = self.0.entry(f.target.clone()).or_default();
        *e = Used { n: e.n + 1, at: now_secs(), name: f.title.clone(), app: f.kind == FoundKind::App, q: q.trim().to_lowercase() };
        if self.0.len() > 400 {
            let mut t: Vec<u32> = self.0.values().map(|u| u.at).collect();
            t.sort_unstable();
            let cut = t[100];
            self.0.retain(|_, u| u.at > cut);
        }
        if let (Some(p), Ok(b)) = (history_path(), serde_json::to_vec(&self)) {
            let _ = p.parent().map(std::fs::create_dir_all);
            let _ = std::fs::write(p, b);
        }
    }

    fn boost(&self, target: &str, q: &str) -> f32 {
        let Some(u) = self.0.get(target) else { return 0.0 };
        let days = now_secs().saturating_sub(u.at) as f32 / 86_400.0;
        let habit = (1.0 + u.n as f32).ln() * 9.0 / (1.0 + days / 30.0);
        // Same words as last time: almost certainly the same thing again.
        let same = !q.is_empty() && !u.q.is_empty() && (u.q.starts_with(q) || q.starts_with(&u.q));
        habit.min(30.0) + if same { 25.0 } else { 0.0 }
    }
}

pub fn spawn(out: Arc<Mutex<SearchOut>>, notify: impl Fn() + Send + 'static) -> Sender<SearchCmd> {
    let (tx, rx) = channel::<SearchCmd>();
    let again = tx.clone();
    let _ = std::thread::Builder::new().name("companion-search".into()).spawn(move || {
        let _com = ComGuard::new();
        let index: Arc<Mutex<Option<Index>>> = Arc::default();
        // Bumped to end a running walk.
        let walk = Arc::new(AtomicU64::new(0));
        let mut walked: Option<Instant> = None;
        let mut last_use = Instant::now();
        let mut apps_list: Vec<apps::App> = Vec::new();
        let mut history = History::load();
        let mut query = String::new();
        loop {
            let first = match rx.recv_timeout(Duration::from_secs(if walked.is_some() { 60 } else { 86_400 })) {
                Ok(c) => c,
                Err(RecvTimeoutError::Timeout) => {
                    if walked.is_some() && last_use.elapsed() > KEEP {
                        walk.fetch_add(1, Ordering::Relaxed);
                        walked = None;
                        apps_list = Vec::new();
                        if let Ok(mut i) = index.lock() {
                            *i = None;
                        }
                    }
                    continue;
                }
                Err(RecvTimeoutError::Disconnected) => return,
            };
            last_use = Instant::now();
            // While typing fast only the newest text matters.
            for c in std::iter::once(first).chain(rx.try_iter()) {
                match c {
                    SearchCmd::Query(q) => query = q,
                    SearchCmd::Refresh => {}
                    SearchCmd::Used(q, f) => history.add(&q, &f),
                    SearchCmd::Open => {
                        if walked.is_none_or(|t| t.elapsed() > FRESH) {
                            walked = Some(Instant::now());
                            start_walk(&index, &walk, &out, &again);
                            apps_list = apps::installed_apps();
                        }
                    }
                }
            }
            let found = search(&query, &apps_list, &history, &index);
            if let Ok(mut o) = out.lock() {
                o.query = query.clone();
                o.found = found;
            }
            notify();
        }
    });
    tx
}

fn start_walk(index: &Arc<Mutex<Option<Index>>>, walk: &Arc<AtomicU64>, out: &Arc<Mutex<SearchOut>>, again: &Sender<SearchCmd>) {
    let id = walk.fetch_add(1, Ordering::Relaxed) + 1;
    let (index, walk, out, again) = (index.clone(), walk.clone(), out.clone(), again.clone());
    // Only say "reading your files" when there's nothing to search yet.
    if index.lock().is_ok_and(|i| i.is_none())
        && let Ok(mut o) = out.lock()
    {
        o.indexing = true;
    }
    let _ = std::thread::Builder::new().name("companion-index".into()).spawn(move || {
        let ix = Index::build(&roots(), || walk.load(Ordering::Relaxed) != id);
        if walk.load(Ordering::Relaxed) == id {
            if let Ok(mut i) = index.lock() {
                *i = Some(ix);
            }
            if let Ok(mut o) = out.lock() {
                o.indexing = false;
            }
            let _ = again.send(SearchCmd::Refresh);
        }
    });
}

/// The user's folder, then every fixed drive (Windows' own folders are skipped).
fn roots() -> Vec<PathBuf> {
    let mut v = Vec::new();
    let home = std::env::var("USERPROFILE").map(PathBuf::from).unwrap_or_default();
    if home.is_dir() {
        v.push(home);
    }
    let mask = unsafe { GetLogicalDrives() };
    for i in 0..26u8 {
        if mask & (1 << i) == 0 {
            continue;
        }
        let d = format!("{}:", (b'A' + i) as char);
        const FIXED: u32 = 3;
        if unsafe { GetDriveTypeW(&HSTRING::from(format!(r"{d}\"))) } == FIXED {
            v.push(PathBuf::from(format!(r"{d}\")));
        }
    }
    v
}

fn found(kind: FoundKind, title: &str, sub: String, target: String, score: f32) -> Found {
    Found { kind, title: title.to_string(), sub, target, score, tex: None }
}

fn short_folder(p: &Path) -> String {
    let s = p.parent().map(|d| d.display().to_string()).unwrap_or_default();
    match std::env::var("USERPROFILE") {
        Ok(h) => match s.strip_prefix(&h).and_then(|r| r.strip_prefix('\\')) {
            Some(r) => r.replace('\\', " › "),
            None => s,
        },
        _ => s,
    }
}

fn search(query: &str, apps_list: &[apps::App], history: &History, index: &Mutex<Option<Index>>) -> Vec<Found> {
    let q = query.trim().to_lowercase();
    let ws = words(&q);
    let mut v: Vec<Found> = Vec::new();
    if ws.is_empty() {
        // Nothing typed yet: what you open most, then the newest files.
        let mut used: Vec<(f32, &String, &Used)> = history.0.iter().map(|(t, u)| (history.boost(t, ""), t, u)).collect();
        used.sort_by(|a, b| b.0.total_cmp(&a.0));
        for (s, t, u) in used.into_iter().take(6) {
            let p = Path::new(t);
            if u.app {
                v.push(found(FoundKind::App, &u.name, String::new(), t.clone(), s));
            } else if p.is_absolute() && p.exists() {
                let kind = if p.is_dir() { FoundKind::Folder } else { FoundKind::File };
                v.push(found(kind, &u.name, short_folder(p), t.clone(), s));
            }
        }
        if let Ok(g) = index.lock()
            && let Some(ix) = g.as_ref()
        {
            for (name, p) in ix.recent(12) {
                let t = p.display().to_string();
                if !v.iter().any(|f| f.target == t) {
                    v.push(found(FoundKind::File, &name, short_folder(&p), t, 0.0));
                }
            }
        }
        return v;
    }
    if let Some(r) = calc(&q) {
        v.push(found(FoundKind::Calc, &r, "Enter copies the result".into(), r.clone(), 1000.0));
    }
    for a in apps_list {
        if let Some(s) = name_score(&a.name, "", &ws) {
            // Uninstallers and help files are rarely what anyone wants.
            let l = a.name.to_lowercase();
            let junk = ["uninstall", "readme", "release notes", "website", "documentation"].iter().any(|j| l.contains(j) && !q.contains(j));
            let s = s + 26.0 + history.boost(&a.target, &q) - if junk { 50.0 } else { 0.0 };
            v.push(found(FoundKind::App, &a.name, String::new(), a.target.clone(), s));
        }
    }
    for w in open_windows() {
        if let Some(s) = name_score(&w.title, &w.app, &ws) {
            v.push(found(FoundKind::Window, &w.title, w.app.clone(), format!("{}|{}", w.hwnd, w.exe), s + 12.0));
        }
    }
    for (name, extra, uri) in SETTINGS {
        if let Some(s) = name_score(name, extra, &ws) {
            v.push(found(FoundKind::Setting, name, String::new(), uri.to_string(), s + 8.0 + history.boost(uri, &q)));
        }
    }
    if let Ok(g) = index.lock()
        && let Some(ix) = g.as_ref()
    {
        for (s, name, p, dir) in ix.find(&ws, now_secs(), 16, |p| history.boost(&p.to_string_lossy(), &q)) {
            let kind = if dir { FoundKind::Folder } else { FoundKind::File };
            v.push(found(kind, &name, short_folder(&p), p.display().to_string(), s));
        }
    }
    v.sort_by(|a, b| b.score.total_cmp(&a.score));
    v.truncate(MAX_FOUND);
    v.push(found(FoundKind::Web, &format!("Search the web for “{}”", query.trim()), String::new(), query.trim().to_string(), 0.0));
    v
}

/// Open a result. `reveal` shows files in their folder instead. Returns text to copy, for sums.
pub fn open(f: &Found, reveal: bool) -> Option<String> {
    super::launch::allow_foreground();
    match f.kind {
        FoundKind::Calc => return Some(f.target.clone()),
        FoundKind::Web => crate::sys::winutil::search_online(&f.target),
        FoundKind::Window => {
            let h = f.target.split('|').next().and_then(|h| h.parse::<isize>().ok()).unwrap_or(0);
            let h = HWND(h as *mut _);
            unsafe {
                if IsWindow(Some(h)).as_bool() {
                    if IsIconic(h).as_bool() {
                        let _ = ShowWindow(h, SW_RESTORE);
                    }
                    let _ = SetForegroundWindow(h);
                }
            }
        }
        FoundKind::File | FoundKind::Folder if reveal => crate::sys::winutil::open_file_location(Path::new(&f.target)),
        _ => apps::launch(&f.target, ""),
    }
    None
}

/// What the icon worker should load for this result, if it has a picture of its own.
pub fn icon_target(f: &Found) -> Option<&str> {
    match f.kind {
        FoundKind::App => Some(&f.target),
        FoundKind::Window => f.target.split_once('|').map(|(_, exe)| exe).filter(|e| !e.is_empty()),
        FoundKind::File if f.target.to_lowercase().ends_with(".exe") || f.target.to_lowercase().ends_with(".lnk") => Some(&f.target),
        _ => None,
    }
}

struct Win {
    hwnd: isize,
    title: String,
    app: String,
    exe: String,
}

/// Windows you could Alt+Tab to.
fn open_windows() -> Vec<Win> {
    unsafe extern "system" fn cb(h: HWND, lp: LPARAM) -> BOOL {
        unsafe {
            let v = &mut *(lp.0 as *mut Vec<Win>);
            if !IsWindowVisible(h).as_bool()
                || GetWindow(h, GW_OWNER).is_ok_and(|o| !o.is_invalid())
                || GetWindowLongPtrW(h, GWL_EXSTYLE) as u32 & WS_EX_TOOLWINDOW.0 != 0
            {
                return BOOL(1);
            }
            let mut cloaked = 0u32;
            let _ = DwmGetWindowAttribute(h, DWMWA_CLOAKED, (&raw mut cloaked).cast(), 4);
            let mut buf = [0u16; 256];
            let n = GetWindowTextW(h, &mut buf);
            if cloaked != 0 || n <= 0 {
                return BOOL(1);
            }
            let title = String::from_utf16_lossy(&buf[..n as usize]);
            let mut pid = 0;
            GetWindowThreadProcessId(h, Some(&mut pid));
            let exe = exe_of(pid).unwrap_or_default();
            let app = Path::new(&exe).file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
            if title != "Program Manager" {
                v.push(Win { hwnd: h.0 as isize, title, app, exe });
            }
            BOOL(1)
        }
    }
    let mut v: Vec<Win> = Vec::new();
    unsafe {
        let _ = EnumWindows(Some(cb), LPARAM(&mut v as *mut _ as isize));
    }
    v
}

fn exe_of(pid: u32) -> Option<String> {
    unsafe {
        let h = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
        let mut buf = [0u16; 1024];
        let mut n = buf.len() as u32;
        let r = QueryFullProcessImageNameW(h, PROCESS_NAME_WIN32, PWSTR(buf.as_mut_ptr()), &mut n);
        let _ = CloseHandle(h);
        r.ok().map(|_| String::from_utf16_lossy(&buf[..n as usize]))
    }
}

/// (name, other words for it, address).
const SETTINGS: &[(&str, &str, &str)] = &[
    ("Display", "screen resolution brightness scale hdr refresh rate monitor", "ms-settings:display"),
    ("Graphics settings", "gpu hardware scheduling game", "ms-settings:display-advancedgraphics"),
    ("Night light", "blue light warm", "ms-settings:nightlight"),
    ("Sound", "audio volume speaker headphones output input", "ms-settings:sound"),
    ("Volume mixer", "app volume sound", "ms-settings:apps-volume"),
    ("Notifications", "do not disturb focus alerts", "ms-settings:notifications"),
    ("Power & battery", "sleep screen off energy", "ms-settings:powersleep"),
    ("Storage", "disk space cleanup drive", "ms-settings:storagesense"),
    ("Multitasking", "snap windows desktops", "ms-settings:multitasking"),
    ("Activation", "windows key licence", "ms-settings:activation"),
    ("Troubleshoot", "fix problems", "ms-settings:troubleshoot"),
    ("Recovery", "reset pc", "ms-settings:recovery"),
    ("Remote Desktop", "rdp", "ms-settings:remotedesktop"),
    ("Clipboard settings", "history", "ms-settings:clipboard"),
    ("About this PC", "specs device name version", "ms-settings:about"),
    ("Bluetooth & devices", "pair headset controller", "ms-settings:bluetooth"),
    ("Printers & scanners", "print", "ms-settings:printers"),
    ("Mouse", "pointer speed cursor", "ms-settings:mousetouchpad"),
    ("Touchpad", "gestures", "ms-settings:devices-touchpad"),
    ("Typing", "keyboard autocorrect", "ms-settings:typing"),
    ("Wi-Fi", "wireless internet network", "ms-settings:network-wifi"),
    ("Ethernet", "network cable dns ip", "ms-settings:network-ethernet"),
    ("Network & internet", "status", "ms-settings:network-status"),
    ("VPN", "network private", "ms-settings:network-vpn"),
    ("Mobile hotspot", "share internet", "ms-settings:network-mobilehotspot"),
    ("Proxy", "network", "ms-settings:network-proxy"),
    ("Background", "wallpaper desktop picture", "ms-settings:personalization-background"),
    ("Colours", "colors accent dark mode light theme", "ms-settings:colors"),
    ("Themes", "personalise personalize icons", "ms-settings:themes"),
    ("Lock screen", "", "ms-settings:lockscreen"),
    ("Start menu settings", "", "ms-settings:personalization-start"),
    ("Taskbar settings", "", "ms-settings:taskbar"),
    ("Fonts", "", "ms-settings:fonts"),
    ("Installed apps", "uninstall remove programs", "ms-settings:appsfeatures"),
    ("Default apps", "browser open with", "ms-settings:defaultapps"),
    ("Startup apps", "boot autostart", "ms-settings:startupapps"),
    ("Your account", "user profile", "ms-settings:yourinfo"),
    ("Sign-in options", "password pin windows hello fingerprint", "ms-settings:signinoptions"),
    ("Date & time", "clock timezone", "ms-settings:dateandtime"),
    ("Language & region", "arabic english keyboard layout", "ms-settings:regionlanguage"),
    ("Game Mode", "gaming", "ms-settings:gaming-gamemode"),
    ("Game captures", "recording", "ms-settings:gaming-gamedvr"),
    ("Accessibility", "ease of access magnifier narrator contrast", "ms-settings:easeofaccess"),
    ("Microphone privacy", "permission", "ms-settings:privacy-microphone"),
    ("Camera privacy", "webcam permission", "ms-settings:privacy-webcam"),
    ("Location privacy", "", "ms-settings:privacy-location"),
    ("Windows Security", "defender antivirus firewall", "windowsdefender:"),
    ("Windows Update", "updates check", "ms-settings:windowsupdate"),
    ("For developers", "developer mode", "ms-settings:developers"),
    ("Control Panel", "", "control.exe"),
    ("Device Manager", "drivers hardware", "devmgmt.msc"),
    ("Disk Management", "partition format drive", "diskmgmt.msc"),
    ("Environment variables", "path system properties", "SystemPropertiesAdvanced.exe"),
    ("Registry Editor", "regedit", "regedit.exe"),
    ("Services", "", "services.msc"),
    ("Event Viewer", "logs", "eventvwr.msc"),
];
