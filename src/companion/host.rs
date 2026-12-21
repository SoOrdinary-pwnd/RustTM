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
use windows::Win32::System::Threading::CreateMutexW;
use windows::Win32::UI::HiDpi::{GetDpiForWindow, GetSystemMetricsForDpi};
use windows::Win32::UI::Input::KeyboardAndMouse::{ReleaseCapture, SetCapture};
use windows::Win32::UI::Shell::{NIF_ICON, NIF_MESSAGE, NIF_TIP, NIM_ADD, NIM_DELETE, NIM_MODIFY, NOTIFYICONDATAW, Shell_NotifyIconW};
use windows::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CS_HREDRAW, CS_VREDRAW, ChangeWindowMessageFilterEx, CreatePopupMenu, CreateWindowExW, DefWindowProcW,
    DestroyIcon, DestroyMenu, DispatchMessageW, GA_ROOT, GetAncestor, GetCursorPos, HICON, HMENU, HTCLIENT, IDC_ARROW, IDC_HAND,
    IDI_APPLICATION, IMAGE_ICON, LR_DEFAULTCOLOR, LoadCursorW, LoadIconW, LoadImageW, MA_NOACTIVATE, MENU_ITEM_FLAGS,
    MF_CHECKED, MF_GRAYED, MF_SEPARATOR, MF_STRING, MSG, MSGFLT_ALLOW, MWMO_INPUTAVAILABLE, MsgWaitForMultipleObjectsEx,
    PM_REMOVE, PeekMessageW, PostMessageW, PostQuitMessage, QS_ALLINPUT, RegisterClassExW, RegisterWindowMessageW,
    SM_CXICON, SM_CXSMICON, SPI_SETWORKAREA, SetCursor, SetForegroundWindow, SetMenuDefaultItem, TPM_NONOTIFY, TPM_RETURNCMD,
    TPM_RIGHTBUTTON, TrackPopupMenu, TranslateMessage, WINDOW_EX_STYLE, WM_APP, WM_CAPTURECHANGED, WM_CONTEXTMENU, WM_DESTROY,
    WM_DISPLAYCHANGE, WM_DPICHANGED, WM_ENDSESSION, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MOUSEACTIVATE, WM_MOUSEMOVE, WM_NULL,
    WM_POWERBROADCAST, WM_QUIT, WM_RBUTTONDOWN, WM_RBUTTONUP, WM_SETCURSOR, WM_SETTINGCHANGE, WNDCLASSEXW, WS_EX_TOOLWINDOW,
    WS_POPUP, WindowFromPoint,
};
use windows::core::{BOOL, PCWSTR, w};

use super::anim::Spring;
use super::config::{self, Config, MiniCorner};
use super::island::{self, IslandUi};
use super::media::MediaCmd;
use super::mini::{self, MiniUi};
use super::pacer::Pacer;
use super::place::{Area, Placement};
use super::state::{Art, Clock, LyricsState, Shared};
use super::surface::{Surface, monitor_info, monitor_name, monitor_scale};
use super::weather::WeatherCmd;
use super::{apps, fonts, launch, look, lyrics, media, power, stats, text, weather};
use crate::sys::companion::{Cmd, MUTEX_NAME, WINDOW_CLASS, message_id};

const SURFACE_CLASS: PCWSTR = w!("RustTM.Companion.Surface");
const WM_APP_STATS: u32 = WM_APP + 1;
const WM_APP_MEDIA: u32 = WM_APP + 2;
const WM_APP_RELAYOUT: u32 = WM_APP + 3;
const WM_APP_ICONS: u32 = WM_APP + 4;
const WM_APP_TRAY: u32 = WM_APP + 10;
const WM_MOUSELEAVE: u32 = 0x02A3;
const WM_WTSSESSION_CHANGE: u32 = 0x02B1;
const WM_DWMCOLORIZATIONCOLORCHANGED: u32 = 0x0320;
const TRAY_ID: u32 = 1;

static CMD_MSG: AtomicU32 = AtomicU32::new(0);
static TASKBAR_CREATED: AtomicU32 = AtomicU32::new(0);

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

fn cursor() -> (i32, i32) {
    let mut p = POINT::default();
    let _ = unsafe { GetCursorPos(&mut p) };
    (p.x, p.y)
}

