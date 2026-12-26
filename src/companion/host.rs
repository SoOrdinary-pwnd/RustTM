//! The companion process: a hidden host window (commands from RustTM, tray icon, worker
//! notifications) and the two layered windows (island, mini monitor), all on one thread.
//! Workers (stats, media, lyrics, weather, icons) run on their own threads and post a message
//! when something changed.
//!
//! The message loop waits on messages *and* the frame pacer's high-resolution timer
//! (`MsgWaitForMultipleObjectsEx`), so frames land right after each vblank while something
//! animates, and nothing runs at all while idle.

use std::cell::RefCell;
use std::collections::HashMap;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::mpsc::Sender;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use egui::{PointerButton, Pos2, Rect, TextureHandle, Vec2, pos2, vec2};
use windows::Win32::Foundation::{
    CloseHandle, ERROR_ALREADY_EXISTS, GetLastError, HWND, LPARAM, LRESULT, POINT, RECT, WAIT_OBJECT_0, WPARAM,
};
use windows::Win32::Graphics::Gdi::{
    EnumDisplayMonitors, HDC, HMONITOR, MONITOR_DEFAULTTONEAREST, MONITOR_DEFAULTTOPRIMARY, MonitorFromPoint,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Threading::{AttachThreadInput, CreateMutexW, GetCurrentThreadId};
use windows::Win32::UI::HiDpi::{GetDpiForWindow, GetSystemMetricsForDpi};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, GetKeyState, MOD_ALT, MOD_CONTROL, MOD_NOREPEAT, MOD_WIN, RegisterHotKey, ReleaseCapture, SetCapture, SetFocus, UnregisterHotKey,
    VK_CONTROL, VK_SHIFT, VK_SPACE,
};
use windows::Win32::UI::Shell::{NIF_ICON, NIF_INFO, NIF_MESSAGE, NIF_TIP, NIIF_INFO, NIM_ADD, NIM_DELETE, NIM_MODIFY, NOTIFYICONDATAW, Shell_NotifyIconW};
use windows::Win32::UI::WindowsAndMessaging::{
    CS_HREDRAW, CS_VREDRAW, ChangeWindowMessageFilterEx, CreateWindowExW, DefWindowProcW,
    DestroyIcon, DispatchMessageW, GA_ROOT, GetAncestor, GetCursorPos, GetForegroundWindow, GetWindowThreadProcessId, IsIconic, IsWindow, IsWindowVisible, SW_RESTORE, ShowWindowAsync, WM_CHAR, WM_CLIPBOARDUPDATE, WM_CLOSE,
    WM_HOTKEY, WM_KEYDOWN, WM_KILLFOCUS, WM_MOUSEWHEEL, WM_SYSCHAR, WM_SYSCOMMAND, SC_KEYMENU, HICON, HTCLIENT, IDC_ARROW, IDC_HAND,
    IDI_APPLICATION, IMAGE_ICON, LR_DEFAULTCOLOR, LoadCursorW, LoadIconW, LoadImageW, MA_NOACTIVATE, 
    MSG, MSGFLT_ALLOW, MWMO_INPUTAVAILABLE, MsgWaitForMultipleObjectsEx,
    PM_REMOVE, PeekMessageW, PostMessageW, PostQuitMessage, QS_ALLINPUT, RegisterClassExW, RegisterWindowMessageW,
    SM_CXICON, SM_CXSMICON, SPI_SETWORKAREA, SetCursor, SetForegroundWindow, 
    TranslateMessage, WINDOW_EX_STYLE, WM_APP, WM_CAPTURECHANGED, WM_CONTEXTMENU, WM_DESTROY,
    WM_DISPLAYCHANGE, WM_DPICHANGED, WM_ENDSESSION, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MBUTTONUP, WM_MOUSEACTIVATE, WM_MOUSEMOVE, 
    WM_POWERBROADCAST, WM_QUIT, WM_RBUTTONDOWN, WM_RBUTTONUP, WM_SETCURSOR, WM_SETTINGCHANGE, WNDCLASSEXW, WS_EX_TOOLWINDOW,
    WS_POPUP, WindowFromPoint,
};
use windows::core::{BOOL, PCWSTR, w};

use super::anim::Spring;
use super::config::{self, Config, MiniCorner};
use super::dock::{self, Ask, Dock};
use super::dock_ui::Hit;
use super::dock_ui::Icon;
use super::glyphs::G;
use super::menu::{self, Place};
use super::menu_ui::{Head, Menu};
use super::hub::{ClipKind, FoundKind, Page};
use super::hub_host::{How, Hub, Next, Snap};
use super::island::{self, IslandUi};
use super::media::MediaCmd;
use super::mini::{self, MiniUi};
use super::pacer::Pacer;
use super::place::{Area, Placement};
use super::state::{Art, Clock, LyricsState, Shared};
use super::surface::{Surface, monitor_info, monitor_name, monitor_scale};
use super::weather::WeatherCmd;
use super::{apps, clips, fonts, launch, look, lyrics, media, power, search, stats, text, tools, weather};
use crate::sys::companion::{Cmd, MUTEX_NAME, WINDOW_CLASS, message_id};

pub const SURFACE_CLASS: PCWSTR = w!("RustTM.Companion.Surface");
const WM_APP_STATS: u32 = WM_APP + 1;
const WM_APP_MEDIA: u32 = WM_APP + 2;
const WM_APP_RELAYOUT: u32 = WM_APP + 3;
const WM_APP_ICONS: u32 = WM_APP + 4;
const WM_APP_HUB: u32 = WM_APP + 5;
const WM_APP_COLOR: u32 = WM_APP + 6;
const WM_APP_TRAY: u32 = WM_APP + 10;
const WM_APP_DOCK: u32 = WM_APP + 7;
const HOTKEY_SEARCH: i32 = 1;
const WM_MOUSELEAVE: u32 = 0x02A3;
const WM_WTSSESSION_CHANGE: u32 = 0x02B1;
const WM_DWMCOLORIZATIONCOLORCHANGED: u32 = 0x0320;
const TRAY_ID: u32 = 1;

static CMD_MSG: AtomicU32 = AtomicU32::new(0);
static TASKBAR_CREATED: AtomicU32 = AtomicU32::new(0);
static SHELL_HOOK: AtomicU32 = AtomicU32::new(0);
static FPS_MSG: AtomicU32 = AtomicU32::new(0);

thread_local! {
    static APP: RefCell<Option<App>> = const { RefCell::new(None) };
}

/// Run `f` on the app unless it is already borrowed (re-entrant message).
fn with_app<R>(f: impl FnOnce(&mut App) -> R) -> Option<R> {
    APP.with(|a| a.try_borrow_mut().ok().and_then(|mut g| g.as_mut().map(f)))
}

/// Things that must run outside the app borrow (they pump messages).
enum Op {
    TrayMenu,
    MiniMenu,
    IslandMenu,
    /// Right-click on shortcut tile `n` of the island's dock.
    TileMenu(usize),
    /// Right-click on a search result.
    FoundMenu(usize),
    /// Something from one of the island's tabs.
    Hub(Next),
    Dock(Ask),
    Quit,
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

#[link(name = "user32")]
unsafe extern "system" {
    fn SetProcessDpiAwarenessContext(value: isize) -> i32;
}

#[link(name = "wtsapi32")]
unsafe extern "system" {
    fn WTSRegisterSessionNotification(hwnd: HWND, flags: u32) -> BOOL;
    fn WTSUnRegisterSessionNotification(hwnd: HWND) -> BOOL;
}

fn local_clock() -> Clock {
    let mut st = SystemTime::default();
    unsafe { GetLocalTime(&mut st) };
    Clock {
        h: st.hour as u32,
        m: st.minute as u32,
        s: st.second as u32,
        weekday: st.day_of_week as u32,
        day: st.day as u32,
        month: st.month as u32,
        year: st.year as i32,
        millis: st.millis as u32,
    }
}

fn hwnd_from(v: isize) -> HWND {
    HWND(v as *mut std::ffi::c_void)
}

fn post(host: isize, msg: u32) {
    unsafe {
        let _ = PostMessageW(Some(hwnd_from(host)), msg, WPARAM(0), LPARAM(0));
    }
}

/// A tab's worker has news (called from any thread).
pub fn hub_changed(host: isize) {
    post(host, WM_APP_HUB);
}

/// The dock's process list has news (called from its worker).
pub fn dock_changed(host: isize) {
    post(host, WM_APP_DOCK);
}

fn cursor() -> (i32, i32) {
    let mut p = POINT::default();
    let _ = unsafe { GetCursorPos(&mut p) };
    (p.x, p.y)
}

fn primary_monitor() -> HMONITOR {
    unsafe { MonitorFromPoint(POINT { x: 0, y: 0 }, MONITOR_DEFAULTTOPRIMARY) }
}

pub fn all_monitors() -> Vec<HMONITOR> {
    unsafe extern "system" fn cb(m: HMONITOR, _: HDC, _: *mut RECT, lp: LPARAM) -> BOOL {
        let v = unsafe { &mut *(lp.0 as *mut Vec<HMONITOR>) };
        v.push(m);
        BOOL(1)
    }
    let mut v: Vec<HMONITOR> = Vec::new();
    unsafe {
        let _ = EnumDisplayMonitors(None, None, Some(cb), LPARAM(&mut v as *mut _ as isize));
    }
    v
}

fn area(r: RECT) -> Area {
    Area { left: r.left, top: r.top, right: r.right, bottom: r.bottom }
}

/// Straight RGBA, `w × h`, box-filtered to `size × size` (or as is if already that small).
pub fn to_image(w: usize, h: usize, rgba: &[u8], size: usize) -> egui::ColorImage {
    if w == size && h == size {
        return egui::ColorImage::from_rgba_unmultiplied([w, h], rgba);
    }
    if w >= size && h >= size {
        let px = crate::sys::fileinfo::downscale_rgba(w, h, rgba, size);
        return egui::ColorImage::from_rgba_unmultiplied([size, size], &px);
    }
    // Smaller than wanted: bilinear upscale.
    let img = image::RgbaImage::from_raw(w as u32, h as u32, rgba.to_vec()).unwrap_or_default();
    let up = image::imageops::resize(&img, size as u32, size as u32, image::imageops::FilterType::Triangle);
    egui::ColorImage::from_rgba_unmultiplied([size, size], up.as_raw())
}

type IconCache = Arc<Mutex<HashMap<String, Option<Arc<(usize, usize, Vec<u8>)>>>>>;

/// RustTM's own icon, for menus that show pictures only.
pub fn own_icon() -> Option<(usize, usize, Vec<u8>)> {
    let i = crate::ui::logo::icon_data();
    Some((i.width as usize, i.height as usize, i.rgba))
}

/// Loads app icons on a COM thread; posts WM_APP_ICONS when one is ready.
fn spawn_icon_worker(cache: IconCache, notify: impl Fn() + Send + 'static) -> Sender<String> {
    let (tx, rx) = std::sync::mpsc::channel::<String>();
    let _ = std::thread::Builder::new().name("companion-icons".into()).spawn(move || {
        let _com = apps::ComGuard::new();
        while let Ok(target) = rx.recv() {
            let icon = apps::icon(&target, 96).map(Arc::new);
            if let Ok(mut c) = cache.lock() {
                c.insert(target, icon);
            }
            notify();
        }
    });
    tx
}

/// Host-side press on the island (not on a button): a click, or the start of a drag.
struct Press {
    at: Instant,
    start: (i32, i32),
}

struct IslandWin {
    s: Surface,
    ui: IslandUi,
    mon: HMONITOR,
    mon_name: String,
    place: Placement,
    /// Window size in points (grows to fit what the island needs).
    win: Vec2,
    out: island::Output,
    hover: bool,
    next_poll: Option<Instant>,
    art: Option<(u64, usize, [TextureHandle; 4])>,
    dock_tex: HashMap<String, TextureHandle>,
    clip_tex: HashMap<u64, TextureHandle>,
    press: Option<Press>,
    /// Dragging: which point of the pill the cursor holds.
    drag: Option<Vec2>,
    /// After a drop, the pill glides into its snapped spot (offset in physical pixels).
    settle: (Spring, Spring),
    settle_t: Option<Instant>,
    /// Window origin of the last frame (physical pixels).
    origin: (i32, i32),
    fs_hidden: bool,
    passage: Option<Passage>,
}

/// A window appearing or leaving: when it began, and which of the two.
#[derive(Clone, Copy)]
struct Passage {
    since: Instant,
    leaving: bool,
}

impl Passage {
    fn length(self) -> f32 {
        if self.leaving { 0.24 } else { 0.28 }
    }

    /// 0 = fully here, 1 = gone; the bool says it is over.
    fn at(self, t: Instant) -> (f32, bool) {
        let x = (t.saturating_duration_since(self.since).as_secs_f32() / self.length()).min(1.0);
        // Leaving picks up speed; appearing settles gently.
        let gone = if self.leaving { x * x * (3.0 - 2.0 * x) } else { (1.0 - x).powi(3) };
        (gone, x >= 1.0)
    }

    fn begin(leaving: bool) -> Self {
        Self { since: Instant::now(), leaving }
    }
}

fn opacity(gone: f32) -> u8 {
    ((1.0 - gone).clamp(0.0, 1.0) * 255.0).round() as u8
}

/// The fullscreen app in front (see `App::track_game`).
struct GameTrack {
    pid: u32,
    cpu: Option<u64>,
    at: Instant,
    hits: u32,
    game: bool,
}

struct App {
    host: HWND,
    cfg: Config,
    h24_windows: bool,
    shared: Arc<Shared>,
    city: Arc<Mutex<String>>,
    media_tx: Sender<MediaCmd>,
    weather_tx: Sender<WeatherCmd>,
    icon_tx: Sender<String>,
    icons: IconCache,
    pacer: Pacer,
    island: Option<IslandWin>,
    mini: Option<Surface>,
    mini_ui: MiniUi,
    mini_fs_hidden: bool,
    mini_passage: Option<Passage>,
    dock: Option<Box<Dock>>,
    /// "Exit background": quit once both windows have left.
    quitting: bool,
    tray_icon: HICON,
    tray_added: bool,
    last_island_key: u64,
    tip_at: Instant,
    topmost_at: Instant,
    /// The fullscreen app in front, and whether it behaves like a game.
    game: Option<GameTrack>,
    /// Whether the program in front is a game.
    judged: Option<(u32, crate::gaming::Verdict)>,
    fps: crate::sys::fps::Remote,
    /// `settings.toml` (the main app's theme) as last read, and when it was last checked.
    theme_mtime: Option<std::time::SystemTime>,
    theme_at: Instant,
    hub: Hub,
    /// Work for after the current borrow ends.
    pending: Vec<Op>,
    /// The app that had the keyboard before the search box.
    prev_focus: HWND,
    /// The dock's search button was last clicked.
    search_at: Instant,
    /// Seconds since the start, until the first clean-up.
    settled: u8,
    /// Shortcut registered for search (`Config::search_key`).
    hotkey: String,
}

impl App {
    fn view_cfg(&self) -> island::ViewCfg {
        island::ViewCfg {
            seconds: self.cfg.show_seconds,
            h24: self.cfg.clock_24h.unwrap_or(self.h24_windows),
            fahrenheit: self.cfg.fahrenheit,
            weather: self.cfg.show_weather,
            lyrics: self.cfg.show_lyrics,
            stats: self.cfg.island_stats,
            lyric_lines: self.cfg.lyric_lines.clamp(3, 7),
            power: self.cfg.power_button,
            date: self.cfg.show_date,
            month_first: self.cfg.month_first,
        }
    }

    // ---------------- tray ----------------

    fn tray_data(&self) -> NOTIFYICONDATAW {
        NOTIFYICONDATAW {
            cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
            hWnd: self.host,
            uID: TRAY_ID,
            ..Default::default()
        }
    }

    fn tray_add(&mut self) {
        let mut nid = self.tray_data();
        nid.uFlags = NIF_ICON | NIF_MESSAGE | NIF_TIP;
        nid.uCallbackMessage = WM_APP_TRAY;
        nid.hIcon = self.tray_icon;
        set_tip(&mut nid.szTip, "RustTM");
        self.tray_added = unsafe { Shell_NotifyIconW(NIM_ADD, &nid) }.as_bool();
    }

    /// Reload the tray icon at the current DPI (crisp after a scale change).
    fn tray_refresh_icon(&mut self) {
        let new = load_icon(self.host, true);
        if new.is_invalid() {
            return;
        }
        let old = std::mem::replace(&mut self.tray_icon, new);
        if self.tray_added {
            let mut nid = self.tray_data();
            nid.uFlags = NIF_ICON;
            nid.hIcon = self.tray_icon;
            unsafe {
                let _ = Shell_NotifyIconW(NIM_MODIFY, &nid);
            }
        }
        if !old.is_invalid() {
            unsafe {
                let _ = DestroyIcon(old);
            }
        }
    }

    fn tray_tip(&mut self, text: &str) {
        if !self.tray_added {
            return;
        }
        let mut nid = self.tray_data();
        nid.uFlags = NIF_TIP;
        set_tip(&mut nid.szTip, text);
        unsafe {
            let _ = Shell_NotifyIconW(NIM_MODIFY, &nid);
        }
    }

    /// A Windows notification from the tray icon.
    fn tray_notify(&mut self, title: &str, text: &str) {
        if !self.tray_added {
            return;
        }
        let mut nid = self.tray_data();
        nid.uFlags = NIF_INFO;
        nid.dwInfoFlags = NIIF_INFO;
        for (dst, src) in [(&mut nid.szInfo[..], text), (&mut nid.szInfoTitle[..], title)] {
            let n = dst.len() - 1;
            for (d, c) in dst[..n].iter_mut().zip(src.encode_utf16()) {
                *d = c;
            }
        }
        unsafe {
            let _ = Shell_NotifyIconW(NIM_MODIFY, &nid);
        }
    }

    fn tray_remove(&mut self) {
        if self.tray_added {
            let nid = self.tray_data();
            unsafe {
                let _ = Shell_NotifyIconW(NIM_DELETE, &nid);
            }
            self.tray_added = false;
        }
    }

    // ---------------- theme (follows the main app's Appearance settings) ----------------

    /// Read the main app's theme from `settings.toml` (read-only) and use it for the island
    /// and the mini monitor; `animate` cross-fades (~300 ms) from the colours on screen.
    fn load_theme(&mut self, animate: bool) {
        self.theme_at = Instant::now();
        self.theme_mtime = settings_mtime();
        let t = crate::settings::Settings::load().island_theme();
        let theme = look::Theme { light: t.light, bg: t.bg, grad: t.grad, alpha: t.alpha, text: t.text, accent: t.accent, round: t.round };
        if look::set_theme(theme, animate) {
            self.redraw_island();
            if let Some(m) = self.mini.as_mut() {
                m.request(Instant::now());
            }
        }
    }

    /// Cheap check (one file time stamp) for theme changes made while no message reached us,
    /// e.g. settings.toml edited by hand or saved by an older RustTM.
    fn check_theme_file(&mut self) {
        if self.theme_at.elapsed() >= Duration::from_secs(4) {
            self.theme_at = Instant::now();
            if settings_mtime() != self.theme_mtime {
                self.load_theme(true);
            }
        }
    }

    /// The "+" tile: open RustTM's Settings on the island's shortcuts with the app picker
    /// open (the island itself never takes the keyboard focus, so the picker lives there).
    fn add_shortcut(&mut self) {
        self.collapse_island();
        config::request_add_shortcut();
        open_settings("settings");
    }

    fn remove_shortcut(&mut self, i: usize) {
        if i < self.cfg.shortcuts.len() {
            self.cfg.shortcuts.remove(i);
            self.cfg.save();
            self.apply_config();
        }
    }

    // ---------------- windows ----------------

    fn apply_config(&mut self) {
        if let Ok(mut c) = self.city.lock()
            && *c != self.cfg.city
        {
            *c = self.cfg.city.clone();
            let _ = self.weather_tx.send(WeatherCmd::Reload);
        }
        if self.cfg.island && self.island.is_none() {
            self.create_island();
        } else if !self.cfg.island {
            self.leave_island();
        } else if let Some(iw) = self.island.as_mut() {
            if iw.passage.is_some_and(|p| p.leaving) {
                iw.passage = Some(Passage::begin(false));
            }
            // Position may have been reset from Settings.
            let want_mon = find_monitor(&self.cfg.island_monitor);
            if want_mon != iw.mon || self.cfg.spot(&iw.mon_name) != iw.place {
                self.island = None;
                self.create_island();
            }
        }
        self.hub.set_clip_on(self.cfg.clipboard_history);
        self.set_hotkey();
        self.request_icons();
        if self.cfg.mini && self.mini.is_none() {
            self.create_mini();
        } else if !self.cfg.mini {
            self.leave_mini();
        } else if self.mini.is_some() {
            if self.mini_passage.is_some_and(|p| p.leaving) {
                self.mini_passage = Some(Passage::begin(false));
            }
            self.place_mini();
        }
        self.sync_dock();
        self.redraw_island();
        if let Some(m) = self.mini.as_mut() {
            m.request(Instant::now());
        }
    }

    /// Bring the dock in line with the settings.
    fn sync_dock(&mut self) {
        if !self.cfg.dock.on || self.quitting {
            if let Some(d) = self.dock.as_mut().filter(|d| !d.leaving) {
                d.begin_leave();
            }
            return;
        }
        if self.cfg.dock.pins.is_none() {
            self.cfg.dock.pins = Some(super::wins::taskbar_pins());
            // Like the taskbar it replaces. That also keeps the desktop icons where they are:
            // Windows moves them when the free part of the screen changes size.
            self.cfg.dock.auto_hide = crate::sys::taskbar::hides_itself();
            self.cfg.save();
        }
        if !self.cfg.dock.rusttm_added {
            self.cfg.dock.rusttm_added = true;
            let pins = self.cfg.dock.pins.get_or_insert_default();
            // Its own shortcut may be pinned to the taskbar already: one is enough.
            pins.retain(|p| !p.target.to_lowercase().ends_with("\\rusttm.lnk"));
            pins.push(config::Shortcut { name: "RustTM".into(), target: config::RUSTTM_TARGET.into() });
            self.cfg.save();
        }
        let mon = primary_monitor();
        if self.dock.as_ref().is_some_and(|d| d.leaving || d.outdated(&self.cfg.dock, mon)) {
            self.dock = None;
        }
        match self.dock.as_mut() {
            Some(d) => d.configure(&self.cfg.dock),
            None => {
                self.dock = Dock::new(self.host, SURFACE_CLASS, mon, &self.cfg.dock).map(Box::new);
                match self.dock.as_mut() {
                    Some(d) => d.s.min_gap = self.pacer.period.mul_f32(0.9),
                    // Never without a taskbar.
                    None => crate::sys::taskbar::restore(),
                }
            }
        }
    }

    /// Change one of the dock's settings.
    fn edit_dock(&mut self, f: impl FnOnce(&mut config::DockCfg)) {
        f(&mut self.cfg.dock);
        self.cfg.save();
        self.sync_dock();
    }

    /// Put what was dropped on (or chosen for) the dock into it.
    fn pin_new(&mut self) {
        let new = self.dock.as_mut().map(|d| d.take_new()).unwrap_or_default();
        if !new.is_empty() {
            self.edit_dock(|c| {
                let pins = c.pins.get_or_insert_default();
                new.into_iter().for_each(|(s, at)| dock::place(pins, s, at));
            });
        }
    }

    /// No name above the dock's icons (drawn right away) while a menu is open.
    fn quiet_dock(&mut self, on: bool) {
        let h24 = self.cfg.clock_24h.unwrap_or(self.h24_windows);
        let Some(d) = self.dock.as_mut() else { return };
        d.quiet(on);
        if on {
            let (asks, _) = d.tick(Instant::now(), Instant::now, &self.cfg, h24, local_clock(), &self.icons, &self.icon_tx);
            self.pending.extend(asks.into_iter().map(Op::Dock));
        }
    }

    /// Close the island with its little exit; it is destroyed when that has played.
    fn leave_island(&mut self) {
        match self.island.as_mut() {
            Some(iw) if iw.s.shown => {
                if !iw.passage.is_some_and(|p| p.leaving) {
                    iw.passage = Some(Passage::begin(true));
                }
                iw.press = None;
                iw.s.request(Instant::now());
            }
            _ => self.island = None,
        }
    }

    fn leave_mini(&mut self) {
        match self.mini.as_mut() {
            Some(m) if m.shown => {
                if !self.mini_passage.is_some_and(|p| p.leaving) {
                    self.mini_passage = Some(Passage::begin(true));
                }
                m.request(Instant::now());
            }
            _ => self.mini = None,
        }
    }

    /// Start leaving before the process ends. False = nothing to wait for.
    fn begin_quit(&mut self) -> bool {
        if std::mem::replace(&mut self.quitting, true) {
            return false;
        }
        self.leave_island();
        self.leave_mini();
        self.sync_dock();
        self.island.is_some() || self.mini.is_some() || self.dock.is_some()
    }

    fn relayout(&mut self) {
        self.track_page(None);
        self.h24_windows = config::windows_uses_24h();
        if self.island.take().is_some() && self.cfg.island {
            self.create_island();
        }
        if self.mini.take().is_some() && self.cfg.mini {
            self.create_mini();
        }
        if self.dock.is_some() {
            self.sync_dock();
        }
        self.tray_refresh_icon();
    }

    fn redraw_island(&mut self) {
        if let Some(iw) = self.island.as_mut() {
            iw.s.request(Instant::now());
        }
    }

    fn create_island(&mut self) {
        let mon = find_monitor(&self.cfg.island_monitor);
        let name = monitor_name(mon);
        let scale = monitor_scale(mon);
        let place = self.cfg.spot(&name);
        let win = vec2(560.0, 140.0);
        let Some(mut s) = Surface::new(SURFACE_CLASS, w!("RustTM Dynamic Island"), (0, 0), win, scale) else { return };
        self.pacer.set_monitor(mon);
        s.min_gap = self.pacer.period.mul_f32(0.9);
        let mut iw = IslandWin {
            s,
            ui: IslandUi::default(),
            mon,
            mon_name: name,
            place,
            win,
            out: island::Output::default(),
            hover: false,
            next_poll: None,
            art: None,
            dock_tex: HashMap::new(),
            clip_tex: HashMap::new(),
            press: None,
            drag: None,
            settle: (Spring::new(0.0), Spring::new(0.0)),
            settle_t: None,
            origin: (0, 0),
            fs_hidden: false,
            passage: Some(Passage::begin(false)),
        };
        iw.s.show();
        self.island = Some(iw);
        self.paint_island(Instant::now());
    }

    /// Ask the icon worker for every shortcut icon we don't have yet.
    fn request_icons(&mut self) {
        let Ok(c) = self.icons.lock() else { return };
        for sc in &self.cfg.shortcuts {
            if !c.contains_key(&sc.target)
                && sc.target != config::RUSTTM_TARGET
                && sc.target != config::CLAUDE_TARGET
                && !apps::is_url(&sc.target)
            {
                let _ = self.icon_tx.send(sc.target.clone());
            }
        }
    }

    fn mini_h(&self) -> f32 {
        mini::H + if self.cfg.mini_net { mini::NET_H } else { 0.0 }
    }

    /// The game being played, for the FPS. `heavy`: a full-screen program that works the PC hard.
    fn fps_game(&mut self, heavy: Option<u32>) -> Option<u32> {
        use crate::gaming::{Verdict, verdict};
        if !self.cfg.fps || self.island.is_none() && self.mini.is_none() {
            return None;
        }
        let pid = crate::sys::winutil::foreground_pid()?;
        if self.judged.is_none_or(|j| j.0 != pid) {
            let g = crate::settings::Settings::load().gaming;
            let v = super::wins::exe_of(pid).map_or(Verdict::Never, |p| verdict(&p, &g.games, &g.never_auto));
            self.judged = Some((pid, v));
        }
        match self.judged?.1 {
            Verdict::Game => Some(pid),
            Verdict::Perhaps => heavy.filter(|h| *h == pid),
            Verdict::Never => None,
        }
    }

    /// Where the mini monitor goes (physical pixels) and its scale.
    fn mini_place(&self) -> (i32, i32, f32) {
        let margin = 16.0;
        let mon = match self.cfg.mini_corner {
            MiniCorner::Custom => unsafe {
                MonitorFromPoint(POINT { x: self.cfg.mini_x, y: self.cfg.mini_y }, MONITOR_DEFAULTTONEAREST)
            },
            _ => primary_monitor(),
        };
        let scale = monitor_scale(mon);
        let (_, wa) = monitor_info(mon);
        let (w, h) = ((mini::W * scale).round() as i32, (self.mini_h() * scale).round() as i32);
        let m = (margin * scale).round() as i32;
        let (x, y) = match self.cfg.mini_corner {
            MiniCorner::TopLeft => (wa.left + m, wa.top + m),
            MiniCorner::TopRight => (wa.right - m - w, wa.top + m),
            MiniCorner::BottomLeft => (wa.left + m, wa.bottom - m - h),
            MiniCorner::BottomRight => (wa.right - m - w, wa.bottom - m - h),
            MiniCorner::Custom => (
                self.cfg.mini_x.clamp(wa.left, (wa.right - w).max(wa.left)),
                self.cfg.mini_y.clamp(wa.top, (wa.bottom - h).max(wa.top)),
            ),
        };
        (x, y, scale)
    }

    fn create_mini(&mut self) {
        let (x, y, scale) = self.mini_place();
        self.mini = Surface::new(SURFACE_CLASS, w!("RustTM Mini Monitor"), (x, y), vec2(mini::W, self.mini_h()), scale);
        self.mini_fs_hidden = false;
        self.mini_passage = Some(Passage::begin(false));
        if let Some(s) = self.mini.as_mut() {
            s.alpha = 0;
            s.min_gap = self.pacer.period.mul_f32(0.9);
            s.show();
        }
    }

    fn place_mini(&mut self) {
        let (x, y, scale) = self.mini_place();
        let h = (self.mini_h() * scale).round() as i32;
        let same = self.mini.as_ref().is_some_and(|m| (m.scale - scale).abs() < 0.01 && m.size.1 == h);
        if !same {
            self.mini = None;
            self.create_mini();
        } else if let Some(m) = self.mini.as_mut()
            && m.pos != (x, y)
        {
            m.move_to(x, y);
        }
    }