fn primary_monitor() -> HMONITOR {
    unsafe { MonitorFromPoint(POINT { x: 0, y: 0 }, MONITOR_DEFAULTTOPRIMARY) }
}

fn all_monitors() -> Vec<HMONITOR> {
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
fn to_image(w: usize, h: usize, rgba: &[u8], size: usize) -> egui::ColorImage {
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
    press: Option<Press>,
    /// Dragging: which point of the pill the cursor holds.
    drag: Option<Vec2>,
    /// After a drop, the pill glides into its snapped spot (offset in physical pixels).
    settle: (Spring, Spring),
    settle_t: Option<Instant>,
    /// Window origin of the last frame (physical pixels).
    origin: (i32, i32),
    fs_hidden: bool,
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
    tray_icon: HICON,
    tray_added: bool,
    last_island_key: u64,
    tip_at: Instant,
    topmost_at: Instant,
    /// The fullscreen app in front, and whether it behaves like a game.
    game: Option<GameTrack>,
    /// `settings.toml` (the main app's theme) as last read, and when it was last checked.
    theme_mtime: Option<std::time::SystemTime>,
    theme_at: Instant,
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
        open_settings();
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
        } else if !self.cfg.island && self.island.is_some() {
            self.island = None;
        } else if let Some(iw) = self.island.as_mut() {
            // Position may have been reset from Settings.
            let want_mon = find_monitor(&self.cfg.island_monitor);
            if want_mon != iw.mon || self.cfg.spot(&iw.mon_name) != iw.place {
                self.island = None;
                self.create_island();
            }
        }
        self.request_icons();
        if self.cfg.mini && self.mini.is_none() {
            self.create_mini();
        } else if !self.cfg.mini && self.mini.is_some() {
            self.mini = None;
        } else if self.mini.is_some() {
            self.place_mini();
        }
        self.redraw_island();
        if let Some(m) = self.mini.as_mut() {
            m.request(Instant::now());
        }
    }

    fn relayout(&mut self) {
        self.h24_windows = config::windows_uses_24h();
        if self.island.is_some() {
            self.island = None;
            self.create_island();
        }
        if self.mini.is_some() {
            self.mini = None;
            self.create_mini();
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
            press: None,
            drag: None,
            settle: (Spring::new(0.0), Spring::new(0.0)),
            settle_t: None,
            origin: (0, 0),
            fs_hidden: false,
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
        let (w, h) = ((mini::W * scale).round() as i32, (mini::H * scale).round() as i32);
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
        self.mini = Surface::new(SURFACE_CLASS, w!("RustTM Mini Monitor"), (x, y), vec2(mini::W, mini::H), scale);
        self.mini_fs_hidden = false;
        if let Some(s) = self.mini.as_mut() {
            s.min_gap = self.pacer.period.mul_f32(0.9);
            s.show();
        }
    }

    fn place_mini(&mut self) {
        let (x, y, scale) = self.mini_place();
        let same_scale = self.mini.as_ref().is_some_and(|m| (m.scale - scale).abs() < 0.01);
        if !same_scale {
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
        let p = iw.place.point(area(wa), scale);
        let p = (p.0 as f32 + iw.settle.0.value, p.1 as f32 + iw.settle.1.value);
        let ideal = (p.0 - m - fx * (wpx as f32 - 2.0 * m), p.1 - m - fy * (hpx as f32 - 2.0 * m));
        let ox = (ideal.0.round() as i32).clamp(mr.left.min(mr.right - wpx), (mr.right - wpx).max(mr.left));
        let oy = (ideal.1.round() as i32).clamp(mr.top.min(mr.bottom - hpx), (mr.bottom - hpx).max(mr.top));
        let anchor = pos2((p.0 - ox as f32) / scale, (p.1 - oy as f32) / scale);
        let wa_win = Rect::from_min_max(
            pos2((wa.left - ox) as f32 / scale, (wa.top - oy) as f32 / scale),
            pos2((wa.right - ox) as f32 / scale, (wa.bottom - oy) as f32 / scale),
        );
        let bounds = wa_win.intersect(Rect::from_min_size(Pos2::ZERO, iw.win)).shrink(island::MARGIN);
        let vertical = self.cfg.island_vertical && iw.place.side();
        let screen_h = (wa.bottom - wa.top) as f32 / scale - 2.0 * island::MARGIN;
        ((ox, oy), (wpx, hpx), anchor, vec2(fx, fy), bounds, vertical, screen_h)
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
        self.update_art();
        let dock = self.dock_items();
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
        if !iw.s.cjk
            && let Some(t) = &track
            && (text::needs_cjk(&t.title) || text::needs_cjk(&t.artist))
        {
            iw.s.ctx.set_fonts(fonts::definitions(true));
            iw.s.cjk = true;
        }
        let lyr = track.as_ref().filter(|t| t.key == lyrics.key && !t.ad).map(|_| &lyrics.state);
        let lyr = lyr.filter(|l| !matches!(l, LyricsState::Idle));
        let art = iw.art.as_ref().map(|(_, _, t)| [t[0].id(), t[1].id(), t[2].id(), t[3].id()]);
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
            screen_h,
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
        if out.animating || iw.drag.is_some() || settling || again {
            let next = self.pacer.next_vblank(now) + Duration::from_micros(300);
            iw.s.request(next);
        } else if let Some(wk) = out.wake {
            iw.s.request(now + Duration::from_secs_f64(wk.max(0.0)));
        }
        if out.expanded || iw.hover {
            iw.next_poll.get_or_insert(now + Duration::from_millis(50));
        }
        iw.out = out;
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
            }
        }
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
            let to = place.point(wa, scale);
            iw.settle.0.snap(from.0 - to.0 as f32);
            iw.settle.1.snap(from.1 - to.1 as f32);
            iw.settle.0.target = 0.0;
            iw.settle.1.target = 0.0;
        }
        iw.s.request(Instant::now());
    }

    fn reset_island_position(&mut self) {
        self.cfg.reset_island_position();
        self.cfg.save();
        if self.island.is_some() {
            self.island = None;
            self.create_island();
        }
    }

    fn paint_mini(&mut self, at: Instant) -> Vec<Op> {
        let mut ops = Vec::new();
        let Some(s) = self.mini.as_mut() else { return ops };
        if !s.shown {
            return ops;
        }
        let stats = self.shared.stats.lock().map(|g| g.clone()).unwrap_or_default();
        let ui_state = &mut self.mini_ui;
        let actions = s.paint(at, |ui| mini::ui(ui, ui_state, &mini::View { stats: &stats })).unwrap_or_default();
        if look::fading() {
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
                    self.mini = None;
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
        if let Some(m) = &self.mini {
            add(m.due.filter(|_| m.drag.is_none()));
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
        if self.mini.as_ref().is_some_and(|m| m.due.is_some_and(|d| d <= now + slack) && m.drag.is_none()) {
            return self.paint_mini(at);
        }
        Vec::new()
    }

    // ---------------- events ----------------

    fn on_stats(&mut self) {
        self.check_theme_file();
        let stats = self.shared.stats.lock().map(|g| g.clone()).unwrap_or_default();
        let fs_pid = crate::sys::gamewin::fullscreen_foreground();
        let fs = fs_pid.is_some();
        let game = self.cfg.stay_over_games && fs_pid.is_some_and(|pid| self.track_game(pid, stats.gpu));
        if !fs {
            self.game = None;
        }
        // Over a game being played (pointer hidden): let every click go through to the game.
        let pass = game && !crate::sys::gamewin::cursor_visible();
        // Island: hide over fullscreen videos / presentations (option); stay over games.
        let hide_island = fs && !game && self.cfg.island_hide_fullscreen;
        if let Some(iw) = self.island.as_mut() {
            if hide_island && iw.s.shown {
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
        let hide_mini = fs && !game && self.cfg.mini_hide_fullscreen;
        if let Some(s) = self.mini.as_mut() {
            if hide_mini && s.shown {
                s.hide();
                self.mini_fs_hidden = true;
            } else if !hide_mini && self.mini_fs_hidden {
                self.mini_fs_hidden = false;
                s.show();
            }
            s.set_click_through(pass);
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
        if self.topmost_at.elapsed() >= Duration::from_secs(5) {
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

    /// Session locked / unlocked, display asleep, resume …: back to the slim island.
    fn collapse_island(&mut self) {
        if let Some(iw) = self.island.as_mut() {
            iw.ui.collapse_now();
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
        }
        self.cfg.save();
        self.apply_config();
        Vec::new()
    }

    fn island_msg(&mut self, msg: u32, x: i32, y: i32) -> Vec<Op> {
        let Some(iw) = self.island.as_mut() else { return Vec::new() };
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
    }
}

/// How long a still press on the island takes to become a drag.
fn hold_time(iw: &IslandWin) -> Duration {
    Duration::from_millis(if iw.out.expanded { 320 } else { 160 })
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

fn add(menu: HMENU, id: usize, text: &str, checked: bool) {
    let flags = MF_STRING | if checked { MF_CHECKED } else { MENU_ITEM_FLAGS(0) };
    let t = windows::core::HSTRING::from(text);
    unsafe {
        let _ = AppendMenuW(menu, flags, id, &t);
    }
}

fn separator(menu: HMENU) {
    unsafe {
        let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
    }
}

fn track(menu: HMENU, host: HWND) -> usize {
    let mut p = POINT::default();
    unsafe {
        let _ = GetCursorPos(&mut p);
        let _ = SetForegroundWindow(host);
        let cmd = TrackPopupMenu(menu, TPM_RETURNCMD | TPM_RIGHTBUTTON | TPM_NONOTIFY, p.x, p.y, None, host, None);
        let _ = PostMessageW(Some(host), WM_NULL, WPARAM(0), LPARAM(0));
        let _ = DestroyMenu(menu);
        cmd.0.max(0) as usize
    }
}

/// Time stamp of the main app's settings.toml (theme changes).
fn settings_mtime() -> Option<std::time::SystemTime> {
    std::fs::metadata(crate::settings::path()?).ok()?.modified().ok()
}

fn open_settings() {
    launch::allow_foreground();
    if let Ok(exe) = std::env::current_exe() {
        let _ = std::process::Command::new(exe).args(["--page", "settings"]).spawn();
    }
}

fn run_ops(ops: Vec<Op>) {
    for op in ops {
        match op {
            Op::Quit => {
                with_app(|a| a.shutdown());
                unsafe { PostQuitMessage(0) };
            }
            Op::TrayMenu => {
                let Some((host, island, mini)) = with_app(|a| (a.host, a.cfg.island, a.cfg.mini)) else { continue };
                let Ok(menu) = (unsafe { CreatePopupMenu() }) else { continue };
                add(menu, ID_OPEN, "Open RustTM", false);
                unsafe {
                    let _ = SetMenuDefaultItem(menu, ID_OPEN as u32, 0);
                }
                separator(menu);
                add(menu, ID_ISLAND, "Dynamic Island", island);
                add(menu, ID_RESET, "Reset island position", false);
                add(menu, ID_MINI, "Mini monitor", mini);
                separator(menu);
                add(menu, ID_STARTUP, "Start with Windows", config::start_with_windows());
                add(menu, ID_EXIT, "Exit background", false);
                let cmd = track(menu, host);
                let ops = match cmd {
                    ID_OPEN => {
                        launch::open_rusttm();
                        Vec::new()
                    }
                    ID_ISLAND => with_app(|a| a.command(Cmd::ToggleIsland)).unwrap_or_default(),
                    ID_RESET => with_app(|a| a.command(Cmd::ResetIsland)).unwrap_or_default(),
                    ID_MINI => with_app(|a| a.command(Cmd::ToggleMini)).unwrap_or_default(),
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
                let Some(host) = with_app(|a| a.host) else { continue };
                let Ok(menu) = (unsafe { CreatePopupMenu() }) else { continue };
                add(menu, ID_ADD_APP, "Add an app…", false);
                add(menu, ID_RESET, "Reset position (top centre)", false);
                add(menu, ID_SETTINGS, "Island settings…", false);
                separator(menu);
                add(menu, ID_ISLAND, "Hide the Dynamic Island", false);
                let cmd = track(menu, host);
                let ops = match cmd {
                    ID_ADD_APP => {
                        with_app(|a| a.add_shortcut());
                        Vec::new()
                    }
                    ID_RESET => with_app(|a| a.command(Cmd::ResetIsland)).unwrap_or_default(),
                    ID_SETTINGS => {
                        open_settings();
                        Vec::new()
                    }
                    ID_ISLAND => with_app(|a| a.command(Cmd::HideIsland)).unwrap_or_default(),
                    _ => Vec::new(),
                };
                with_app(|a| a.collapse_island());
                run_ops(ops);
            }
            Op::TileMenu(i) => {
                let Some((host, name)) = with_app(|a| (a.host, a.cfg.shortcuts.get(i).map(|s| s.name.clone()))) else { continue };
                let Some(name) = name else { continue };
                let Ok(menu) = (unsafe { CreatePopupMenu() }) else { continue };
                add(menu, ID_TILE_OPEN, &format!("Open {name}"), false);
                add(menu, ID_TILE_REMOVE, "Remove from the island", false);
                separator(menu);
                add(menu, ID_ADD_APP, "Add an app…", false);
                add(menu, ID_SETTINGS, "Island settings…", false);
                let cmd = track(menu, host);
                match cmd {
                    ID_TILE_OPEN => {
                        with_app(|a| {
                            if let Some(sc) = a.cfg.shortcuts.get(i) {
                                apps::launch(&sc.target, &a.cfg.claude_target);
                            }
                        });
                    }
                    ID_TILE_REMOVE => {
                        with_app(|a| a.remove_shortcut(i));
                    }
                    ID_ADD_APP => {
                        with_app(|a| a.add_shortcut());
                    }
                    ID_SETTINGS => open_settings(),
                    _ => {}
                }
                with_app(|a| a.collapse_island());
            }
            Op::MiniMenu => {
                let Some((host, corner, island)) = with_app(|a| (a.host, a.cfg.mini_corner, a.cfg.island)) else {
                    continue;
                };
                let Ok(menu) = (unsafe { CreatePopupMenu() }) else { continue };
                add(menu, ID_OPEN, "Open RustTM", false);
                separator(menu);
                let corners = [MiniCorner::TopLeft, MiniCorner::TopRight, MiniCorner::BottomLeft, MiniCorner::BottomRight];
                for (i, c) in corners.iter().enumerate() {
                    add(menu, ID_CORNER + i, c.label(), *c == corner);
                }
                if corner == MiniCorner::Custom {
                    unsafe {
                        let t = windows::core::HSTRING::from("Custom position (drag to move)");
                        let _ = AppendMenuW(menu, MF_STRING | MF_GRAYED | MF_CHECKED, 0, &t);
                    }
                }
                separator(menu);
                add(menu, ID_ISLAND, "Dynamic Island", island);
                add(menu, ID_HIDE_MINI, "Hide mini monitor", false);
                let cmd = track(menu, host);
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
        m if m != 0 && m == taskbar => {
            with_app(|a| {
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
        WM_MOUSEMOVE | WM_LBUTTONDOWN | WM_LBUTTONUP | WM_RBUTTONDOWN | WM_RBUTTONUP | WM_MOUSELEAVE
        | WM_CAPTURECHANGED => {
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
    TASKBAR_CREATED.store(unsafe { RegisterWindowMessageW(w!("TaskbarCreated")) }, Ordering::Relaxed);
    unsafe {
        // RustTM may run elevated while we don't (or the other way round): let its commands in.
        let _ = ChangeWindowMessageFilterEx(host, cmd_msg, MSGFLT_ALLOW, None);
        let _ = ChangeWindowMessageFilterEx(host, TASKBAR_CREATED.load(Ordering::Relaxed), MSGFLT_ALLOW, None);
        // Lock / unlock notifications (NOTIFY_FOR_THIS_SESSION).
        let _ = WTSRegisterSessionNotification(host, 0);
    }

    let cfg = Config::load();
    let shared = Arc::new(Shared::default());
    let city = Arc::new(Mutex::new(cfg.city.clone()));
    let h = host.0 as isize;
    stats::spawn(shared.clone(), move || post(h, WM_APP_STATS));
    let lyrics_tx = lyrics::spawn(shared.clone(), move || post(h, WM_APP_MEDIA));
    let media_tx = media::spawn(shared.clone(), move || post(h, WM_APP_MEDIA), lyrics_tx);
    let weather_tx = weather::spawn(shared.clone(), city.clone(), move || post(h, WM_APP_MEDIA));
    let icons: IconCache = Arc::default();
    let icon_tx = spawn_icon_worker(icons.clone(), move || post(h, WM_APP_ICONS));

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
        tray_icon: load_icon(host, true),
        tray_added: false,
        last_island_key: u64::MAX,
        tip_at: Instant::now(),
        topmost_at: Instant::now(),
        game: None,
        theme_mtime: None,
        theme_at: Instant::now(),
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