    // ---------------- island geometry & frames ----------------

    /// Window origin (px), and for the island view: anchor (points, window coords), which
    /// point of the pill is pinned there, and where the pill may go.
    /// (window origin, window size, anchor, anchor fraction, bounds, vertical, work-area height in points)
    #[allow(clippy::type_complexity)]
    fn island_geometry(&self, iw: &IslandWin) -> ((i32, i32), (i32, i32), Pos2, Vec2, Rect, bool, f32) {
        let scale = iw.s.scale;
        let (wpx, hpx) = ((iw.win.x * scale).round() as i32, (iw.win.y * scale).round() as i32);
        let m = island::MARGIN * scale;
        let (mr, wa) = monitor_info(iw.mon);
        if let Some(grab) = iw.drag {
            // Follows the cursor; the window is centred on it.
            let c = cursor();
            let origin = (c.0 - wpx / 2, c.1 - hpx / 2);
            let mon = unsafe { MonitorFromPoint(POINT { x: c.0, y: c.1 }, MONITOR_DEFAULTTONEAREST) };
            let (_, cwa) = monitor_info(mon);
            let vertical = self.cfg.island_vertical && Placement::preview_side(c, area(cwa), scale);
            let anchor = pos2(wpx as f32 / 2.0, hpx as f32 / 2.0) / scale;
            let bounds = Rect::from_min_size(Pos2::ZERO, iw.win).shrink(island::MARGIN);
            let screen_h = (cwa.bottom - cwa.top) as f32 / scale - 2.0 * island::MARGIN;
            return (origin, (wpx, hpx), anchor, grab, bounds, vertical, screen_h);
        }
        let (fx, fy) = iw.place.frac();
        let flush = self.flush(iw);
        let p = iw.place.point(area(wa), scale, flush);
        let p = (p.0 as f32 + iw.settle.0.value, p.1 as f32 + iw.settle.1.value);
        let ideal = (p.0 - m - fx * (wpx as f32 - 2.0 * m), p.1 - m - fy * (hpx as f32 - 2.0 * m));
        let ox = (ideal.0.round() as i32).clamp(mr.left.min(mr.right - wpx), (mr.right - wpx).max(mr.left));
        let oy = (ideal.1.round() as i32).clamp(mr.top.min(mr.bottom - hpx), (mr.bottom - hpx).max(mr.top));
        let anchor = pos2((p.0 - ox as f32) / scale, (p.1 - oy as f32) / scale);
        let wa_win = Rect::from_min_max(
            pos2((wa.left - ox) as f32 / scale, (wa.top - oy) as f32 / scale),
            pos2((wa.right - ox) as f32 / scale, (wa.bottom - oy) as f32 / scale),
        );
        let mut bounds = wa_win.intersect(Rect::from_min_size(Pos2::ZERO, iw.win));
        let m = flush.map(|f| if f { 0.0 } else { island::MARGIN });
        bounds.min += vec2(m[0], m[1]);
        bounds.max -= vec2(m[2], m[3]);
        let vertical = self.cfg.island_vertical && iw.place.side();
        let screen_h = (wa.bottom - wa.top) as f32 / scale - 2.0 * island::MARGIN;
        ((ox, oy), (wpx, hpx), anchor, vec2(fx, fy), bounds, vertical, screen_h)
    }

    /// Screen edges the island grows out of right now.
    fn flush(&self, iw: &IslandWin) -> [bool; 4] {
        if self.cfg.notch && iw.drag.is_none() { touching(iw.place, iw.mon) } else { [false; 4] }
    }

    /// The pill on screen (physical pixels) as of the last frame.
    fn island_pill_screen(iw: &IslandWin) -> Option<(f32, f32, f32, f32)> {
        let r = iw.out.pill;
        if !r.is_positive() {
            return None;
        }
        let s = iw.s.scale;
        let (ox, oy) = (iw.origin.0 as f32, iw.origin.1 as f32);
        Some((ox + r.min.x * s, oy + r.min.y * s, ox + r.max.x * s, oy + r.max.y * s))
    }

    /// Is the cursor really over the island (not over a window that covers it)?
    fn island_hover(iw: &IslandWin) -> bool {
        let Some((x0, y0, x1, y1)) = Self::island_pill_screen(iw) else { return false };
        let (cx, cy) = cursor();
        let (cx, cy) = (cx as f32, cy as f32);
        if cx < x0 || cx >= x1 || cy < y0 || cy >= y1 {
            return false;
        }
        unsafe {
            let w = WindowFromPoint(POINT { x: cx as i32, y: cy as i32 });
            !w.is_invalid() && (w == iw.s.hwnd || GetAncestor(w, GA_ROOT) == iw.s.hwnd)
        }
    }

    fn update_art(&mut self) {
        let Some(iw) = self.island.as_mut() else { return };
        let track = self.shared.media.lock().ok().and_then(|g| g.clone());
        let art_id = track.as_ref().and_then(|t| t.art.as_ref().map(|a| (t.key, Arc::as_ptr(a) as usize)));
        if art_id == iw.art.as_ref().map(|(k, p, _)| (*k, *p)) {
            return;
        }
        let scale = iw.s.scale;
        iw.art = track.as_ref().and_then(|t| {
            let a: &Arc<Art> = t.art.as_ref()?;
            if a.rgba.len() != a.w * a.h * 4 {
                return None;
            }
            let tex = island::ART_SIZES.map(|pt| {
                let px = (pt * scale).round().max(1.0) as usize;
                iw.s.ctx.load_texture("album-art", to_image(a.w, a.h, &a.rgba, px), egui::TextureOptions::LINEAR)
            });
            Some((t.key, Arc::as_ptr(a) as usize, tex))
        });
    }

    fn dock_items(&mut self) -> Vec<island::DockItem> {
        let Some(iw) = self.island.as_mut() else { return Vec::new() };
        let px = (island::DOCK_ICON * iw.s.scale).round() as usize;
        let cache = self.icons.lock().ok();
        let mut items = Vec::new();
        for sc in self.cfg.shortcuts.iter().take(config::MAX_SHORTCUTS) {
            let icon = match sc.target.as_str() {
                config::RUSTTM_TARGET => island::DockIcon::RustTm,
                config::CLAUDE_TARGET => island::DockIcon::Claude,
                t if apps::is_url(t) => island::DockIcon::Web,
                t => {
                    if !iw.dock_tex.contains_key(t)
                        && let Some(Some(img)) = cache.as_ref().and_then(|c| c.get(t))
                    {
                        let (w, h, rgba) = &**img;
                        let tex = iw.s.ctx.load_texture("dock-icon", to_image(*w, *h, rgba, px), egui::TextureOptions::LINEAR);
                        iw.dock_tex.insert(t.to_string(), tex);
                    }
                    match iw.dock_tex.get(t) {
                        Some(tex) => island::DockIcon::Image(tex.id()),
                        None => island::DockIcon::Generic,
                    }
                }
            };
            items.push(island::DockItem { name: sc.name.clone(), icon });
        }
        items
    }

    fn paint_island(&mut self, at: Instant) {
        let mut leave = 0.0;
        if let Some(iw) = self.island.as_mut()
            && let Some(p) = iw.passage
        {
            let (gone, over) = p.at(at);
            if over {
                iw.passage = None;
                if p.leaving {
                    self.island = None;
                    self.track_page(None);
                    return;
                }
            }
            leave = gone;
            iw.s.alpha = opacity(gone);
        }
        self.update_art();
        let dock = self.dock_items();
        let snap = self.hub_snap();
        let vcfg = self.view_cfg();
        let Some(iw) = self.island.as_ref() else { return };
        if !iw.s.shown {
            return;
        }
        let (origin, size, anchor, frac, bounds, vertical, screen_h) = self.island_geometry(iw);
        let stats = self.shared.stats.lock().map(|g| g.clone()).unwrap_or_default();
        let track = self.shared.media.lock().ok().and_then(|g| g.clone());
        let lyrics = self.shared.lyrics.lock().map(|g| g.clone()).unwrap_or_default();
        let weather = self.shared.weather.lock().ok().and_then(|g| g.clone());
        self.last_island_key = stats.visible_key();
        let Some(iw) = self.island.as_mut() else { return };
        // CJK titles need a CJK font (loaded only when such a song plays).
        if !iw.s.cjk && (track.as_ref().is_some_and(|t| text::needs_cjk(&t.title) || text::needs_cjk(&t.artist)) || snap.needs_cjk()) {
            iw.s.ctx.set_fonts(fonts::definitions(true));
            iw.s.cjk = true;
        }
        let lyr = track.as_ref().filter(|t| t.key == lyrics.key && !t.ad).map(|_| &lyrics.state);
        let lyr = lyr.filter(|l| !matches!(l, LyricsState::Idle));
        let art = iw.art.as_ref().map(|(_, _, t)| [t[0].id(), t[1].id(), t[2].id(), t[3].id()]);
        let flush = self.island.as_ref().map_or([false; 4], |i| self.flush(i));
        let Some(iw) = self.island.as_mut() else { return };
        let view = island::View {
            clock: local_clock(),
            cfg: vcfg,
            stats: &stats,
            track: track.as_ref(),
            art,
            lyrics: lyr,
            weather: weather.as_ref(),
            dock: &dock,
            at,
            hover: iw.hover,
            dragging: iw.drag.is_some(),
            vertical,
            anchor,
            anchor_frac: frac,
            bounds,
            flush,
            screen_h,
            leave,
            hub: snap.view(),
        };
        iw.origin = origin;
        iw.s.set_geometry(origin, size);
        let ui_state = &mut iw.ui;
        let Some(out) = iw.s.paint(at, |ui| island::ui(ui, ui_state, &view)) else { return };
        iw.s.cursor = out.cursor;
        let now = Instant::now();
        // Settle glide after a drop.
        let dt = iw.settle_t.map_or(0.0, |t| at.saturating_duration_since(t).as_secs_f32()).min(0.1);
        iw.settle_t = Some(at);
        let settling = iw.settle.0.update(dt, 0.38, 0.9, 0.3) | iw.settle.1.update(dt, 0.38, 0.9, 0.3);
        // Grow the window at once when the island needs more room; shrink once it rests.
        let need = out.needed.max(vec2(64.0, 64.0));
        let mut again = false;
        if need.x > iw.win.x + 0.5 || need.y > iw.win.y + 0.5 {
            iw.win = iw.win.max(need);
            again = true;
        } else if !out.animating && !out.expanded && iw.drag.is_none() && (iw.win.x > need.x + 24.0 || iw.win.y > need.y + 24.0) {
            iw.win = need;
            again = true;
        }
        let acts = out.actions.clone();
        if out.animating || iw.drag.is_some() || settling || again || iw.passage.is_some() {
            let next = self.pacer.next_vblank(now) + Duration::from_micros(300);
            iw.s.request(next);
        } else if let Some(wk) = out.wake {
            iw.s.request(super::surface::after(wk));
        }
        if let Some(t) = snap.note_until.filter(|_| out.expanded) {
            iw.s.request(t);
        }
        let page = out.card.then(|| iw.ui.page());
        if out.expanded || iw.hover {
            iw.next_poll.get_or_insert(now + Duration::from_millis(50));
        }
        iw.out = out;
        self.track_page(page);
        for a in acts {
            match a {
                island::Action::PlayPause => {
                    let _ = self.media_tx.send(MediaCmd::PlayPause);
                }
                island::Action::Next => {
                    let _ = self.media_tx.send(MediaCmd::Next);
                }
                island::Action::Prev => {
                    let _ = self.media_tx.send(MediaCmd::Prev);
                }
                island::Action::Launch(i) => {
                    if let Some(sc) = self.cfg.shortcuts.get(i) {
                        apps::launch(&sc.target, &self.cfg.claude_target);
                    }
                }
                island::Action::Power(p) => power::run(p),
                island::Action::AddShortcut => self.add_shortcut(),
                island::Action::Hub(a) => {
                    let next = self.hub.act(a);
                    self.pending.push(Op::Hub(next));
                    self.redraw_island();
                }
            }
        }
    }

    // ---------------- tabs ----------------

    /// What the open tab shows, with its icons and thumbnails loaded.
    fn hub_snap(&mut self) -> Snap {
        let mut s = self.hub.snap();
        let page = self.hub.active();
        let Some(iw) = self.island.as_mut() else { return s };
        let px = (island::DOCK_ICON * iw.s.scale).round() as usize;
        let Ok(mut cache) = self.icons.lock() else { return s };
        let tx = &self.icon_tx;
        let mut icon = |target: &str| -> Option<egui::TextureId> {
            if target.is_empty() {
                return None;
            }
            if let Some(t) = iw.dock_tex.get(target) {
                return Some(t.id());
            }
            match cache.get(target) {
                Some(Some(img)) => {
                    let (w, h, rgba) = &**img;
                    let tex = iw.s.ctx.load_texture("hub-icon", to_image(*w, *h, rgba, px), egui::TextureOptions::LINEAR);
                    let id = tex.id();
                    iw.dock_tex.insert(target.to_string(), tex);
                    Some(id)
                }
                Some(None) => None,
                None => {
                    // `None` in the cache: asked for (or it has no icon).
                    cache.insert(target.to_string(), None);
                    let _ = tx.send(target.to_string());
                    None
                }
            }
        };
        for t in &mut s.tasks {
            t.tex = icon(&t.exe);
        }
        for f in &mut s.found {
            f.tex = search::icon_target(f).and_then(&mut icon);
        }
        if page == Some(Page::Clipboard) {
            iw.clip_tex.retain(|id, _| s.clips.iter().any(|c| c.0.id == *id));
            let side = (32.0 * iw.s.scale).round() as usize;
            for (mut c, thumb) in std::mem::take(&mut s.clips) {
                if c.kind == ClipKind::Image
                    && let Some(rgba) = thumb
                {
                    let tex = iw.clip_tex.entry(c.id).or_insert_with(|| {
                        let img = to_image(clips::THUMB, clips::THUMB, &rgba, side);
                        iw.s.ctx.load_texture("clip", img, egui::TextureOptions::LINEAR)
                    });
                    c.tex = Some((tex.id(), vec2(32.0, 32.0)));
                }
                s.clip_rows.push(c);
            }
        }
        s
    }

    /// The island opened, closed or changed tab.
    fn track_page(&mut self, page: Option<Page>) {
        let typing = self.hub.typing;
        if !self.hub.set_active(page) {
            return;
        }
        if typing && !matches!(page, Some(Page::Search | Page::Calendar)) {
            self.pending.push(Op::Hub(Next::Unfocus));
        }
        if page.is_none() {
            self.drop_icons();
        }
        self.redraw_island();
    }

    /// Forget icons and thumbnails that only a tab, a list or the Start menu needed.
    fn drop_icons(&mut self) {
        if self.hub.active().is_some() || self.dock.as_ref().is_some_and(|d| d.list_window().is_some()) {
            return; // still in use
        }
        let dock = self.dock.as_deref();
        let own = |t: &String| self.cfg.shortcuts.iter().any(|s| s.target == *t);
        if let Ok(mut c) = self.icons.lock() {
            c.retain(|t, _| own(t) || dock.is_some_and(|d| d.uses(t)));
            c.shrink_to_fit();
        }
        if let Some(iw) = self.island.as_mut() {
            iw.dock_tex.retain(|t, _| own(t));
            iw.clip_tex.clear();
        }
        trim_heap();
    }

    /// (Re)register the search shortcut from the settings.
    fn set_hotkey(&mut self) {
        let want = if self.cfg.island { self.cfg.search_key.clone() } else { String::new() };
        if want == self.hotkey {
            return;
        }
        let space = VK_SPACE.0 as u32;
        let mods = match want.as_str() {
            "alt" => Some(MOD_ALT),
            "ctrl" => Some(MOD_CONTROL),
            "win+alt" => Some(MOD_WIN | MOD_ALT),
            _ => None,
        };
        unsafe {
            let _ = UnregisterHotKey(Some(self.host), HOTKEY_SEARCH);
            if let Some(m) = mods
                && RegisterHotKey(Some(self.host), HOTKEY_SEARCH, m | MOD_NOREPEAT, space).is_err()
            {
                // Another app has it: Win+Alt+Space is rarely taken.
                let _ = RegisterHotKey(Some(self.host), HOTKEY_SEARCH, MOD_WIN | MOD_ALT | MOD_NOREPEAT, space);
            }
        }
        self.hotkey = want;
    }

    /// The search shortcut: open the island with the keyboard in the search box (or close it).
    fn toggle_search(&mut self) -> Vec<Op> {
        let typing = self.hub.typing;
        let Some(iw) = self.island.as_mut() else { return Vec::new() };
        if !iw.s.shown || iw.s.click_through() || iw.drag.is_some() {
            return Vec::new();
        }
        if typing {
            self.collapse_island();
            return vec![Op::Hub(Next::Unfocus)];
        }
        iw.ui.open_page(Page::Search);
        iw.s.request(Instant::now());
        vec![Op::Hub(Next::Focus)]
    }

    /// Keys for the search box (the island only has the keyboard while it is open).
    fn key_msg(&mut self, msg: u32, wp: usize) -> Vec<Op> {
        if !self.hub.typing {
            return Vec::new();
        }
        let next = if msg == WM_CHAR {
            self.hub.char(wp as u16);
            Next::None
        } else {
            let ctrl = unsafe { GetKeyState(VK_CONTROL.0 as i32) } < 0;
            self.hub.key(wp as u16, ctrl)
        };
        let close = matches!(next, Next::Unfocus);
        self.redraw_island();
        if close {
            self.collapse_island();
        }
        vec![Op::Hub(next)]
    }

    fn wheel(&mut self, delta: i32) {
        if let Some(iw) = self.island.as_mut()
            && iw.out.expanded
        {
            iw.ui.pages.wheel(delta as f32 / 120.0 * 84.0);
            iw.s.request(Instant::now());
        }
    }

    fn hub_news(&mut self) -> Vec<Op> {
        if let Some(d) = self.dock.as_mut() {
            d.show_volume(self.hub.volume());
        }
        self.redraw_island();
        vec![Op::Hub(self.hub.results())]
    }

    /// Poll the cursor while the island is expanded (or about to be): WM_MOUSELEAVE alone
    /// isn't reliable (screenshots, Task Manager, menus and secure desktops swallow it).
    fn poll_island(&mut self, now: Instant) {
        let Some(iw) = self.island.as_mut() else { return };
        if iw.drag.is_some() {
            iw.next_poll = None;
            return;
        }
        if iw.next_poll.is_none_or(|t| t > now) {
            return;
        }
        iw.next_poll = None;
        let hover = Self::island_hover(iw);
        if hover != iw.hover {
            iw.hover = hover;
            iw.s.request(now);
        }
        if iw.out.expanded || hover {
            iw.next_poll = Some(now + Duration::from_millis(50));
        }
    }

    fn start_island_drag(&mut self) {
        let Some(iw) = self.island.as_mut() else { return };
        let Some((x0, y0, x1, y1)) = Self::island_pill_screen(iw) else { return };
        let c = cursor();
        let grab = vec2(
            ((c.0 as f32 - x0) / (x1 - x0).max(1.0)).clamp(0.05, 0.95),
            ((c.1 as f32 - y0) / (y1 - y0).max(1.0)).clamp(0.05, 0.95),
        );
        iw.drag = Some(grab);
        iw.next_poll = None;
        iw.hover = false;
        iw.s.mouse_leave();
        iw.s.request(Instant::now());
    }

    /// Drop: snap to an edge / corner of the monitor under the cursor and remember it there.
    fn end_island_drag(&mut self) {
        let Some(iw) = self.island.as_mut() else { return };
        if iw.drag.take().is_none() {
            return;
        }
        let c = cursor();
        let old_pill = Self::island_pill_screen(iw);
        let mon = unsafe { MonitorFromPoint(POINT { x: c.0, y: c.1 }, MONITOR_DEFAULTTONEAREST) };
        let (_, wa) = monitor_info(mon);
        let scale = monitor_scale(mon);
        let wa = area(wa);
        let (pcx, pcy) = old_pill.map(|(a, b, c2, d)| ((a + c2) / 2.0, (b + d) / 2.0)).unwrap_or((c.0 as f32, c.1 as f32));
        // A free island hangs from its top edge in the upper half, sits on its bottom edge below.
        let half = (pcy as i32) < (wa.top + wa.bottom) / 2;
        let pin = match old_pill {
            Some((_, y0, _, y1)) => (pcx as i32, if half { y0 as i32 } else { y1 as i32 }),
            None => c,
        };
        let place = Placement::snap(c, pin, wa, scale);
        let flush = if self.cfg.notch { touching(place, mon) } else { [false; 4] };
        let name = monitor_name(mon);
        self.cfg.set_spot(&name, place);
        self.cfg.save();
        if mon != iw.mon || (monitor_scale(mon) - iw.s.scale).abs() > 0.01 {
            // Other monitor: rebuild there (different scale / refresh rate).
            self.island = None;
            self.create_island();
            return;
        }
        iw.place = place;
        iw.mon_name = name;
        // Glide from where the pill was to its snapped spot.
        if let Some((x0, y0, x1, y1)) = old_pill {
            let (fx, fy) = place.frac();
            let from = (x0 + fx * (x1 - x0), y0 + fy * (y1 - y0));
            let to = place.point(wa, scale, flush);
            iw.settle.0.snap(from.0 - to.0 as f32);
            iw.settle.1.snap(from.1 - to.1 as f32);
            iw.settle.0.target = 0.0;
            iw.settle.1.target = 0.0;
        }
        iw.s.request(Instant::now());
    }

    fn reset_island_position(&mut self) {
        self.track_page(None);
        self.cfg.reset_island_position();
        self.cfg.save();
        if self.island.take().is_some() && self.cfg.island {
            self.create_island();
        }
    }

    fn paint_mini(&mut self, at: Instant) -> Vec<Op> {
        let mut ops = Vec::new();
        let Some(s) = self.mini.as_mut() else { return ops };
        if !s.shown {
            return ops;
        }
        if let Some(p) = self.mini_passage {
            let (gone, over) = p.at(at);
            if over {
                self.mini_passage = None;
                if p.leaving {
                    self.mini = None;
                    return ops;
                }
            }
            s.alpha = opacity(gone);
            s.nudge = (12.0 * s.scale * gone).round() as i32;
        }
        let stats = self.shared.stats.lock().map(|g| g.clone()).unwrap_or_default();
        let ui_state = &mut self.mini_ui;
        let actions = s.paint(at, |ui| mini::ui(ui, ui_state, &mini::View { stats: &stats })).unwrap_or_default();
        if look::fading() || self.mini_passage.is_some() {
            // Theme cross-fade: next frame at the next vblank (only for those ~300 ms).
            s.request(self.pacer.next_vblank(Instant::now()) + Duration::from_micros(300));
        }
        for a in actions {
            match a {
                mini::Action::OpenRustTm => launch::open_rusttm(),
                mini::Action::Menu => ops.push(Op::MiniMenu),
                mini::Action::Close => {
                    self.cfg.mini = false;
                    self.cfg.save();
                    self.mini_passage = Some(Passage::begin(true));
                    s.request(Instant::now());
                    break;
                }
                mini::Action::DragStart => {
                    let c = cursor();
                    s.drag = Some((c.0 - s.pos.0, c.1 - s.pos.1));
                    unsafe {
                        SetCapture(s.hwnd);
                    }
                }
            }
        }
        ops
    }

    /// Finish dragging the mini monitor: snap to a corner if close, remember the spot.
    fn end_mini_drag(&mut self) {
        let Some(s) = self.mini.as_mut() else { return };
        if s.drag.take().is_none() {
            return;
        }
        let (x, y) = s.pos;
        // egui never saw the button go up (we moved the window instead): tell it now.
        let c = cursor();
        s.mouse_button(c.0 - x, c.1 - y, PointerButton::Primary, false);
        s.mouse_leave();
        let mon = unsafe { MonitorFromPoint(POINT { x: x + s.size.0 / 2, y: y + s.size.1 / 2 }, MONITOR_DEFAULTTONEAREST) };
        let (_, wa) = monitor_info(mon);
        let m = (16.0 * s.scale).round() as i32;
        let snap = (28.0 * s.scale) as i32;
        let (w, h) = s.size;
        let primary = mon == primary_monitor();
        let corners = [
            (MiniCorner::TopLeft, wa.left + m, wa.top + m),
            (MiniCorner::TopRight, wa.right - m - w, wa.top + m),
            (MiniCorner::BottomLeft, wa.left + m, wa.bottom - m - h),
            (MiniCorner::BottomRight, wa.right - m - w, wa.bottom - m - h),
        ];
        let hit = corners.iter().find(|(_, cx, cy)| (cx - x).abs() <= snap && (cy - y).abs() <= snap);
        match hit {
            Some((c, cx, cy)) if primary => {
                self.cfg.mini_corner = *c;
                s.move_to(*cx, *cy);
            }
            Some((_, cx, cy)) => {
                self.cfg.mini_corner = MiniCorner::Custom;
                self.cfg.mini_x = *cx;
                self.cfg.mini_y = *cy;
                s.move_to(*cx, *cy);
            }
            None => {
                self.cfg.mini_corner = MiniCorner::Custom;
                self.cfg.mini_x = x;
                self.cfg.mini_y = y;
            }
        }
        self.cfg.save();
    }

    // ---------------- frames ----------------

    /// When the loop has to wake up next.
    fn next_due(&self) -> Option<Instant> {
        let mut due: Option<Instant> = None;
        let mut add = |t: Option<Instant>| {
            if let Some(t) = t {
                due = Some(due.map_or(t, |d| d.min(t)));
            }
        };
        if let Some(iw) = &self.island {
            add(iw.s.due);
            add(iw.next_poll);
            add(iw.press.as_ref().filter(|_| iw.drag.is_none()).map(|p| p.at + hold_time(iw)));
        }
        add(self.hub.timer);
        if let Some(m) = &self.mini {
            add(m.due.filter(|_| m.drag.is_none()));
        }
        if let Some(d) = &self.dock {
            add(d.due());
        }
        due
    }

    /// Draw whatever is due. Frames are drawn for the vblank they'll be shown at.
    fn on_tick(&mut self) -> Vec<Op> {
        let now = Instant::now();
        let slack = Duration::from_micros(500);
        self.poll_island(now);
        // Press-and-hold on the island starts a drag.
        if let Some(iw) = self.island.as_ref()
            && iw.drag.is_none()
            && iw.press.as_ref().is_some_and(|p| now >= p.at + hold_time(iw))
        {
            if let Some(iw) = self.island.as_mut() {
                iw.press = None;
            }
            self.start_island_drag();
        }
        let at = self.pacer.next_vblank(now);
        if self.island.as_ref().is_some_and(|iw| iw.s.due.is_some_and(|d| d <= now + slack)) {
            self.paint_island(at);
        }
        if self.hub.timer_done() {
            self.hub.say("Time's up");
            self.tray_notify("Time's up", "Your timer has finished.");
            if let Some(iw) = self.island.as_mut()
                && !iw.s.click_through()
            {
                iw.ui.show_page(Page::Tools);
            }
            self.redraw_island();
        }
        let mut ops = std::mem::take(&mut self.pending);
        if self.mini.as_ref().is_some_and(|m| m.due.is_some_and(|d| d <= now + slack) && m.drag.is_none()) {
            ops.extend(self.paint_mini(at));
        }
        let h24 = self.cfg.clock_24h.unwrap_or(self.h24_windows);
        if let Some(d) = self.dock.as_mut()
            && d.due().is_some_and(|t| t <= now + slack)
        {
            let pacer = &mut self.pacer;
            let next = || pacer.next_vblank(Instant::now()) + Duration::from_micros(300);
            let (asks, gone) = d.tick(at, next, &self.cfg, h24, local_clock(), &self.icons, &self.icon_tx);
            ops.extend(asks.into_iter().map(Op::Dock));
            let prune = std::mem::take(&mut d.prune);
            if gone {
                self.dock = None;
            }
            if prune {
                self.drop_icons();
            }
        }
        if self.quitting && self.island.is_none() && self.mini.is_none() && self.dock.is_none() {
            ops.push(Op::Quit);
        }
        ops
    }

    // ---------------- events ----------------

    /// Announce reminders whose time has come.
    fn check_reminders(&mut self) {
        let c = local_clock();
        let due = self.hub.clock((c.date(), (c.h * 60 + c.m) as u16));
        if due.is_empty() {
            return;
        }
        for r in &due {
            // Notifications hold about 255 characters.
            let mut t: String = r.note.chars().take(200).collect();
            if t.trim().is_empty() {
                t = format!("Reminder for {}", super::reminders::time_text(r.time, self.view_cfg().h24));
            }
            self.tray_notify(&r.title.chars().take(60).collect::<String>(), &t);
        }
        if let Some(iw) = self.island.as_mut()
            && iw.s.shown
            && !iw.s.click_through()
            && !self.hub.typing
        {
            iw.ui.show_page(Page::Calendar);
            iw.s.request(Instant::now());
        }
    }

    fn on_stats(&mut self) {
        // Starting up reads a lot that is never needed again.
        if self.settled < 25 {
            self.settled += 1;
            if self.settled == 25 {
                crate::sys::winutil::trim_memory();
            }
        }
        self.check_reminders();
        self.check_theme_file();
        let fs_pid = crate::sys::gamewin::fullscreen_foreground();
        let fs = fs_pid.is_some();
        let gpu = self.shared.stats.lock().ok().and_then(|g| g.gpu);
        let heavy = fs_pid.is_some_and(|pid| self.track_game(pid, gpu));
        let game = self.cfg.stay_over_games && heavy;
        let played = self.fps_game(fs_pid.filter(|_| heavy));
        self.fps.follow(self.host, played);
        let net = (self.cfg.mini_net && self.mini.as_ref().is_some_and(|m| m.shown)).then(super::traffic::look);
        let stats = match self.shared.stats.lock() {
            Ok(mut g) => {
                (g.fps, g.net) = (self.fps.fps(), net);
                g.clone()
            }
            Err(_) => Default::default(),
        };
        if !fs {
            self.game = None;
        }
        // Over a game being played (pointer hidden): let every click go through to the game.
        let pass = game && !crate::sys::gamewin::cursor_visible();
        // Island: hide over fullscreen videos / presentations (option); stay over games.
        let hide_island = fs && !game && self.cfg.island_hide_fullscreen;
        let mut hid = false;
        if let Some(iw) = self.island.as_mut() {
            if hide_island && iw.s.shown {
                hid = true;
                iw.s.hide();
                iw.ui.collapse_now();
                iw.hover = false;
                iw.fs_hidden = true;
            } else if !hide_island && iw.fs_hidden {
                iw.fs_hidden = false;
                iw.s.show();
            }
            if pass && !iw.s.click_through() {
                iw.ui.collapse_now();
                iw.hover = false;
                iw.s.request(Instant::now());
            }
            iw.s.set_click_through(pass);
            // Missed a mouse-leave somewhere? The poll catches it within a second at worst.
            if iw.out.expanded && iw.next_poll.is_none() {
                iw.next_poll = Some(Instant::now());
            }
        }
        if hid {
            // Nothing is drawn while hidden, so an exit under way is over, and the open tab's
            // worker must be stopped here.
            if self.island.as_ref().is_some_and(|iw| iw.passage.is_some_and(|p| p.leaving)) {
                self.island = None;
            }
            self.track_page(None);
        }
        if let Some(d) = self.dock.as_mut() {
            d.second(fs);
        }
        let hide_mini = fs && !game && self.cfg.mini_hide_fullscreen;
        let mut hid_mini = false;
        if let Some(s) = self.mini.as_mut() {
            if hide_mini && s.shown {
                s.hide();
                self.mini_fs_hidden = true;
                hid_mini = true;
            } else if !hide_mini && self.mini_fs_hidden {
                self.mini_fs_hidden = false;
                s.show();
            }
            s.set_click_through(pass);
        }
        if hid_mini && self.mini_passage.take().is_some_and(|p| p.leaving) {
            self.mini = None;
        }
        // Games tend to push themselves to the top: over one, claim it back every second.
        if game {
            self.topmost_at = Instant::now() - Duration::from_secs(60);
        }
        if self.cfg.island_stats && stats.visible_key() != self.last_island_key {
            self.redraw_island();
        }
        // The sparklines move every second.
        if let Some(m) = self.mini.as_mut()
            && m.shown
            && m.drag.is_none()
        {
            m.request(Instant::now());
        }
        if self.tip_at.elapsed() >= Duration::from_secs(2) {
            self.tip_at = Instant::now();
            let gpu = stats.gpu.map(|g| format!("{g:.0}%")).unwrap_or_else(|| "–".into());
            let tip = format!(
                "RustTM — CPU {:.0}% · GPU {} · RAM {:.0}%\nClick to open, right-click for options",
                stats.cpu, gpu, stats.mem_pct
            );
            self.tray_tip(&tip);
        }
        // Keep above other topmost windows (some games / players re-assert topmost).
        // Not over an open menu.
        if self.topmost_at.elapsed() >= Duration::from_secs(5) && !menu::open() {
            self.topmost_at = Instant::now();
            if let Some(iw) = &self.island
                && iw.s.shown
                && iw.drag.is_none()
            {
                iw.s.topmost();
            }
            if let Some(m) = &self.mini
                && m.shown
                && m.drag.is_none()
            {
                m.topmost();
            }
        }
    }

    /// Does the fullscreen app `pid` behave like a game? It counts once it has kept the GPU
    /// (≥ 25 %) or its own CPU (≥ 6 % of the whole processor) busy for 2 of the last seconds;
    /// after that it stays a game until it leaves the front (menus and loading screens are
    /// often quiet). Fullscreen videos and slides stay well below that.
    fn track_game(&mut self, pid: u32, gpu: Option<f32>) -> bool {
        let now = Instant::now();
        let cpu = crate::sys::gamewin::process_cpu_time(pid);
        let t = match self.game.as_mut() {
            Some(t) if t.pid == pid => t,
            _ => {
                self.game = Some(GameTrack { pid, cpu, at: now, hits: 0, game: false });
                return false;
            }
        };
        if !t.game {
            let cores = std::thread::available_parallelism().map(|n| n.get()).unwrap_or(1) as f64;
            let dt = now.duration_since(t.at).as_secs_f64().max(0.05);
            let proc_cpu = match (t.cpu, cpu) {
                (Some(a), Some(b)) if b >= a => (b - a) as f64 / 1e7 / dt / cores * 100.0,
                _ => 0.0,
            };
            let busy = gpu.is_some_and(|g| g >= 25.0) || proc_cpu >= 6.0;
            t.hits = if busy { t.hits + 1 } else { t.hits.saturating_sub(1) };
            t.game = t.hits >= 2;
        }
        t.cpu = cpu;
        t.at = now;
        t.game
    }

    /// Back to the slim island at once, e.g. before a screenshot.
    fn collapse_island_now(&mut self) {
        if let Some(iw) = self.island.as_mut() {
            iw.ui.collapse_now();
        }
        self.collapse_island();
    }

    /// Back to the slim island (session lock, resume, something was opened …).
    fn collapse_island(&mut self) {
        if let Some(iw) = self.island.as_mut() {
            iw.ui.close();
            iw.hover = false;
            iw.press = None;
            if iw.drag.take().is_some() {
                unsafe {
                    let _ = ReleaseCapture();
                }
            }
            iw.s.mouse_leave();
            iw.s.request(Instant::now());
        }
    }

    fn command(&mut self, cmd: Cmd) -> Vec<Op> {
        match cmd {
            Cmd::ShowMini => self.cfg.mini = true,
            Cmd::HideMini => self.cfg.mini = false,
            Cmd::ToggleMini => self.cfg.mini = !self.cfg.mini,
            Cmd::ShowIsland => self.cfg.island = true,
            Cmd::HideIsland => self.cfg.island = false,
            Cmd::ToggleIsland => self.cfg.island = !self.cfg.island,
            Cmd::ToggleDock => self.cfg.dock.on = !self.cfg.dock.on,
            Cmd::ResetIsland => {
                self.reset_island_position();
                return Vec::new();
            }
            Cmd::Theme => {
                self.load_theme(true);
                return Vec::new();
            }
            Cmd::Reload => {
                self.load_theme(true);
                self.cfg = Config::load();
                self.h24_windows = config::windows_uses_24h();
                self.last_island_key = u64::MAX;
                if let Some(iw) = self.island.as_mut() {
                    iw.dock_tex.clear();
                }
                self.apply_config();
                return Vec::new();
            }
            Cmd::Exit => return vec![Op::Quit],
            Cmd::Start => return vec![Op::Dock(Ask::WinKey)],
        }
        self.cfg.save();
        self.apply_config();
        Vec::new()
    }

    fn island_msg(&mut self, msg: u32, x: i32, y: i32) -> Vec<Op> {
        let Some(iw) = self.island.as_mut().filter(|iw| !iw.passage.is_some_and(|p| p.leaving)) else { return Vec::new() };
        let now = Instant::now();
        let scale = iw.s.scale;
        let on_button = iw.out.hot.iter().any(|r| r.contains(pos2(x as f32 / scale, y as f32 / scale)));
        match msg {
            WM_MOUSEMOVE => {
                if iw.drag.is_some() {
                    iw.s.request(now);
                    return Vec::new();
                }
                iw.s.mouse_move(x, y);
                if iw.next_poll.is_none() {
                    iw.next_poll = Some(now);
                }
                if let Some(p) = &iw.press {
                    let c = cursor();
                    let moved = (c.0 - p.start.0).abs().max((c.1 - p.start.1).abs()) as f32;
                    if moved > 6.0 * scale {
                        iw.press = None;
                        self.start_island_drag();
                    }
                }
            }
            WM_LBUTTONDOWN => {
                iw.s.mouse_button(x, y, PointerButton::Primary, true);
                if !on_button {
                    iw.press = Some(Press { at: now, start: cursor() });
                    unsafe {
                        SetCapture(iw.s.hwnd);
                    }
                }
            }
            WM_LBUTTONUP => {
                if iw.drag.is_some() {
                    unsafe {
                        let _ = ReleaseCapture();
                    }
                    self.end_island_drag();
                    return Vec::new();
                }
                iw.s.mouse_button(x, y, PointerButton::Primary, false);
                if iw.press.take().is_some() {
                    unsafe {
                        let _ = ReleaseCapture();
                    }
                    // A click on the slim island opens it.
                    if !iw.ui.is_expanded() {
                        iw.ui.request_expand();
                        iw.hover = true;
                        iw.next_poll = Some(now + Duration::from_millis(50));
                    }
                }
            }
            WM_RBUTTONUP => {
                if iw.drag.is_none() {
                    // On one of the user's app tiles: that tile's menu (Open / Remove).
                    let q = pos2(x as f32 / scale, y as f32 / scale);
                    if iw.out.expanded
                        && let Some((i, _)) = iw.out.tiles.iter().find(|(_, r)| r.contains(q))
                    {
                        return vec![Op::TileMenu(*i)];
                    }
                    if iw.out.expanded
                        && let Some((i, _)) = iw.out.found.iter().find(|(_, r)| r.contains(q))
                    {
                        return vec![Op::FoundMenu(*i)];
                    }
                    return vec![Op::IslandMenu];
                }
            }
            WM_MOUSELEAVE => {
                if iw.drag.is_none() {
                    iw.s.mouse_leave();
                    iw.next_poll = Some(now);
                }
            }
            WM_CAPTURECHANGED => {
                if iw.drag.is_some() {
                    self.end_island_drag();
                } else {
                    iw.press = None;
                }
            }
            _ => {}
        }
        Vec::new()
    }

    fn mini_msg(&mut self, msg: u32, x: i32, y: i32) {
        if self.mini_passage.is_some_and(|p| p.leaving) {
            return;
        }
        let Some(s) = self.mini.as_mut() else { return };
        match msg {
            WM_MOUSEMOVE => {
                if let Some((ox, oy)) = s.drag {
                    let c = cursor();
                    s.move_to(c.0 - ox, c.1 - oy);
                } else {
                    s.mouse_move(x, y);
                }
            }
            WM_LBUTTONDOWN => s.mouse_button(x, y, PointerButton::Primary, true),
            WM_LBUTTONUP => {
                if s.drag.is_some() {
                    self.end_mini_drag();
                    unsafe {
                        let _ = ReleaseCapture();
                    }
                } else {
                    s.mouse_button(x, y, PointerButton::Primary, false);
                }
            }
            WM_RBUTTONDOWN => s.mouse_button(x, y, PointerButton::Secondary, true),
            WM_RBUTTONUP => s.mouse_button(x, y, PointerButton::Secondary, false),
            WM_MOUSELEAVE => {
                if s.drag.is_none() {
                    s.mouse_leave();
                }
            }
            WM_CAPTURECHANGED if s.drag.is_some() => self.end_mini_drag(),
            _ => {}
        }
    }

    fn surface_msg(&mut self, hwnd: HWND, msg: u32, lp: LPARAM) -> Vec<Op> {
        let x = (lp.0 & 0xFFFF) as u16 as i16 as i32;
        let y = ((lp.0 >> 16) & 0xFFFF) as u16 as i16 as i32;
        if self.island.as_ref().is_some_and(|iw| iw.s.hwnd == hwnd) {
            return self.island_msg(msg, x, y);
        }
        if self.mini.as_ref().is_some_and(|m| m.hwnd == hwnd) {
            self.mini_msg(msg, x, y);
        } else if let Some(d) = self.dock.as_mut().filter(|d| d.owns(hwnd)) {
            return d.mouse(hwnd, msg, x, y).map(Op::Dock).into_iter().collect();
        }
        Vec::new()
    }

    fn cursor_of(&self, hwnd: HWND) -> Option<egui::CursorIcon> {
        if let Some(iw) = &self.island
            && iw.s.hwnd == hwnd
        {
            return Some(iw.s.cursor);
        }
        self.mini.as_ref().filter(|m| m.hwnd == hwnd).map(|m| m.cursor)
    }

    fn shutdown(&mut self) {
        self.tray_remove();
        self.island = None;
        self.mini = None;
        self.dock = None;
    }

    /// The dock's list took (or lost) the keyboard, or a key arrived for it.
    fn list_window(&self) -> Option<HWND> {
        self.dock.as_ref().and_then(|d| d.list_window())
    }
}

/// Which of the sides it is docked to are the real edge of the screen (not a taskbar)?
fn touching(p: Placement, mon: HMONITOR) -> [bool; 4] {
    let (m, w) = monitor_info(mon);
    let s = p.sides();
    [s[0] && w.left == m.left, s[1] && w.top == m.top, s[2] && w.right == m.right, s[3] && w.bottom == m.bottom]
}

/// How long a still press on the island takes to become a drag.
fn hold_time(iw: &IslandWin) -> Duration {
    Duration::from_millis(if iw.out.expanded { 320 } else { 160 })
}

/// Hand memory the closed tab no longer uses back to Windows (the heap keeps it otherwise).
pub fn trim_heap() {
    use windows::Win32::System::Memory::{HeapOptimizeResources, HeapSetInformation};
    // HEAP_OPTIMIZE_RESOURCES_INFORMATION { Version: 1, Flags: 0 }
    let info = [1u32, 0];
    unsafe {
        let _ = HeapSetInformation(None, HeapOptimizeResources, Some(info.as_ptr().cast()), 8);
    }
}

fn find_monitor(name: &str) -> HMONITOR {
    if !name.is_empty() {
        for m in all_monitors() {
            if monitor_name(m) == name {
                return m;
            }
        }
    }
    primary_monitor()
}

impl Drop for App {
    fn drop(&mut self) {
        self.shutdown();
        unsafe {
            let _ = WTSUnRegisterSessionNotification(self.host);
        }
    }
}

fn set_tip(dst: &mut [u16; 128], text: &str) {
    let w: Vec<u16> = text.encode_utf16().take(127).collect();
    dst[..w.len()].copy_from_slice(&w);
    dst[w.len()] = 0;
}

// ---------------- menus (run outside the app borrow: they pump messages) ----------------

const ID_OPEN: usize = 1;
const ID_ISLAND: usize = 2;
const ID_MINI: usize = 3;
const ID_STARTUP: usize = 4;
const ID_EXIT: usize = 5;
const ID_RESET: usize = 6;
const ID_SETTINGS: usize = 7;
const ID_CORNER: usize = 10; // + MiniCorner index
const ID_HIDE_MINI: usize = 20;
const ID_ADD_APP: usize = 30;
const ID_TILE_OPEN: usize = 31;
const ID_TILE_REMOVE: usize = 32;
const ID_DOCK: usize = 40;
const ID_DOCK_SETTINGS: usize = 41;
const ID_DOCK_BAR: usize = 42;
const ID_NEW: usize = 43;
const ID_PIN: usize = 44;
const ID_LEFT: usize = 45;
const ID_RIGHT: usize = 46;
const ID_CLOSE: usize = 47;
const ID_NOTIFY: usize = 48;
const ID_HIDE_PART: usize = 49;
const ID_AUTO_HIDE: usize = 50;
const ID_PIN_DOCK: usize = 51;
const ID_WIN_START: usize = 52;
const ID_FOLDER: usize = 53;
const ID_ADMIN: usize = 54;
const ID_WINDOW: usize = 100; // + index

/// Time stamp of the main app's settings.toml (theme changes).
fn settings_mtime() -> Option<std::time::SystemTime> {
    std::fs::metadata(crate::settings::path()?).ok()?.modified().ok()
}

/// Open RustTM's Settings (`page` = "settings", or "island" for the island's own card).
fn open_settings(page: &str) {
    launch::allow_foreground();
    if let Ok(exe) = std::env::current_exe() {
        let _ = std::process::Command::new(exe).args(["--page", page]).spawn();
    }
}

fn run_ops(ops: Vec<Op>) {
    for op in ops {
        match op {
            Op::Quit => {
                if with_app(|a| a.begin_quit()).unwrap_or(false) {
                    continue;
                }
                with_app(|a| a.shutdown());
                unsafe { PostQuitMessage(0) };
            }
            Op::Hub(next) => run_hub(next),
            Op::Dock(a) => run_dock(a),
            Op::TrayMenu => {
                let Some((island, mini)) = with_app(|a| (a.cfg.island, a.cfg.mini)) else { continue };
                let mut menu = Menu::default();
                menu.head = Some(Head { icon: Icon::RustTm, title: "RustTM".into(), sub: "Running in the background".into() });
                menu.item(ID_OPEN, G::Window, "Open RustTM");
                menu.rule();
                menu.switch(ID_ISLAND, G::Home, "Dynamic Island", island);
                menu.switch(ID_MINI, G::Tasks, "Mini monitor", mini);
                menu.switch(ID_DOCK, G::Sliders, "Dock instead of the taskbar", with_app(|a| a.cfg.dock.on).unwrap_or(false));
                menu.item(ID_RESET, G::Refresh, "Reset island position");
                menu.rule();
                menu.switch(ID_STARTUP, G::Bolt, "Start with Windows", config::start_with_windows());
                menu.danger(ID_EXIT, G::Close, "Exit background");
                let cmd = menu::track(menu, Place::Pointer);
                let ops = match cmd {
                    ID_OPEN => {
                        launch::open_rusttm();
                        Vec::new()
                    }
                    ID_ISLAND => with_app(|a| a.command(Cmd::ToggleIsland)).unwrap_or_default(),
                    ID_RESET => with_app(|a| a.command(Cmd::ResetIsland)).unwrap_or_default(),
                    ID_MINI => with_app(|a| a.command(Cmd::ToggleMini)).unwrap_or_default(),
                    ID_DOCK => with_app(|a| a.command(Cmd::ToggleDock)).unwrap_or_default(),
                    ID_STARTUP => {
                        config::set_start_with_windows(!config::start_with_windows());
                        Vec::new()
                    }
                    ID_EXIT => vec![Op::Quit],
                    _ => Vec::new(),
                };
                run_ops(ops);
            }
            Op::IslandMenu => {
                let mut menu = Menu::default();
                menu.item(ID_ADD_APP, G::Plus, "Add an app…");
                menu.item(ID_RESET, G::Refresh, "Reset position (top centre)");
                menu.item(ID_SETTINGS, G::Gear, "Island settings…");
                menu.rule();
                let dock = with_app(|a| a.cfg.dock.on).unwrap_or(false);
                menu.switch(ID_DOCK, G::Sliders, "Dock instead of the taskbar", dock);
                menu.danger(ID_ISLAND, G::Close, "Hide the Dynamic Island");
                let cmd = menu::track(menu, Place::Pointer);
                let ops = match cmd {
                    ID_ADD_APP => {
                        with_app(|a| a.add_shortcut());
                        Vec::new()
                    }
                    ID_RESET => with_app(|a| a.command(Cmd::ResetIsland)).unwrap_or_default(),
                    ID_SETTINGS => {
                        open_settings("island");
                        Vec::new()
                    }
                    ID_ISLAND => with_app(|a| a.command(Cmd::HideIsland)).unwrap_or_default(),
                    ID_DOCK => with_app(|a| a.command(Cmd::ToggleDock)).unwrap_or_default(),
                    _ => Vec::new(),
                };
                with_app(|a| a.collapse_island());
                run_ops(ops);
            }
            Op::FoundMenu(i) => found_menu(i),
            Op::TileMenu(i) => {
                let Some((name, target)) = with_app(|a| a.cfg.shortcuts.get(i).map(|s| (s.name.clone(), s.target.clone()))).flatten() else { continue };
                let mut menu = Menu::default();
                menu.item(ID_TILE_OPEN, G::Window, &format!("Open {name}"));
                if apps::can_admin(&target) {
                    menu.item(ID_ADMIN, G::Shield, "Run as administrator");
                }
                menu.item(ID_ADD_APP, G::Plus, "Add an app…");
                menu.item(ID_SETTINGS, G::Gear, "Island settings…");
                menu.rule();
                menu.danger(ID_TILE_REMOVE, G::Close, "Remove from the island");
                let cmd = menu::track(menu, Place::Pointer);
                match cmd {
                    ID_TILE_OPEN => {
                        with_app(|a| {
                            if let Some(sc) = a.cfg.shortcuts.get(i) {
                                apps::launch(&sc.target, &a.cfg.claude_target);
                            }
                        });
                    }
                    ID_ADMIN => launch_admin(&target),
                    ID_TILE_REMOVE => {
                        with_app(|a| a.remove_shortcut(i));
                    }
                    ID_ADD_APP => {
                        with_app(|a| a.add_shortcut());
                    }
                    ID_SETTINGS => open_settings("island"),
                    _ => {}
                }
                with_app(|a| a.collapse_island());
            }
            Op::MiniMenu => {
                let Some((corner, island)) = with_app(|a| (a.cfg.mini_corner, a.cfg.island)) else {
                    continue;
                };
                let mut menu = Menu::default();
                menu.item(ID_OPEN, G::Window, "Open RustTM");
                menu.rule();
                let corners = [MiniCorner::TopLeft, MiniCorner::TopRight, MiniCorner::BottomLeft, MiniCorner::BottomRight];
                for (i, c) in corners.iter().enumerate() {
                    menu.tick(ID_CORNER + i, c.label(), *c == corner);
                }
                if corner == MiniCorner::Custom {
                    menu.note("Custom position (drag to move)", true);
                }
                menu.rule();
                menu.switch(ID_ISLAND, G::Home, "Dynamic Island", island);
                menu.danger(ID_HIDE_MINI, G::Close, "Hide mini monitor");
                let cmd = menu::track(menu, Place::Pointer);
                let ops = match cmd {
                    ID_OPEN => {
                        launch::open_rusttm();
                        Vec::new()
                    }
                    c if (ID_CORNER..ID_CORNER + 4).contains(&c) => with_app(|a| {
                        a.cfg.mini_corner = corners[c - ID_CORNER];
                        a.cfg.save();
                        a.place_mini();
                        Vec::new()
                    })
                    .unwrap_or_default(),
                    ID_ISLAND => with_app(|a| a.command(Cmd::ToggleIsland)).unwrap_or_default(),
                    ID_HIDE_MINI => with_app(|a| a.command(Cmd::HideMini)).unwrap_or_default(),
                    _ => Vec::new(),
                };
                run_ops(ops);
            }
        }
    }
}

/// Ctrl+Shift is held: whatever is opened now opens as administrator, as everywhere in Windows.
pub fn ctrl_shift() -> bool {
    // Not `GetKeyState`: that only knows the keys while one of our windows has the keyboard.
    [VK_CONTROL, VK_SHIFT].iter().all(|k| unsafe { GetAsyncKeyState(k.0 as i32) } < 0)
}

/// Start something as administrator (normally, if it has no such way).
fn launch_admin(target: &str) {
    if !apps::can_admin(target) {
        expect_window();
        let claude = with_app(|a| a.cfg.claude_target.clone()).unwrap_or_default();
        apps::launch(target, &claude);
        return;
    }
    let visible = |w: &HWND| unsafe { IsWindowVisible(*w) }.as_bool();
    let Some((owner, earlier)) = with_app(|a| {
        let dock = a.dock.as_ref().map(|d| d.s.hwnd).filter(visible);
        let island = || a.island.as_ref().map(|i| i.s.hwnd).filter(visible);
        (dock.or_else(island).unwrap_or(a.host), a.prev_focus)
    }) else {
        return;
    };
    // Windows only shows its question right away to the program in front. Without this it
    // waits as a flashing shield in the taskbar.
    let front = unsafe { GetForegroundWindow() };
    let mut pid = 0;
    unsafe { GetWindowThreadProcessId(front, Some(&mut pid)) };
    let prev = if pid == std::process::id() { earlier } else { front };
    take_focus(owner);
    with_app(|a| a.prev_focus = HWND::default());
    apps::launch_admin(target, owner.0 as isize, prev.0 as isize);
}

/// The keyboard goes from our window `owner` back to `prev`, unless something else has it.
/// From any thread.
pub fn return_from(owner: isize, prev: isize) {
    // Windows' question has just closed.
    std::thread::sleep(Duration::from_millis(150));
    if unsafe { GetForegroundWindow() }.0 as isize == owner {
        return_to(HWND(prev as *mut _));
    }
}

/// Give one of our windows the keyboard, remembering who had it.
pub fn take_focus(hwnd: HWND) -> bool {
    unsafe {
        let front = GetForegroundWindow();
        if front != hwnd {
            with_app(|a| a.prev_focus = front);
            if !SetForegroundWindow(hwnd).as_bool() || GetForegroundWindow() != hwnd {
                // Windows refused: borrow the front window's right to change the focus.
                let (me, other) = (GetCurrentThreadId(), GetWindowThreadProcessId(front, None));
                if other != 0 && other != me {
                    let _ = AttachThreadInput(me, other, true);
                    let _ = SetForegroundWindow(hwnd);
                    let _ = AttachThreadInput(me, other, false);
                }
            }
        }
        let _ = SetFocus(Some(hwnd));
        GetForegroundWindow() == hwnd
    }
}

/// The keyboard returns to the window that had it before [`take_focus`].
pub fn give_focus_back() {
    if let Some(prev) = with_app(|a| std::mem::take(&mut a.prev_focus)) {
        return_to(prev);
    }
}

fn return_to(prev: HWND) {
    unsafe {
        if !IsWindow(Some(prev)).as_bool() {
            return;
        }
        // Some full-screen games minimise themselves when they lose the keyboard.
        if IsIconic(prev).as_bool() {
            let _ = ShowWindowAsync(prev, SW_RESTORE);
        }
        let _ = SetForegroundWindow(prev);
    }
}

/// The next window to open is one the user asked for from the dock.
fn expect_window() {
    with_app(|a| {
        if let Some(d) = a.dock.as_mut() {
            d.expect_window();
        }
    });
}

fn win_key(key: u8) {
    if let Some(host) = with_app(|a| a.host) {
        dock::win_key(host, Some(u16::from(key)));
    }
}

/// What a click on the dock asked for.
fn run_dock(ask: Ask) {
    let open_page = |p: Page, key: u8| {
        // Without an island: Windows' own panel.
        let shown = with_app(|a| {
            let Some(iw) = a.island.as_mut().filter(|iw| iw.s.shown && !iw.s.click_through()) else { return false };
            iw.ui.show_page(p);
            iw.s.request(Instant::now());
            true
        });
        if shown != Some(true) {
            win_key(key);
        }
    };
    match ask {
        Ask::Search => {
            let ops = with_app(|a| {
                let here = a.island.as_ref().is_some_and(|iw| iw.s.shown && !iw.s.click_through());
                // The second half of a double click: it is opening already.
                let twice = std::mem::replace(&mut a.search_at, Instant::now()).elapsed() < Duration::from_millis(700);
                (here && !(twice && a.hub.typing)).then(|| a.toggle_search()).or(here.then(Vec::new))
            });
            match ops.flatten() {
                Some(ops) => run_ops(ops),
                // No island: Windows' own search.
                None => win_key(b'S'),
            }
        }
        Ask::Controls => open_page(Page::Controls, b'A'),
        Ask::Calendar => open_page(Page::Calendar, b'N'),
        Ask::FocusList => {
            let Some(w) = with_app(|a| a.list_window()).flatten() else { return };
            let ok = take_focus(w);
            with_app(|a| {
                if let Some(d) = a.dock.as_mut().filter(|_| ok) {
                    d.list_focus(true);
                }
            });
        }
        Ask::Pin => {
            with_app(App::pin_new);
        }
        Ask::Browse => {
            let Some(host) = with_app(|a| a.host.0 as isize) else { return };
            launch::allow_foreground();
            // The dialog has its own thread, so the dock keeps moving meanwhile.
            let _ = std::thread::Builder::new().name("companion-browse".into()).spawn(move || unsafe {
                use windows::Win32::System::Ole::{OleInitialize, OleUninitialize};
                if OleInitialize(None).is_err() {
                    return;
                }
                if let Some(p) = apps::browse_file() {
                    super::drop::give(vec![p]);
                    let _ = PostMessageW(Some(HWND(host as *mut _)), dock::WM_DRAG, WPARAM(super::drop::DROPPED), LPARAM(i32::MAX as isize));
                }
                OleUninitialize();
            });
        }
        Ask::WinKey => {
            let Some(open) = with_app(|a| a.dock.as_mut().map(|d| d.toggle_start())).flatten() else { return };
            if open {
                return run_dock(Ask::FocusList);
            }
            // Closed again: back to the app from before.
            give_focus_back();
        }
        Ask::Menu(hit) => dock_menu(hit),
        Ask::StartItem(id) => start_item_menu(id),
        Ask::Admin => {
            if let Some(t) = with_app(|a| a.dock.as_mut().and_then(|d| d.take_admin())).flatten() {
                launch_admin(&t);
            }
        }
        Ask::Power(p) => power::run(p),
        Ask::StartSearch => {
            let ops = with_app(|a| a.toggle_search()).unwrap_or_default();
            if ops.is_empty() {
                win_key(b'S');
            }
            run_ops(ops);
        }
    }
}

/// Right-click on an app in the Start menu.
fn start_item_menu(id: u64) {
    let Some(Some((app, pinned))) = with_app(|a| a.dock.as_ref().and_then(|d| d.start_app(id))) else { return };
    let mut menu = Menu::default();
    let in_dock = with_app(|a| a.cfg.dock.pins.iter().flatten().any(|p| p.target == app.target)).unwrap_or(false);
    menu.head = Some(Head { icon: Icon::Generic, title: app.name.clone(), sub: String::new() });
    let picture = with_app(|a| a.dock.as_ref().and_then(|d| d.picture(&app.target, &a.icons))).flatten();
    menu.item(ID_NEW, G::Window, "Open");
    if apps::can_admin(&app.target) {
        menu.item(ID_ADMIN, G::Shield, "Run as administrator");
    }
    menu.rule();
    menu.item(ID_PIN, G::Pin, if pinned { "Unpin from Start" } else { "Pin to Start" });
    if !in_dock {
        menu.item(ID_PIN_DOCK, G::Plus, "Pin to the dock");
    }
    match menu::track_with(menu, Place::Pointer, picture) {
        ID_NEW => {
            expect_window();
            apps::launch(&app.target, "");
        }
        ID_ADMIN => launch_admin(&app.target),
        ID_PIN => {
            with_app(|a| {
                a.edit_dock(|c| {
                    // Until now it showed the dock's pins: keep those.
                    let shown = c.pins.clone().unwrap_or_default();
                    let pins = c.start_pins.get_or_insert(shown);
                    if pinned {
                        pins.retain(|p| p.target != app.target);
                    } else if pins.len() < config::MAX_PINS {
                        pins.push(app.clone());
                    }
                })
            });
        }
        ID_PIN_DOCK => {
            with_app(|a| {
                a.edit_dock(|c| {
                    let pins = c.pins.get_or_insert_default();
                    if pins.len() < config::MAX_PINS {
                        pins.push(app.clone());
                    }
                })
            });
        }
        _ => {}
    }
}

/// Right-click on a search result.
fn found_menu(i: usize) {
    let Some(f) = with_app(|a| a.hub.found(i)).flatten() else { return };
    let file = matches!(f.kind, FoundKind::File | FoundKind::Folder);
    let place = if file { Some(std::path::PathBuf::from(&f.target)) } else { (f.kind == FoundKind::App).then(|| file_of(&f.target)).flatten() };
    let mut menu = Menu::default();
    menu.item(ID_NEW, G::Window, if f.kind == FoundKind::Calc { "Copy" } else { "Open" });
    if matches!(f.kind, FoundKind::App | FoundKind::File) && apps::can_admin(&f.target) {
        menu.item(ID_ADMIN, G::Shield, "Run as administrator");
    }
    if place.is_some() {
        menu.item(ID_FOLDER, G::Folder, "Open file location");
    }
    let how = match menu::track(menu, Place::Pointer) {
        ID_NEW => How::Normal,
        ID_ADMIN => How::Admin,
        ID_FOLDER => {
            if let Some(p) = place {
                launch::allow_foreground();
                crate::sys::winutil::open_file_location(&p);
            }
            with_app(|a| a.collapse_island());
            return;
        }
        _ => return,
    };
    run_hub(Next::Open(Box::new(f), how));
}

/// The file behind something in the dock. `None` for Store apps, links and RustTM's own entries.
pub fn file_of(target: &str) -> Option<std::path::PathBuf> {
    let p = std::path::PathBuf::from(target);
    if target.starts_with("shell:") {
        return apps::program_of(target).map(|p| p.0).filter(|p| p.is_file());
    }
    // A shortcut leads to the program; one that can't be followed shows itself.
    let real = target.to_lowercase().ends_with(".lnk").then(|| crate::sys::fileinfo::resolve_shortcut(&p)).flatten().map(|r| r.0).filter(|p| p.is_file());
    real.or_else(|| (p.is_absolute() && p.exists()).then_some(p))
}

fn dock_menu(hit: Option<Hit>) {
    let Some((host, app)) = with_app(|a| {
        let app = match hit {
            Some(Hit::App(k)) => a.dock.as_ref().and_then(|d| d.app(k)).map(|i| (k, i)),
            _ => None,
        };
        (a.host, app)
    }) else {
        return;
    };
    let mut menu = Menu::default();
    let mut picture = None;
    let short = |t: &str| {
        let s: String = t.chars().take(48).collect();
        if s.len() < t.len() { format!("{s}…") } else { s }
    };
    // Parts that can be taken off the dock right here.
    let part = match hit {
        Some(Hit::Start) => Some("Remove the Start button"),
        Some(Hit::Search) => Some("Remove the search button"),
        Some(Hit::Background) => Some("Remove the background apps arrow"),
        Some(Hit::Lang) => Some("Remove the keyboard language"),
        Some(Hit::Status) => Some("Remove quick controls"),
        Some(Hit::Clock) => Some("Remove the date and time"),
        Some(Hit::Desktop) => Some("Remove Show desktop"),
        Some(Hit::Add) => Some("Remove the add button"),
        _ => None,
    };
    if let Some((_, i)) = &app {
        let n = i.windows.len();
        let icon = match i.target.as_str() {
            config::RUSTTM_TARGET => Icon::RustTm,
            config::CLAUDE_TARGET => Icon::Claude,
            t if apps::is_url(t) => Icon::Web,
            t if super::wins::is_uac(t) => Icon::Shield,
            _ => Icon::Generic,
        };
        let sub = match n {
            0 if i.pin.is_some() => "Not running".to_string(),
            0 => String::new(),
            1 => "1 window".into(),
            n => format!("{n} windows"),
        };
        menu.head = Some(Head { icon, title: i.name.clone(), sub });
        picture = with_app(|a| a.dock.as_ref().and_then(|d| d.picture(&i.target, &a.icons))).flatten();
        if super::wins::is_uac(&i.target) {
            // Not an app: all that can be done is to answer.
            menu.item(ID_WINDOW, G::Window, "Show the permission prompt");
        } else {
            // A single window that only says the app's name again adds nothing.
            let plain = matches!(i.windows.as_slice(), [(_, t)] if *t == i.name);
            for (n, (_, t)) in i.windows.iter().take(if plain { 0 } else { 10 }).enumerate() {
                menu.item(ID_WINDOW + n, G::Window, &short(t));
            }
            if !i.windows.is_empty() {
                menu.rule();
            }
            menu.item(ID_NEW, G::Plus, if i.windows.is_empty() { "Open" } else { "Open a new window" });
            if apps::can_admin(&i.target) {
                menu.item(ID_ADMIN, G::Shield, "Run as administrator");
            }
            if file_of(&i.target).is_some() {
                menu.item(ID_FOLDER, G::Folder, "Open file location");
            }
            menu.rule();
            menu.item(ID_PIN, G::Pin, if i.pin.is_some() { "Remove from the dock" } else { "Keep in the dock" });
            if let Some(n) = i.pin {
                if n > 0 {
                    menu.item(ID_LEFT, G::Left, "Move left");
                }
                if n + 1 < i.pins {
                    menu.item(ID_RIGHT, G::Right, "Move right");
                }
            }
            if !i.windows.is_empty() {
                menu.rule();
                menu.danger(ID_CLOSE, G::Close, if i.windows.len() > 1 { "Close all windows" } else { "Close window" });
            }
        }
    } else {
        if hit == Some(Hit::Start) {
            menu.item(ID_WIN_START, G::Window, "Open the Windows Start menu");
        }
        if hit == Some(Hit::Clock) {
            menu.item(ID_NOTIFY, G::Calendar, "Windows notifications");
        }
        if let Some(t) = part {
            menu.item(ID_HIDE_PART, G::Minus, t);
            menu.rule();
        }
        menu.item(ID_OPEN, G::Tasks, "Open RustTM");
        menu.switch(ID_AUTO_HIDE, G::Sliders, "Hide automatically", with_app(|a| a.cfg.dock.auto_hide).unwrap_or(false));
        menu.item(ID_DOCK_BAR, G::Up, "Show the Windows taskbar for a moment");
        menu.item(ID_DOCK_SETTINGS, G::Gear, "Dock settings…");
        menu.rule();
        menu.danger(ID_DOCK, G::Close, "Turn off the dock");
    }
    let (x, y) = with_app(|a| a.dock.as_ref().map(|d| d.menu_place(hit))).flatten().unwrap_or_else(cursor);
    // Everything stands still while the menu is open, so the dock is drawn once more first.
    with_app(|a| a.quiet_dock(true));
    let cmd = menu::track_with(menu, Place::On(x, y), picture);
    with_app(|a| a.quiet_dock(false));
    if let Some((k, i)) = app {
        match cmd {
            ID_NEW => {
                with_app(|a| {
                    if let Some(d) = a.dock.as_mut() {
                        d.launch(k, &i.target);
                    }
                });
            }
            ID_ADMIN => launch_admin(&i.target),
            ID_PIN => {
                with_app(|a| {
                    a.edit_dock(|c| {
                        let pins = c.pins.get_or_insert_default();
                        match i.pin {
                            Some(n) if n < pins.len() => {
                                let gone = pins.remove(n).target;
                                if !c.start_pins.iter().flatten().any(|p| p.target == gone) {
                                    apps::forget(&gone);
                                }
                            }
                            _ if pins.len() < config::MAX_PINS => pins.push(config::Shortcut { name: i.name.clone(), target: i.target.clone() }),
                            _ => {}
                        }
                    })
                });
            }
            ID_FOLDER => {
                if let Some(f) = file_of(&i.target) {
                    launch::allow_foreground();
                    crate::sys::winutil::open_file_location(&f);
                }
            }
            ID_LEFT | ID_RIGHT => {
                with_app(|a| {
                    a.edit_dock(|c| {
                        if let (Some(pins), Some(n)) = (c.pins.as_mut(), i.pin) {
                            let m = if cmd == ID_LEFT { n.saturating_sub(1) } else { n + 1 };
                            if n < pins.len() && m < pins.len() {
                                pins.swap(n, m);
                            }
                        }
                    })
                });
            }
            ID_CLOSE => {
                with_app(|a| {
                    if let Some(d) = a.dock.as_ref() {
                        i.windows.iter().for_each(|w| d.close_window(w.0));
                    }
                });
            }
            c if c >= ID_WINDOW => {
                if let Some(w) = i.windows.get(c - ID_WINDOW) {
                    super::wins::activate(w.0);
                }
            }
            _ => {}
        }
        return;
    }
    match cmd {
        ID_WIN_START => dock::win_key(host, None),
        ID_NOTIFY => dock::win_key(host, Some(u16::from(b'N'))),
        ID_OPEN => {
            expect_window();
            launch::open_rusttm();
        }
        ID_DOCK_BAR => {
            with_app(|a| {
                if let Some(d) = a.dock.as_mut() {
                    d.show_taskbar();
                }
            });
        }
        ID_AUTO_HIDE => {
            with_app(|a| a.edit_dock(|c| c.auto_hide = !c.auto_hide));
        }
        ID_DOCK_SETTINGS => {
            expect_window();
            open_settings("dock");
        }
        ID_DOCK => run_ops(with_app(|a| a.command(Cmd::ToggleDock)).unwrap_or_default()),
        ID_HIDE_PART => {
            with_app(|a| {
                a.edit_dock(|c| match hit {
                    Some(Hit::Start) => c.start = false,
                    Some(Hit::Search) => c.search = false,
                    Some(Hit::Background) => c.background = false,
                    Some(Hit::Lang) => c.language = false,
                    Some(Hit::Status) => c.status = false,
                    Some(Hit::Clock) => (c.time, c.date) = (false, false),
                    Some(Hit::Desktop) => c.desktop = false,
                    Some(Hit::Add) => c.add = false,
                    _ => {}
                })
            });
        }
        _ => {}
    }
}

/// Things a tab asked for that take the keyboard focus or start programs.
fn run_hub(next: Next) {
    match next {
        Next::None => {}
        Next::Collapse => {
            with_app(|a| a.collapse_island_now());
        }
        Next::OpenRustTm => {
            with_app(|a| a.collapse_island());
            launch::open_rusttm();
        }
        Next::PickColor => {
            let Some(host) = with_app(|a| {
                a.collapse_island_now();
                a.host
            }) else {
                return;
            };
            tools::pick_color(host, WM_APP_COLOR);
        }
        Next::Focus => {
            let Some(hwnd) = with_app(|a| a.island.as_ref().map(|i| i.s.hwnd)).flatten() else { return };
            let ok = take_focus(hwnd);
            with_app(|a| {
                a.hub.typing = ok;
                a.redraw_island();
            });
        }
        Next::Unfocus | Next::Release => {
            let Some((prev, hwnd)) = with_app(|a| {
                a.hub.typing = false;
                (std::mem::take(&mut a.prev_focus), a.island.as_ref().map(|i| i.s.hwnd))
            }) else {
                return;
            };
            unsafe {
                // Only if the island still has it: never steal it from an app opened meanwhile.
                if Some(GetForegroundWindow()) == hwnd && IsWindow(Some(prev)).as_bool() {
                    let _ = SetForegroundWindow(prev);
                }
            }
        }
        Next::Open(f, how) => {
            if f.kind == FoundKind::Calc {
                with_app(|a| a.hub.copy_text(f.target.clone()));
                return;
            }
            // Open first, while the island still has the right to hand over the focus.
            if how == How::Admin && matches!(f.kind, FoundKind::App | FoundKind::File) {
                launch_admin(&f.target);
            } else {
                search::open(&f, how == How::Folder);
            }
            with_app(|a| {
                a.hub.typing = false;
                a.prev_focus = HWND::default();
                a.collapse_island();
            });
        }
    }
}

// ---------------- window procedures ----------------

unsafe extern "system" fn host_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    let cmd_msg = CMD_MSG.load(Ordering::Relaxed);
    let taskbar = TASKBAR_CREATED.load(Ordering::Relaxed);
    match msg {
        WM_APP_STATS => {
            with_app(|a| a.on_stats());
            return LRESULT(0);
        }
        WM_APP_MEDIA => {
            with_app(|a| a.redraw_island());
            return LRESULT(0);
        }
        WM_APP_ICONS => {
            with_app(|a| a.redraw_island());
            return LRESULT(0);
        }
        WM_APP_HUB => {
            run_ops(with_app(|a| a.hub_news()).unwrap_or_default());
            return LRESULT(0);
        }
        WM_APP_COLOR => {
            let c = wp.0 as u32;
            with_app(|a| {
                a.hub.copy_text(format!("#{:02X}{:02X}{:02X}", c & 0xFF, c >> 8 & 0xFF, c >> 16 & 0xFF));
                // Show the result: the clipboard tab has the new colour on top.
                if let Some(iw) = a.island.as_mut() {
                    iw.ui.show_page(Page::Clipboard);
                    iw.s.request(Instant::now());
                }
            });
            return LRESULT(0);
        }
        WM_APP_DOCK => {
            with_app(|a| {
                if let Some(d) = a.dock.as_mut() {
                    d.tasks_changed();
                }
            });
            return LRESULT(0);
        }
        dock::WM_PRESS => {
            with_app(|a| {
                if let Some(d) = a.dock.as_mut() {
                    d.pressed(wp.0 as isize);
                }
            });
            return LRESULT(0);
        }
        dock::WM_APPEARED => {
            with_app(|a| {
                if let Some(d) = a.dock.as_mut() {
                    let now = unsafe { windows::Win32::System::SystemInformation::GetTickCount() };
                    d.appeared(wp.0 as isize, now.wrapping_sub(lp.0 as u32).min(60_000));
                }
            });
            return LRESULT(0);
        }
        dock::WM_WINKEY => {
            run_ops(vec![Op::Dock(Ask::WinKey)]);
            return LRESULT(0);
        }
        dock::WM_DRAG => {
            with_app(|a| {
                if a.dock.as_mut().is_some_and(|d| d.dragged(wp.0, lp.0 as i32)) {
                    a.pin_new();
                }
            });
            return LRESULT(0);
        }
        dock::WM_APPBAR => {
            // 1 = another bar appeared or moved.
            if wp.0 == 1 {
                with_app(|a| {
                    if let Some(d) = a.dock.as_mut() {
                        d.appbar_moved();
                    }
                });
            }
            return LRESULT(0);
        }
        WM_CLIPBOARDUPDATE => {
            with_app(|a| a.hub.clipboard_changed());
            return LRESULT(0);
        }
        WM_HOTKEY => {
            run_ops(with_app(|a| a.toggle_search()).unwrap_or_default());
            return LRESULT(0);
        }
        WM_APP_TRAY => {
            match (lp.0 & 0xFFFF) as u32 {
                WM_LBUTTONUP => launch::open_rusttm(),
                WM_RBUTTONUP | WM_CONTEXTMENU => run_ops(vec![Op::TrayMenu]),
                _ => {}
            }
            return LRESULT(0);
        }
        WM_DISPLAYCHANGE | WM_DPICHANGED | WM_APP_RELAYOUT => {
            with_app(|a| a.relayout());
        }
        WM_WTSSESSION_CHANGE => {
            // lock / unlock / remote connect …
            with_app(|a| a.collapse_island());
        }
        WM_POWERBROADCAST => {
            with_app(|a| a.collapse_island());
        }
        WM_SETTINGCHANGE => {
            if wp.0 as u32 == SPI_SETWORKAREA.0 {
                with_app(|a| a.relayout());
            } else {
                // Time format / Windows light-dark / accent changes.
                with_app(|a| {
                    a.h24_windows = config::windows_uses_24h();
                    a.load_theme(true);
                    a.redraw_island();
                });
            }
        }
        WM_DWMCOLORIZATIONCOLORCHANGED => {
            // Windows accent colour changed ("Use the Windows accent colour").
            with_app(|a| a.load_theme(true));
        }
        WM_ENDSESSION => {
            if wp.0 != 0 {
                with_app(|a| a.shutdown());
            }
        }
        WM_DESTROY => {
            unsafe { PostQuitMessage(0) };
        }
        m if m != 0 && m == cmd_msg => {
            if let Some(cmd) = Cmd::from_code(wp.0) {
                let ops = with_app(|a| a.command(cmd)).unwrap_or_default();
                run_ops(ops);
            }
            return LRESULT(0);
        }
        m if m != 0 && m == FPS_MSG.load(Ordering::Relaxed) => {
            with_app(|a| a.fps.told(wp.0, lp.0 as u32));
            return LRESULT(0);
        }
        m if m != 0 && m == SHELL_HOOK.load(Ordering::Relaxed) => {
            with_app(|a| {
                if let Some(d) = a.dock.as_mut() {
                    d.shell_event(wp.0, lp.0);
                }
            });
            return LRESULT(0);
        }
        m if m != 0 && m == taskbar => {
            with_app(|a| {
                if let Some(d) = a.dock.as_mut() {
                    d.explorer_restarted();
                }
                a.tray_added = false;
                a.tray_refresh_icon();
                a.tray_add();
            });
        }
        _ => {}
    }
    unsafe { DefWindowProcW(hwnd, msg, wp, lp) }
}

unsafe extern "system" fn surface_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    if menu::owns(hwnd) {
        match msg {
            WM_MOUSEMOVE | WM_LBUTTONDOWN | WM_LBUTTONUP | WM_RBUTTONDOWN | WM_RBUTTONUP | WM_KEYDOWN | WM_KILLFOCUS => {
                menu::message(msg, wp, lp);
                return LRESULT(0);
            }
            WM_CLOSE | WM_SYSCHAR | WM_CHAR | WM_CAPTURECHANGED | WM_DPICHANGED => return LRESULT(0),
            WM_MOUSEACTIVATE => return LRESULT(MA_NOACTIVATE as isize),
            _ => return unsafe { DefWindowProcW(hwnd, msg, wp, lp) },
        }
    }
    match msg {
        // Clicking the island / mini monitor never takes focus from the app you're using.
        WM_MOUSEACTIVATE => return LRESULT(MA_NOACTIVATE as isize),
        WM_SETCURSOR if (lp.0 & 0xFFFF) as u32 == HTCLIENT => {
            let hand = with_app(|a| a.cursor_of(hwnd)).flatten() == Some(egui::CursorIcon::PointingHand);
            unsafe {
                if let Ok(c) = LoadCursorW(None, if hand { IDC_HAND } else { IDC_ARROW }) {
                    SetCursor(Some(c));
                }
            }
            return LRESULT(1);
        }
        WM_CHAR | WM_KEYDOWN if with_app(|a| a.list_window() == Some(hwnd)).unwrap_or(false) => {
            let closed = with_app(|a| {
                let d = a.dock.as_mut()?;
                if msg == WM_CHAR { d.char(wp.0 as u16) } else { d.key(wp.0 as u16) }
                let closed = d.list_window().is_none();
                if let Some(ask) = d.take_ask() {
                    a.pending.push(Op::Dock(ask));
                    a.redraw_island();
                }
                // Closed with Esc: back to the app from before.
                (msg == WM_KEYDOWN && wp.0 == 0x1B && closed).then(|| std::mem::take(&mut a.prev_focus))
            });
            if let Some(Some(prev)) = closed {
                return_to(prev);
            }
            return LRESULT(0);
        }
        WM_CHAR | WM_KEYDOWN => {
            let ops = with_app(|a| a.key_msg(msg, wp.0)).unwrap_or_default();
            run_ops(ops);
            return LRESULT(0);
        }
        WM_MOUSEWHEEL => {
            let delta = (wp.0 >> 16) as u16 as i16 as i32;
            with_app(|a| match a.dock.as_mut() {
                Some(d) if d.owns(hwnd) => match d.wheel_volume(delta as f32) {
                    Some(n) => {
                        a.hub.act(super::hub::HubAction::VolumeBy(n));
                    }
                    None => d.wheel(delta as f32),
                },
                _ => a.wheel(delta),
            });
            return LRESULT(0);
        }
        // Clicked elsewhere: the search box lets go and the island closes by itself.
        WM_KILLFOCUS => {
            with_app(|a| {
                if a.list_window() == Some(hwnd) {
                    if let Some(d) = a.dock.as_mut() {
                        d.list_focus(false);
                    }
                    return;
                }
                a.hub.typing = false;
                a.redraw_island();
            });
        }
        // Alt (e.g. Alt+Shift to change the keyboard language) would open the window's hidden
        // menu and swallow the next keys.
        WM_SYSCOMMAND if wp.0 & 0xFFF0 == SC_KEYMENU as usize => return LRESULT(0),
        WM_SYSCHAR => return LRESULT(0),
        // Alt+F4 while searching must not destroy the island's window.
        WM_CLOSE => return LRESULT(0),
        WM_MOUSEMOVE | WM_LBUTTONDOWN | WM_LBUTTONUP | WM_RBUTTONDOWN | WM_RBUTTONUP | WM_MOUSELEAVE
        | WM_MBUTTONUP | WM_CAPTURECHANGED => {
            if msg == WM_MOUSEMOVE {
                track_leave(hwnd);
            }
            let ops = with_app(|a| a.surface_msg(hwnd, msg, lp)).unwrap_or_default();
            run_ops(ops);
            return LRESULT(0);
        }
        // Display scale changed under the window: rebuild both windows (from the host, not
        // from inside this window's own message).
        WM_DPICHANGED => {
            if let Some(host) = with_app(|a| a.host) {
                unsafe {
                    let _ = PostMessageW(Some(host), WM_APP_RELAYOUT, WPARAM(0), LPARAM(0));
                }
            }
            return LRESULT(0);
        }
        _ => {}
    }
    unsafe { DefWindowProcW(hwnd, msg, wp, lp) }
}

/// Ask for WM_MOUSELEAVE (a hint only: the island also polls the cursor).
fn track_leave(hwnd: HWND) {
    use windows::Win32::UI::Input::KeyboardAndMouse::{TME_LEAVE, TRACKMOUSEEVENT, TrackMouseEvent};
    let mut tme = TRACKMOUSEEVENT {
        cbSize: std::mem::size_of::<TRACKMOUSEEVENT>() as u32,
        dwFlags: TME_LEAVE,
        hwndTrack: hwnd,
        dwHoverTime: 0,
    };
    unsafe {
        let _ = TrackMouseEvent(&mut tme);
    }
}

/// The exe's icon (resource id 1) at the small (tray) or large icon size for `hwnd`'s DPI.
fn load_icon(hwnd: HWND, small: bool) -> HICON {
    unsafe {
        let hinst = GetModuleHandleW(None).ok();
        let dpi = if hwnd.is_invalid() { 96 } else { GetDpiForWindow(hwnd).max(96) };
        let cx = GetSystemMetricsForDpi(if small { SM_CXSMICON } else { SM_CXICON }, dpi);
        // MAKEINTRESOURCE(1): the icon build.rs embeds as resource 1. (Not `ptr::dangling`,
        // which is address 2 = resource 2, a blank tray icon.)
        let id1 = PCWSTR(std::ptr::without_provenance::<u16>(1));
        if let Some(h) = hinst
            && let Ok(img) = LoadImageW(Some(h.into()), id1, IMAGE_ICON, cx, cx, LR_DEFAULTCOLOR)
        {
            return HICON(img.0);
        }
        LoadIconW(None, IDI_APPLICATION).unwrap_or_default()
    }
}

/// Entry point for `rusttm.exe --background`. Blocks until the companion exits.
pub fn run() {
    // One companion per user session.
    let Ok(mutex) = (unsafe { CreateMutexW(None, true, MUTEX_NAME) }) else { return };
    if unsafe { GetLastError() } == ERROR_ALREADY_EXISTS {
        unsafe {
            let _ = CloseHandle(mutex);
        }
        return;
    }
    unsafe {
        // Per-monitor DPI aware (v2): crisp at 125 % / 150 %, exact pixel positions.
        SetProcessDpiAwarenessContext(-4);
        // For files dragged onto the dock.
        let _ = windows::Win32::System::Ole::OleInitialize(None);
    }
    let Ok(hinst) = (unsafe { GetModuleHandleW(None) }) else { return };
    let arrow = unsafe { LoadCursorW(None, IDC_ARROW) }.unwrap_or_default();
    let (big, small) = (load_icon(HWND::default(), false), load_icon(HWND::default(), true));
    for (class, proc_) in [
        (WINDOW_CLASS, host_proc as unsafe extern "system" fn(HWND, u32, WPARAM, LPARAM) -> LRESULT),
        (SURFACE_CLASS, surface_proc),
    ] {
        let wc = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            style: CS_HREDRAW | CS_VREDRAW,
            lpfnWndProc: Some(proc_),
            hInstance: hinst.into(),
            hCursor: arrow,
            hIcon: big,
            hIconSm: small,
            lpszClassName: class,
            ..Default::default()
        };
        unsafe { RegisterClassExW(&wc) };
    }
    // Hidden top-level (not message-only) so it also receives TaskbarCreated / display changes.
    let Ok(host) = (unsafe {
        CreateWindowExW(
            WINDOW_EX_STYLE(WS_EX_TOOLWINDOW.0),
            WINDOW_CLASS,
            w!("RustTM Background"),
            WS_POPUP,
            0,
            0,
            0,
            0,
            None,
            None,
            Some(hinst.into()),
            None,
        )
    }) else {
        return;
    };
    let cmd_msg = message_id();
    CMD_MSG.store(cmd_msg, Ordering::Relaxed);
    SHELL_HOOK.store(unsafe { RegisterWindowMessageW(w!("SHELLHOOK")) }, Ordering::Relaxed);
    FPS_MSG.store(crate::sys::fps::message_id(), Ordering::Relaxed);
    TASKBAR_CREATED.store(unsafe { RegisterWindowMessageW(w!("TaskbarCreated")) }, Ordering::Relaxed);
    unsafe {
        // RustTM may run elevated while we don't (or the other way round): let its commands in.
        let _ = ChangeWindowMessageFilterEx(host, cmd_msg, MSGFLT_ALLOW, None);
        let _ = ChangeWindowMessageFilterEx(host, TASKBAR_CREATED.load(Ordering::Relaxed), MSGFLT_ALLOW, None);
        // Lock / unlock notifications (NOTIFY_FOR_THIS_SESSION).
        let _ = WTSRegisterSessionNotification(host, 0);
    }

    // Shortcuts, Store apps and the dock's glass need COM on this thread.
    let _com = apps::ComGuard::new();
    let cfg = Config::load();
    // Left hidden by a RustTM that was cut off (a power cut, say).
    if !cfg.dock.on && crate::sys::taskbar::hidden() {
        crate::sys::taskbar::restore();
    }
    let shared = Arc::new(Shared::default());
    let city = Arc::new(Mutex::new(cfg.city.clone()));
    let h = host.0 as isize;
    stats::spawn(shared.clone(), move || post(h, WM_APP_STATS));
    let lyrics_tx = lyrics::spawn(shared.clone(), move || post(h, WM_APP_MEDIA));
    let media_tx = media::spawn(shared.clone(), move || post(h, WM_APP_MEDIA), lyrics_tx);
    let weather_tx = weather::spawn(shared.clone(), city.clone(), move || post(h, WM_APP_MEDIA));
    let icons: IconCache = Arc::default();
    let icon_tx = spawn_icon_worker(icons.clone(), move || post(h, WM_APP_ICONS));

    let hub = Hub::new(host, cfg.clipboard_history, move || hub_changed(h));
    unsafe {
        let _ = windows::Win32::System::DataExchange::AddClipboardFormatListener(host);
    }

    let app = App {
        host,
        cfg,
        h24_windows: config::windows_uses_24h(),
        shared,
        city,
        media_tx,
        weather_tx,
        icon_tx,
        icons,
        pacer: Pacer::new(),
        island: None,
        mini: None,
        mini_ui: MiniUi,
        mini_fs_hidden: false,
        mini_passage: None,
        dock: None,
        quitting: false,
        tray_icon: load_icon(host, true),
        tray_added: false,
        last_island_key: u64::MAX,
        tip_at: Instant::now(),
        topmost_at: Instant::now(),
        game: None,
        judged: None,
        fps: crate::sys::fps::Remote::new(),
        theme_mtime: None,
        theme_at: Instant::now(),
        hub,
        pending: Vec::new(),
        prev_focus: HWND::default(),
        search_at: Instant::now() - Duration::from_secs(5),
        settled: 0,
        hotkey: String::new(),
    };
    let timer = app.pacer.handle();
    APP.with(|a| *a.borrow_mut() = Some(app));
    with_app(|a| {
        a.load_theme(false);
        a.tray_add();
        a.apply_config();
    });

    // Messages + frame timer.
    let mut msg = MSG::default();
    'outer: loop {
        unsafe {
            while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                if msg.message == WM_QUIT {
                    break 'outer;
                }
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }
        let now = Instant::now();
        let due = with_app(|a| a.next_due()).flatten();
        match due {
            Some(d) if d <= now + Duration::from_micros(500) => {
                let ops = with_app(|a| a.on_tick()).unwrap_or_default();
                run_ops(ops);
                continue;
            }
            Some(d) => {
                with_app(|a| a.pacer.arm(d));
            }
            None => {}
        }
        let handles = [timer];
        let r = unsafe {
            MsgWaitForMultipleObjectsEx(
                if due.is_some() { Some(&handles[..]) } else { None },
                u32::MAX,
                QS_ALLINPUT,
                MWMO_INPUTAVAILABLE,
            )
        };
        if due.is_some() && r == WAIT_OBJECT_0 {
            let ops = with_app(|a| a.on_tick()).unwrap_or_default();
            run_ops(ops);
        }
    }
    APP.with(|a| {
        if let Ok(mut g) = a.try_borrow_mut() {
            g.take();
        }
    });
    unsafe {
        let _ = CloseHandle(mutex);
    }
}
