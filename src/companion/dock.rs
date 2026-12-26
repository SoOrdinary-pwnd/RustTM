//! The glass dock: a bar with the pinned and running apps that takes the place of Windows'
//! taskbar. This file owns its windows and does what its buttons ask for; the picture is in
//! `dock_ui.rs`, hiding the taskbar in `sys/taskbar.rs`, the animation in `genie.rs`.
//!
//! Open windows are followed through Windows' own notifications (`RegisterShellHookWindow`),
//! so nothing is polled quickly while the dock just sits there.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::atomic::{AtomicIsize, Ordering};
use std::sync::mpsc::Sender;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use egui::{PointerButton, TextureHandle, TextureOptions, vec2};
use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::HMONITOR;
use windows::Win32::System::Power::{GetSystemPowerStatus, SYSTEM_POWER_STATUS};
use windows::Win32::UI::Accessibility::{HWINEVENTHOOK, SetWinEventHook, UnhookWinEvent};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    INPUT, INPUT_0, INPUT_KEYBOARD, KEYBD_EVENT_FLAGS, KEYBDINPUT, KEYEVENTF_KEYUP, SendInput, VIRTUAL_KEY, VK_LWIN,
};
use windows::Win32::UI::Shell::{ABE_BOTTOM, ABM_NEW, ABM_QUERYPOS, ABM_REMOVE, ABM_SETPOS, APPBARDATA, SHAppBarMessage};
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{PCWSTR, w};

use super::config::{self, Config, DockCfg, MAX_PINS, Shortcut};
use super::drop::{self, Landing};
use super::dock_ui::{self, Battery, DockUi, Hit, Icon, Item, ListHit, ListUi, ListView, Row};
use super::genie::{self, Genie};
use super::lang::{self, Lang};
use super::preview::{self, Preview};
use super::preview_ui;
use super::glass::Glass;
use super::hub::{Net, TaskRow};
use super::start::{self, StartData};
use super::start_ui::{self, StartUi, Tile};
use super::state::{Clock, fmt_gb, track_key};
use super::surface::{Surface, monitor_info, monitor_scale};
use super::tasks::{self, TaskCmd};
use super::wins::{self, Known, Win};
use super::{apps, index, link};
use crate::sys::taskbar;
use crate::sys::winkey::{self, WinKey};

pub type Icons = Arc<Mutex<HashMap<String, Option<Arc<(usize, usize, Vec<u8>)>>>>>;

/// What the host has to do for a click.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Ask {
    /// Open the island's search / quick controls / calendar.
    Search,
    Controls,
    Calendar,
    /// The list has opened: it needs the keyboard.
    FocusList,
    /// Right-click on an app in the Start menu.
    StartItem(u64),
    /// Start what is in [`Dock::take_admin`] as administrator.
    Admin,
    Power(super::island::PowerAction),
    /// Look for what was typed in Start everywhere.
    StartSearch,
    /// Put what is in [`Dock::take_new`] into the dock.
    Pin,
    /// Choose a file for the dock.
    Browse,
    /// The Windows key.
    WinKey,
    /// Right-click menu of a button (or of the dock itself).
    Menu(Option<Hit>),
}

struct List {
    s: Surface,
    glass: Option<Glass>,
    ui: ListUi,
    from: Hit,
    /// All apps, to choose some for the dock.
    adding: bool,
    seen: (usize, usize),
    /// The app whose windows these are, or `None` for the background apps.
    app: Option<String>,
    name: String,
    query: String,
    selected: usize,
    shown: bool,
    typing: bool,
    rows: Vec<Row>,
    tasks: Arc<Mutex<Vec<TaskRow>>>,
    /// Ends its worker when dropped.
    tasks_tx: Option<Sender<TaskCmd>>,
    tray: Option<Vec<(String, String)>>,
    tex: HashMap<String, TextureHandle>,
}

struct StartWin {
    s: Surface,
    glass: Option<Glass>,
    ui: StartUi,
    query: String,
    selected: usize,
    shown: bool,
    typing: bool,
    /// Apps behind the tiles' ids.
    apps: HashMap<u64, Shortcut>,
    pins: Vec<Tile>,
    recent: Vec<Tile>,
    all: Vec<Tile>,
    tex: HashMap<u64, TextureHandle>,
    picture: Option<TextureHandle>,
    hover: Option<start_ui::Hit>,
}

pub struct Dock {
    /// Take the files dragged onto the dock (closed before the windows are).
    landings: Vec<Landing>,
    /// Something is dragged over the dock: before which pin it would land.
    drag: Option<usize>,
    /// To be pinned (or, from the list, taken off again), and where.
    new: Vec<(Shortcut, Option<usize>)>,
    /// A file or folder was opened by this icon: the next window is its.
    document: Option<u64>,
    /// New windows whose place is covered already.
    announced: HashSet<isize>,
    start: Option<StartWin>,
    start_data: Arc<Mutex<StartData>>,
    /// Something was opened whose window can't be told beforehand (from Start, settings …).
    started: Option<Instant>,
    ask: Option<Ask>,
    /// To be started as administrator.
    admin: Option<String>,
    host: HWND,
    pub s: Surface,
    glass: Option<Glass>,
    ui: DockUi,
    out: dock_ui::Out,
    mon: HMONITOR,
    screen: RECT,
    cfg: DockCfg,
    list: Option<List>,
    known: Known,
    wins: Vec<Win>,
    front: isize,
    urgent: HashSet<isize>,
    /// Where each pinned shortcut leads.
    resolved: HashMap<String, Option<(PathBuf, String)>>,
    names: HashMap<String, String>,
    tex: HashMap<String, (TextureHandle, TextureHandle)>,
    /// Apps on their way up: when they were started.
    launching: HashMap<u64, Instant>,
    /// Apps whose window still has to come (that can take much longer than the icon bounces).
    expected: HashMap<u64, Instant>,
    /// Tells of every window that shows up, while one is expected.
    appears: Option<Appears>,
    /// Those that were there before, or were dealt with.
    seen: std::collections::HashSet<isize>,
    genie: Option<Genie>,
    warm: Option<Instant>,
    /// Where the pointer was, and when to look again.
    pointer: (i32, i32),
    /// The window whose close button is pointed at, and when its picture was taken.
    hover: Option<(isize, Instant)>,
    look_at: Instant,
    start_at: Instant,
    keeper: Option<taskbar::Keeper>,
    guard: Option<std::process::Child>,
    sensor: HWND,
    appbar: bool,
    refresh_at: Option<Instant>,
    poll_at: Option<Instant>,
    /// When to look for a permission prompt again.
    uac_at: Instant,
    /// Auto-hide: stays out at least until then.
    out_until: Option<Instant>,
    fullscreen: bool,
    /// Windows' taskbar is shown for a moment, until then.
    peek: Option<Instant>,
    pub leaving: bool,
    presses: Option<Presses>,
    win_key: Option<WinKey>,
    /// Icons were shown that nothing needs any more.
    pub prune: bool,
    battery: Option<Battery>,
    net: Net,
    lang: Option<Lang>,
    /// The language was just switched: look often until then.
    lang_until: Option<Instant>,
    lang_at: Instant,
    /// Volume set with the wheel, to show for a moment; when it was last turned.
    volume: Option<(u8, bool)>,
    turned: Option<Instant>,
    /// Turns of the wheel too small to count yet.
    wheel: f32,
    preview: Option<Preview>,
    /// The app the pointer is on, and since when.
    on_app: Option<(u64, Instant)>,
    preview_at: Option<Instant>,
    /// A menu is open.
    quiet: bool,
    class: PCWSTR,
    topmost_at: Instant,
}

pub const WM_APPBAR: u32 = WM_APP + 20;
/// A mouse button went down in the window in `wParam`.
pub const WM_PRESS: u32 = WM_APP + 21;
pub const WM_APPEARED: u32 = WM_APP + 22;
/// Files over the dock: see [`super::drop`].
pub const WM_DRAG: u32 = WM_APP + 23;
/// The Windows key was tapped.
pub const WM_WINKEY: u32 = WM_APP + 24;

/// How long the volume stays above the quick controls.
const VOLUME_SHOWN: Duration = Duration::from_millis(1400);

fn battery() -> Option<Battery> {
    let mut s = SYSTEM_POWER_STATUS::default();
    unsafe { GetSystemPowerStatus(&mut s) }.ok()?;
    // 128 = no battery, 255 = unknown
    (s.BatteryFlag & 128 == 0 && s.BatteryFlag != 255 && s.BatteryLifePercent <= 100)
        .then_some(Battery { percent: s.BatteryLifePercent, charging: s.ACLineStatus == 1 })
}

/// Press Win, or Win + a key. `host` is our hidden window.
pub fn win_key(host: HWND, with: Option<u16>) {
    // Windows drops our keys while an administrator's window is in front: step in front of it
    // for a moment (the click on the dock gives us the right to).
    if wins::above_us(wins::foreground()) {
        unsafe {
            let _ = SetForegroundWindow(host);
        }
    }
    let key = |vk: u16, up: bool| INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT { wVk: VIRTUAL_KEY(vk), dwExtraInfo: crate::sys::winkey::OURS, dwFlags: if up { KEYEVENTF_KEYUP } else { KEYBD_EVENT_FLAGS(0) }, ..Default::default() },
        },
    };
    let mut v = vec![key(VK_LWIN.0, false)];
    if let Some(k) = with {
        v.extend([key(k, false), key(k, true)]);
    }
    v.push(key(VK_LWIN.0, true));
    unsafe {
        SendInput(&v, std::mem::size_of::<INPUT>() as i32);
    }
}

fn data(host: HWND) -> APPBARDATA {
    APPBARDATA { cbSize: std::mem::size_of::<APPBARDATA>() as u32, hWnd: host, uCallbackMessage: WM_APPBAR, ..Default::default() }
}

fn same(a: &RECT, b: &RECT) -> bool {
    (a.left, a.top, a.right, a.bottom) == (b.left, b.top, b.right, b.bottom)
}

impl Dock {
    pub fn new(host: HWND, class: PCWSTR, mon: HMONITOR, cfg: &DockCfg) -> Option<Self> {
        // The guard first: from here on, whatever happens to us, the taskbar comes back.
        let guard = taskbar::start_guard()?;
        let (screen, _) = monitor_info(mon);
        let scale = monitor_scale(mon);
        let size = f32::from(cfg.size.clamp(config::DOCK_MIN, config::DOCK_MAX));
        let pts = vec2((screen.right - screen.left) as f32 / scale, dock_ui::window_h(size));
        let top = screen.bottom - (pts.y * scale).round() as i32;
        let Some(s) = Surface::new(class, w!("RustTM Dock"), (screen.left, top), pts, scale) else {
            let mut guard = guard;
            let _ = guard.kill();
            return None;
        };
        let glass = Glass::new(class);
        let genie = (cfg.genie && genie::wanted()).then(|| Genie::new(class, screen, glass.as_ref().map_or(s.hwnd, |g| g.hwnd())));
        // A strip nobody can see at the very edge: touching it brings a hidden dock back.
        let sensor = unsafe {
            CreateWindowExW(
                WS_EX_LAYERED | WS_EX_TOOLWINDOW | WS_EX_TOPMOST | WS_EX_NOACTIVATE,
                class,
                w!("RustTM Dock Edge"),
                WS_POPUP,
                screen.left,
                screen.bottom - 2,
                screen.right - screen.left,
                2,
                None,
                None,
                windows::Win32::System::LibraryLoader::GetModuleHandleW(None).ok().map(Into::into),
                None,
            )
        }
        .unwrap_or_default();
        unsafe {
            let _ = SetLayeredWindowAttributes(sensor, COLORREF(0), 1, LWA_ALPHA);
            let _ = RegisterShellHookWindow(host);
        }
        let landings = [s.hwnd, sensor].into_iter().filter_map(|w| Landing::new(w, host, WM_DRAG)).collect();
        let mut d = Self {
            landings,
            drag: None,
            new: Vec::new(),
            document: None,
            announced: HashSet::new(),
            start: None,
            start_data: Arc::default(),
            started: None,
            ask: None,
            admin: None,
            host,
            s,
            glass,
            ui: DockUi::default(),
            out: dock_ui::Out::default(),
            mon,
            screen,
            cfg: cfg.clone(),
            list: None,
            known: Known::default(),
            wins: Vec::new(),
            front: wins::foreground(),
            urgent: HashSet::new(),
            resolved: HashMap::new(),
            names: HashMap::new(),
            tex: HashMap::new(),
            launching: HashMap::new(),
            expected: HashMap::new(),
            appears: None,
            seen: Default::default(),
            genie,
            warm: None,
            pointer: (0, 0),
            hover: None,
            look_at: Instant::now(),
            start_at: Instant::now() - Duration::from_secs(5),
            keeper: None,
            guard: Some(guard),
            sensor,
            appbar: false,
            refresh_at: None,
            poll_at: None,
            uac_at: Instant::now(),
            out_until: Some(Instant::now() + Duration::from_secs(2)),
            fullscreen: false,
            peek: None,
            leaving: false,
            presses: None,
            win_key: None,
            prune: false,
            battery: battery(),
            net: link::now(),
            lang: lang::now(None),
            lang_until: None,
            lang_at: Instant::now(),
            volume: None,
            turned: None,
            wheel: 0.0,
            preview: None,
            on_app: None,
            preview_at: None,
            quiet: false,
            class,
            topmost_at: Instant::now(),
        };
        if taskbar::hide().is_err() {
            return None;
        }
        d.keeper = taskbar::Keeper::start();
        d.presses = d.genie.as_ref().and_then(|_| Presses::start(host));
        d.reserve();
        d.refresh();
        d.s.show();
        d.edge();
        d.listen();
        Some(d)
    }

    /// Does the dock have to be built anew for these settings (or this screen)?
    pub fn outdated(&self, cfg: &DockCfg, mon: HMONITOR) -> bool {
        let (screen, _) = monitor_info(mon);
        mon != self.mon
            || !same(&screen, &self.screen)
            || (monitor_scale(mon) - self.s.scale).abs() > 0.01
            || cfg.size != self.cfg.size
            || cfg.genie != self.cfg.genie
    }

    pub fn configure(&mut self, cfg: &DockCfg) {
        let bar = cfg.auto_hide != self.cfg.auto_hide;
        self.cfg = cfg.clone();
        if bar {
            self.reserve();
            self.edge();
            self.out_until = Some(Instant::now() + Duration::from_secs(2));
        }
        self.refresh();
        self.fill_start();
        if self.list.as_ref().is_some_and(|l| l.adding) {
            self.fill_list();
        }
        self.listen();
        self.wake();
    }

    /// The Windows key is ours while the dock is there (over full-screen apps too, unless that
    /// is turned off).
    fn listen(&mut self) {
        let on = self.cfg.own_start && self.cfg.win_key && (self.cfg.win_key_full || !self.fullscreen) && !self.leaving;
        if on == self.win_key.is_some() {
            return;
        }
        let host = self.host.0 as isize;
        self.win_key = on
            .then(|| {
                WinKey::start(|| true, move || unsafe {
                    let _ = PostMessageW(Some(HWND(host as *mut _)), WM_WINKEY, WPARAM(0), LPARAM(0));
                })
            })
            .flatten();
        winkey::announce(self.host, self.win_key.is_some());
    }

    // ---------------- room on the screen ----------------

    /// Keep maximised windows above the dock (unless it hides by itself).
    fn reserve(&mut self) {
        let want = !self.cfg.auto_hide && self.peek.is_none();
        let mut a = data(self.host);
        unsafe {
            if !want {
                if std::mem::take(&mut self.appbar) {
                    SHAppBarMessage(ABM_REMOVE, &mut a);
                }
                return;
            }
            if !self.appbar {
                self.appbar = SHAppBarMessage(ABM_NEW, &mut a) != 0;
            }
            if !self.appbar {
                return;
            }
            let h = ((dock_ui::bar_h(self.size()) + 2.0 * dock_ui::GAP) * self.s.scale).round() as i32;
            a.uEdge = ABE_BOTTOM;
            a.rc = RECT { top: self.screen.bottom - h, ..self.screen };
            SHAppBarMessage(ABM_QUERYPOS, &mut a);
            a.rc.top = a.rc.bottom - h;
            SHAppBarMessage(ABM_SETPOS, &mut a);
        }
    }

    fn size(&self) -> f32 {
        f32::from(self.cfg.size.clamp(config::DOCK_MIN, config::DOCK_MAX))
    }

    /// Explorer restarted: it has forgotten everything and shows its taskbar.
    pub fn explorer_restarted(&mut self) {
        self.appbar = false;
        self.keeper = None;
        if self.peek.is_none() {
            let _ = taskbar::hide();
            self.keeper = taskbar::Keeper::start();
        }
        unsafe {
            let _ = RegisterShellHookWindow(self.host);
        }
        self.reserve();
    }

    pub fn appbar_moved(&mut self) {
        if self.appbar {
            self.reserve();
        }
    }

    /// The edge strip is only there while the dock is away.
    fn edge(&self) {
        let on = self.cfg.auto_hide && !self.s.shown && !self.fullscreen && self.peek.is_none() && !self.leaving;
        unsafe {
            let _ = ShowWindow(self.sensor, if on { SW_SHOWNOACTIVATE } else { SW_HIDE });
        }
    }

    // ---------------- apps ----------------

    fn pins(&self) -> &[Shortcut] {
        self.cfg.pins.as_deref().unwrap_or(&[])
    }

    /// Look at the open windows again.
    fn refresh(&mut self) {
        self.refresh_at = None;
        self.read_lang();
        let old = std::mem::take(&mut self.wins);
        self.wins = self.known.list();
        for w in old.iter().filter(|o| !self.wins.iter().any(|w| w.hwnd == o.hwnd)) {
            self.urgent.remove(&w.hwnd);
            // Closed, or only hidden: either way its picture is out of date.
            if let Some(g) = &self.genie {
                g.send(genie::Cmd::Forget(w.hwnd));
            }
        }
        // Hop, and come out, like for an app that wants attention.
        for w in self.wins.iter().filter(|w| wins::is_uac(&w.target) && !old.iter().any(|o| o.hwnd == w.hwnd)) {
            if w.hwnd != wins::foreground() {
                self.urgent.insert(w.hwnd);
                self.out_until = Some(Instant::now() + Duration::from_secs(3));
            }
        }
        // Up and running: its icon can stop bouncing.
        if !self.launching.is_empty() || self.waiting() {
            let news: Vec<Win> = self.wins.iter().filter(|w| !old.iter().any(|o| o.hwnd == w.hwnd)).cloned().collect();
            for w in news {
                self.launching.remove(&self.key_of(&w));
                // Our own window runs as administrator, so Windows doesn't report it to us.
                if w.key.ends_with("\\rusttm.exe") && self.waiting() && self.seen.insert(w.hwnd) {
                    self.opened(&w, Instant::now());
                }
            }
        }
        for p in self.cfg.pins.iter().flatten() {
            if self.resolved.contains_key(&p.target) {
                continue;
            }
            if p.target.to_lowercase().ends_with(".lnk") {
                self.resolved.insert(p.target.clone(), crate::sys::fileinfo::resolve_shortcut(std::path::Path::new(&p.target)));
            } else if p.target.starts_with("shell:") {
                self.resolved.insert(p.target.clone(), apps::program_of(&p.target));
            }
        }
        for w in &self.wins {
            // Says which program is asking.
            if wins::is_uac(&w.target) {
                self.names.insert(w.key.clone(), w.title.clone());
            } else if !self.names.contains_key(&w.key) {
                let n = if w.target.starts_with("shell:") { apps::item_name(&w.target).unwrap_or_else(|| w.title.clone()) } else { apps::program_name(&w.target) };
                let n = n.strip_suffix(".exe").or(n.strip_suffix(".EXE")).map_or(n.clone(), str::to_string);
                self.names.insert(w.key.clone(), n);
            }
        }
        // Everything kept per app goes when the app does.
        let (wins, pins) = (&self.wins, self.cfg.pins.as_deref().unwrap_or(&[]));
        let used = |t: &str| wins.iter().any(|w| w.target == t) || pins.iter().any(|p| p.target == t);
        self.tex.retain(|t, _| used(t));
        self.names.retain(|k, _| wins.iter().any(|w| w.key == *k));
        self.resolved.retain(|t, _| pins.iter().any(|p| p.target == *t));
        if let Some(l) = &mut self.list
            && let Some(app) = &l.app
        {
            let app = app.clone();
            l.rows = window_rows(&self.wins, &app, self.front);
            if l.rows.len() < 2 {
                self.close_list();
            } else {
                l.s.request(Instant::now());
            }
        }
        self.fill_preview();
        self.s.request(Instant::now());
    }

    /// A window that wasn't there before.
    fn opened(&mut self, w: &Win, since: Instant) {
        let mut key = self.key_of(w);
        // A Store app's window doesn't always say at once which app it is.
        if w.key.is_empty()
            && let [k] = self.expected.keys().copied().collect::<Vec<_>>()[..]
        {
            key = k;
        }
        if let Some(k) = self.document.take() {
            key = k;
        }
        self.launching.remove(&key);
        if self.expected.remove(&key).is_none() && self.started.take_if(|t| t.elapsed() < Duration::from_secs(9)).is_none() {
            return;
        }
        let Some(r) = wins::bounds(w.hwnd) else { return };
        // Games and full-screen windows are left alone.
        let full = r.left <= self.screen.left && r.top <= self.screen.top && r.right >= self.screen.right && r.bottom >= self.screen.bottom
            && !unsafe { IsZoomed(HWND(w.hwnd as *mut _)) }.as_bool();
        if full || is_game(&w.key) || wins::minimized(w.hwnd) {
            return;
        }
        let icon = self.home_of(key);
        if let Some(g) = &self.genie {
            g.send(genie::Cmd::Opened { hwnd: w.hwnd, icon, since });
        }
    }

    /// Is a window on its way that the user asked for?
    fn waiting(&self) -> bool {
        !self.expected.is_empty() || self.started.is_some()
    }

    /// From now on, hear about every window at the very moment it shows up.
    fn await_window(&mut self) {
        if self.genie.is_some() && self.appears.is_none() {
            self.seen = self.wins.iter().map(|w| w.hwnd).collect();
            self.appears = Appears::start(self.host);
        }
    }

    /// A window has just become visible, `ago` milliseconds back.
    pub fn appeared(&mut self, w: isize, ago: u32) {
        let hwnd = HWND(w as *mut _);
        if !self.waiting() || self.seen.contains(&w) {
            return;
        }
        if !wins::is_app_window(hwnd) {
            // Just made, or still covered by Windows: its place is prepared before it can be seen.
            if !self.announced.contains(&w) && wins::may_open(hwnd) && let Some(win) = self.known.look(hwnd) {
                let key = self.key_of(&win);
                let mine = if win.key.is_empty() { self.expected.keys().next().copied() } else { self.expected.contains_key(&key).then_some(key) };
                let icon = self.document.or(mine).unwrap_or(key);
                if (mine.is_some() || self.started.is_some()) && !is_game(&win.key) {
                    self.announced.insert(w);
                    if let Some(g) = &self.genie {
                        g.send(genie::Cmd::Soon { hwnd: w, icon: self.home_of(icon) });
                    }
                }
            }
            return;
        }
        let Some(r) = wins::bounds(w) else { return };
        // A splash screen comes and goes by itself: the animation is for the real window.
        if wins::is_splash(hwnd) || r.right - r.left < 120 || r.bottom - r.top < 80 {
            return;
        }
        self.seen.insert(w);
        if let Some(win) = self.known.look(hwnd) {
            let now = Instant::now();
            self.opened(&win, now.checked_sub(Duration::from_millis(ago as u64)).unwrap_or(now));
        }
        self.soon(10);
    }

    /// Where an app's windows come from and go to: its icon, the Start button, or the middle of
    /// the screen's edge.
    fn home_of(&self, key: u64) -> genie::Area {
        self.icon_area(Hit::App(key)).or_else(|| self.icon_area(Hit::Start)).unwrap_or_else(|| {
            let s = 40.0 * self.s.scale;
            [(self.screen.left + self.screen.right) as f32 / 2.0 - s / 2.0, self.screen.bottom as f32 - s, s, s]
        })
    }

    /// An animation may be wanted in a moment: have the GPU ready for it.
    fn keep_warm(&mut self) {
        if self.warm.is_none_or(|t| t.elapsed() > Duration::from_secs(5))
            && let Some(g) = &self.genie
        {
            self.warm = Some(Instant::now());
            g.send(genie::Cmd::Warm);
        }
    }

    /// Is the pointer on its way to the close button of the window in front?
    fn watch_close(&mut self) {
        let mut p = POINT::default();
        let _ = unsafe { GetCursorPos(&mut p) };
        let moved = std::mem::replace(&mut self.pointer, (p.x, p.y)) != (p.x, p.y);
        if !moved && self.hover.is_none() {
            return;
        }
        let Some((win, r)) = self.wins.iter().find(|w| w.hwnd == self.front).and_then(|w| Some((w, wins::bounds(w.hwnd)?))) else {
            self.hover = None;
            return;
        };
        let (w, h) = ((260.0 * self.s.scale) as i32, (130.0 * self.s.scale) as i32);
        let on = near_close(p, &r, self.s.scale) && !is_game(&win.key);
        let hwnd = win.hwnd;
        if on || p.x > r.right - w && p.x < r.right + w / 4 && p.y > r.top - h / 4 && p.y < r.top + h {
            self.keep_warm();
        }
        // Store apps don't tell when their X is pressed: have a picture ready while it is pointed at.
        if !on {
            self.hover = None;
        } else if self.hover.is_none_or(|(w, t)| w != hwnd || t.elapsed() > Duration::from_millis(2500)) {
            self.hover = Some((hwnd, Instant::now()));
            if let Some(g) = &self.genie {
                g.send(genie::Cmd::Shoot(hwnd));
            }
        }
    }

    /// The next new window is one the user has just asked for.
    pub fn expect_window(&mut self) {
        if let Some(g) = &self.genie {
            g.send(genie::Cmd::Warm);
            self.started = Some(Instant::now());
            self.document = None;
            self.await_window();
        }
    }

    /// A mouse button went down in this window: on its close button?
    pub fn pressed(&mut self, w: isize) {
        let mut p = POINT::default();
        let _ = unsafe { GetCursorPos(&mut p) };
        if let (Some(g), Some(win), Some(r)) = (&self.genie, self.wins.iter().find(|x| x.hwnd == w), wins::bounds(w))
            && near_close(p, &r, self.s.scale)
            && !is_game(&win.key)
        {
            g.send(genie::Cmd::Shoot(w));
        }
    }

    /// Close a window from the dock.
    pub fn close_window(&self, w: isize) {
        match &self.genie {
            Some(g) if !wins::minimized(w) && !self.wins.iter().any(|x| x.hwnd == w && is_game(&x.key)) => g.send(genie::Cmd::Close(w)),
            _ => wins::close(w),
        }
    }

    fn pin_of(&self, w: &Win) -> Option<&Shortcut> {
        self.pins().iter().find(|p| wins::matches(&p.target, self.resolved.get(&p.target).and_then(|r| r.as_ref()), &w.key))
    }

    /// The icon a window belongs to.
    fn key_of(&self, w: &Win) -> u64 {
        match self.pin_of(w) {
            Some(p) => pin_key(p),
            None => track_key("app", &w.key, ""),
        }
    }

    /// (key, name, what to open, its windows), in dock order: pins first, then the rest.
    fn groups(&self) -> Vec<(u64, String, String, Vec<isize>)> {
        let mut v: Vec<(u64, String, String, Vec<isize>)> =
            self.pins().iter().take(MAX_PINS).map(|p| (pin_key(p), p.name.clone(), p.target.clone(), Vec::new())).collect();
        for w in &self.wins {
            let k = self.key_of(w);
            match v.iter_mut().find(|g| g.0 == k) {
                Some(g) => g.3.push(w.hwnd),
                None => v.push((k, self.names.get(&w.key).cloned().unwrap_or_else(|| w.title.clone()), w.target.clone(), vec![w.hwnd])),
            }
        }
        v
    }

    fn icon(&mut self, target: &str, icons: &Icons, tx: &Sender<String>) -> Icon {
        match target {
            config::RUSTTM_TARGET => return Icon::RustTm,
            config::CLAUDE_TARGET => return Icon::Claude,
            t if apps::is_url(t) => return Icon::Web,
            t if wins::is_uac(t) => return Icon::Shield,
            _ => {}
        }
        if let Some((a, b)) = self.tex.get(target) {
            return Icon::Image(a.id(), b.id());
        }
        let Ok(mut c) = icons.lock() else { return Icon::Generic };
        match c.get(target) {
            Some(Some(img)) => {
                let (w, h, rgba) = &**img;
                let tex = |pt: f32| {
                    let px = (pt * self.s.scale).round().max(8.0) as usize;
                    self.s.ctx.load_texture("dock-app", super::host::to_image(*w, *h, rgba, px), TextureOptions::LINEAR)
                };
                let size = f32::from(self.cfg.size.clamp(config::DOCK_MIN, config::DOCK_MAX));
                let pair = (tex(size), tex(size * (1.0 + dock_ui::GROW)));
                let ids = (pair.0.id(), pair.1.id());
                self.tex.insert(target.to_string(), pair);
                Icon::Image(ids.0, ids.1)
            }
            Some(None) => Icon::Generic,
            None => {
                c.insert(target.to_string(), None);
                let _ = tx.send(target.to_string());
                Icon::Generic
            }
        }
    }

    /// Icons the dock still needs (the island throws away what nobody uses).
    pub fn uses(&self, target: &str) -> bool {
        self.wins.iter().any(|w| w.target == target) || self.pins().iter().any(|p| p.target == target)
    }

    // ---------------- frames ----------------

    pub fn due(&self) -> Option<Instant> {
        let list = self.list.as_ref().and_then(|l| l.s.due);
        let start = self.start.as_ref().and_then(|l| l.s.due);
        let gone = (self.leaving && !self.s.shown).then(Instant::now);
        let look = (self.genie.is_some() && !self.fullscreen && !self.leaving).then_some(self.look_at);
        let uac = (!self.fullscreen && !self.leaving).then_some(self.uac_at);
        let preview = self.preview.as_ref().and_then(|p| p.s.due);
        let shown = self.turned.map(|t| t + VOLUME_SHOWN);
        [self.s.due, preview, self.preview_at, self.lang_until.map(|_| self.lang_at), shown, list, start, look, uac, self.refresh_at, self.poll_at, self.out_until, gone].into_iter().flatten().min()
    }

    fn visible(&self) -> bool {
        !self.fullscreen
            && self.peek.is_none()
            && !self.leaving
            && (!self.cfg.auto_hide || self.drag.is_some() || self.out.over || self.list.is_some() || self.start.is_some() || self.out_until.is_some())
    }

    /// Draw again; comes back first when it was hidden and shouldn't be any more.
    fn wake(&mut self) {
        if self.visible() && !self.s.shown {
            self.s.show();
            self.edge();
        }
        self.s.request(Instant::now());
    }

    /// Do whatever is due. `true` in `.1` = the dock has left the screen for good.
    pub fn tick(&mut self, at: Instant, mut next: impl FnMut() -> Instant, cfg: &Config, h24: bool, clock: Clock, icons: &Icons, tx: &Sender<String>) -> (Vec<Ask>, bool) {
        let now = Instant::now();
        let soon = now + Duration::from_micros(500);
        let mut asks = Vec::new();
        if self.refresh_at.is_some_and(|t| t <= soon) {
            self.refresh();
        }
        if self.uac_at <= soon {
            self.uac_at = now + Duration::from_secs(1);
            let mut asking = wins::uac_prompts();
            let mut known: Vec<isize> = self.wins.iter().filter(|w| wins::is_uac(&w.target)).map(|w| w.hwnd).collect();
            asking.sort_unstable();
            known.sort_unstable();
            if asking != known {
                self.refresh();
                self.wake();
            }
        }
        if self.look_at <= soon {
            self.look_at = now + Duration::from_millis(200);
            if self.genie.is_some() && !self.fullscreen {
                self.watch_close();
            }
            self.expected.retain(|_, t| t.elapsed() < Duration::from_secs(40));
            self.started.take_if(|t| t.elapsed() > Duration::from_secs(9));
            if self.waiting() {
                self.keep_warm();
            } else if self.appears.take().is_some() {
                self.seen.clear();
                self.announced.clear();
            }
        }
        if self.out_until.is_some_and(|t| t <= soon) {
            // Still at the edge that called it: stay.
            let mut p = POINT::default();
            let _ = unsafe { GetCursorPos(&mut p) };
            let at_edge = self.cfg.auto_hide && p.y >= self.screen.bottom - 3 && p.x >= self.screen.left && p.x < self.screen.right;
            // A permission prompt keeps it out until it is answered.
            let asked = self.cfg.auto_hide && self.wins.iter().any(|w| wins::is_uac(&w.target));
            self.out_until = ((at_edge || asked) && !self.fullscreen && self.peek.is_none()).then(|| now + Duration::from_millis(250));
            self.s.request(now);
        }
        if self.poll_at.is_some_and(|t| t <= soon) {
            self.poll_at = None;
            // A missed mouse-leave (menus, screenshots, the lock screen …).
            if self.out.over {
                let mut p = POINT::default();
                unsafe {
                    let _ = GetCursorPos(&mut p);
                    if WindowFromPoint(p) == self.s.hwnd {
                        self.poll_at = Some(now + Duration::from_millis(120));
                    } else {
                        self.s.mouse_leave();
                    }
                }
            }
        }
        if self.turned.is_some_and(|t| t + VOLUME_SHOWN <= soon) {
            (self.turned, self.volume) = (None, None);
            self.s.request(now);
        }
        if let Some(end) = self.lang_until
            && self.lang_at <= soon
        {
            self.lang_at = now + Duration::from_millis(100);
            if now >= end {
                self.lang_until = None;
            }
            self.read_lang();
        }
        if self.s.due.is_some_and(|d| d <= soon) {
            self.paint(at, &mut next, cfg, h24, clock, icons, tx, &mut asks);
        }
        if self.preview_at.is_some_and(|t| t <= soon) {
            self.follow_preview();
        }
        if self.preview.as_ref().is_some_and(|p| p.s.due.is_some_and(|d| d <= soon)) {
            self.paint_preview(at, &mut next, icons, tx);
        }
        if self.list.as_ref().is_some_and(|l| l.s.due.is_some_and(|d| d <= soon)) {
            self.paint_list(at, &mut next, icons, tx);
            asks.extend(self.ask.take());
        }
        if self.start.as_ref().is_some_and(|l| l.s.due.is_some_and(|d| d <= soon)) {
            self.paint_start(at, &mut next, icons, tx, &mut asks);
        }
        (asks, self.leaving && (self.out.hidden || !self.s.shown) && self.list.is_none() && self.start.is_none())
    }

    #[allow(clippy::too_many_arguments)]
    fn paint(&mut self, at: Instant, next: &mut impl FnMut() -> Instant, cfg: &Config, h24: bool, clock: Clock, icons: &Icons, tx: &Sender<String>, asks: &mut Vec<Ask>) {
        let was = self.launching.len();
        self.launching.retain(|_, t| t.elapsed() < Duration::from_secs(9));
        let stopped = was != self.launching.len();
        let mut items = Vec::new();
        for (key, name, target, w) in self.groups() {
            items.push(Item {
                key,
                name,
                icon: self.icon(&target, icons, tx),
                windows: w.len(),
                active: w.contains(&self.front),
                urgent: w.iter().any(|h| self.urgent.contains(h)),
                launching: self.launching.contains_key(&key),
            });
        }
        let c = &self.cfg;
        let v = dock_ui::View {
            items: &items,
            clock,
            h24,
            month_first: cfg.month_first,
            start: c.start,
            search: c.search,
            background: c.background,
            status: c.status,
            time: c.time,
            date: c.date,
            desktop: c.desktop,
            add: c.add && self.cfg.pins.as_ref().is_none_or(|p| p.len() < MAX_PINS),
            drop: self.drag,
            battery: self.battery,
            net: self.net,
            lang: self.lang.as_ref().filter(|_| c.language).map(|l| (l.short.as_str(), l.name.as_str())),
            volume: self.volume,
            previews: c.previews,
            size: self.size(),
            magnify: c.magnify,
            blurred: self.glass.is_some(),
            shown: self.visible(),
            open: match &self.start {
                Some(s) if s.shown => Some(Hit::Start),
                _ => self.list.as_ref().filter(|l| l.shown).map(|l| l.from),
            },
        };
        let ui = &mut self.ui;
        let over = self.out.over;
        let Some(out) = self.s.paint(at, |u| dock_ui::ui(u, ui, &v)) else { return };
        let k = self.s.scale;
        let size = self.s.size;
        if let Some(g) = &mut self.glass {
            // A hair smaller than the painted glass, so its edge never peeks out.
            let r = out.bar.shrink(0.75);
            let o = if out.hidden { 0.0 } else { 1.0 };
            g.set(self.s.hwnd, (self.s.pos.0, self.s.pos.1, size.0, size.1), [r.min.x * k, r.min.y * k, r.width() * k, r.height() * k], (out.radius - 0.75) * k, o);
        }
        if out.animating || stopped {
            self.s.request(next());
        } else if let Some(w) = out.wake.filter(|_| !out.hidden) {
            self.s.request(super::surface::after(w));
        }
        if out.over {
            self.poll_at.get_or_insert(Instant::now() + Duration::from_millis(120));
            self.keep_warm();
            // The list of apps takes a moment to read: do that before Start is clicked.
            if self.cfg.own_start && self.start.is_none() && self.start_data.lock().is_ok_and(|d| !d.ready) {
                self.load_start();
            }
        } else if over {
            self.poll_at = None;
            if self.cfg.auto_hide {
                self.out_until = Some(Instant::now() + Duration::from_millis(450));
            }
        }
        let click = out.click;
        self.out = out;
        let app = match self.out.hover {
            Some(Hit::App(k)) => Some(k),
            _ => None,
        };
        if app != self.on_app.map(|a| a.0) {
            self.on_app = app.map(|k| (k, Instant::now()));
            self.preview_at.get_or_insert(Instant::now());
        }
        if let Some(h) = click {
            asks.extend(self.click(h));
        }
        // Out of sight: no windows in the way of a game, and no memory held for pictures.
        if self.out.hidden && !self.leaving && !self.visible() {
            if let Some(g) = &mut self.glass {
                g.show(false);
            }
            self.s.hide();
            self.edge();
        }
    }

    // ---------------- things dragged onto the dock ----------------

    /// `x` on the screen. Returns true when there is something to pin.
    pub fn dragged(&mut self, what: usize, x: i32) -> bool {
        if what == drop::LEFT {
            self.drag = None;
            self.out_until = Some(Instant::now() + Duration::from_millis(1200));
            self.wake();
            return false;
        }
        if self.leaving || self.peek.is_some() {
            return false;
        }
        self.close_list();
        let q = (x - self.s.pos.0) as f32 / self.s.scale;
        let keys: Vec<u64> = self.pins().iter().map(pin_key).collect();
        let at = self.out.hits.iter().filter(|(h, r)| matches!(h, Hit::App(k) if keys.contains(k)) && r.center().x < q).count();
        if what == drop::OVER {
            if self.drag.replace(at) != Some(at) || !self.s.shown {
                self.wake();
            }
            return false;
        }
        let at = self.drag.take().unwrap_or(at);
        self.bring(Some(at));
        self.out_until = Some(Instant::now() + Duration::from_secs(2));
        self.wake();
        !self.new.is_empty()
    }

    /// Get what was dropped or chosen ready to be pinned.
    pub fn bring(&mut self, at: Option<usize>) {
        for (i, p) in drop::take().iter().enumerate() {
            if let Some(s) = apps::shortcut_for(p) {
                self.new.push((s, at.map(|a| a + i)));
            }
        }
    }

    pub fn take_new(&mut self) -> Vec<(Shortcut, Option<usize>)> {
        std::mem::take(&mut self.new)
    }

    // ---------------- clicks ----------------

    fn click(&mut self, h: Hit) -> Option<Ask> {
        self.close_preview();
        if self.list.as_ref().is_some_and(|l| l.shown) {
            let again = self.list.as_ref().is_some_and(|l| l.from == h);
            self.close_list();
            if again {
                return None;
            }
        }
        if self.start.as_ref().is_some_and(|s| s.shown) {
            // The second half of a double click doesn't close it again.
            if h == Hit::Start && self.start_at.elapsed() < Duration::from_millis(500) {
                return None;
            }
            self.close_start();
            if h == Hit::Start {
                return None;
            }
        }
        match h {
            Hit::Start if self.cfg.own_start => {
                self.start_at = Instant::now();
                self.open_start();
                return Some(Ask::FocusList);
            }
            Hit::Start => win_key(self.host, None),
            Hit::Desktop => win_key(self.host, Some(b'D' as u16)),
            Hit::Search => return Some(Ask::Search),
            Hit::Lang => {
                // Windows' own shortcut: it works for every kind of window.
                win_key(self.host, Some(0x20));
                self.lang_until = Some(Instant::now() + Duration::from_millis(1500));
                self.lang_at = Instant::now() + Duration::from_millis(60);
            }
            Hit::Status => return Some(Ask::Controls),
            Hit::Clock => return Some(Ask::Calendar),
            Hit::Background | Hit::Add => {
                self.open_list(h, None);
                return Some(Ask::FocusList);
            }
            Hit::App(k) => {
                let (_, _, target, w) = self.groups().into_iter().find(|g| g.0 == k)?;
                // As on Windows' own taskbar.
                if super::host::ctrl_shift() && !wins::is_uac(&target) {
                    self.admin = Some(target);
                    return Some(Ask::Admin);
                }
                match w.as_slice() {
                    [] => self.launch(k, &target),
                    [one] => self.toggle(*one, h),
                    _ => {
                        self.open_list(h, Some((k, w)));
                        return Some(Ask::FocusList);
                    }
                }
            }
        }
        None
    }

    /// Start (another copy of) an app.
    pub fn launch(&mut self, key: u64, target: &str) {
        if self.launching.contains_key(&key) {
            return; // an impatient double click
        }
        let now = Instant::now();
        if apps::is_document(target) {
            // Its window belongs to some other program (which may be running already).
            self.launching.insert(key, now.checked_sub(Duration::from_millis(6500)).unwrap_or(now));
            self.expect_window();
            self.document = Some(key);
        } else {
            self.launching.insert(key, now);
            self.expected.insert(key, now);
            self.await_window();
        }
        if let Some(g) = &self.genie {
            g.send(genie::Cmd::Warm);
        }
        apps::launch(target, "");
        self.s.request(Instant::now());
    }

    /// Bring a window to the front, out of the icon of `h` when it was minimised.
    fn bring_up(&mut self, w: isize, h: Hit) {
        self.urgent.remove(&w);
        let uac = self.wins.iter().any(|x| x.hwnd == w && wins::is_uac(&x.target));
        match (&self.genie, self.icon_area(h)) {
            // Windows takes over the screen for it.
            (Some(g), Some(icon)) if wins::minimized(w) && !uac => {
                let to = wins::restored_bounds(w).map_or_else(|| self.middle(), |r| rect_area(&r));
                g.send(genie::Cmd::Restore { hwnd: w, icon, to });
            }
            _ => wins::activate(w),
        }
    }

    /// Bring a window up, or put it away when it is already in front.
    fn toggle(&mut self, w: isize, h: Hit) {
        let icon = self.icon_area(h);
        if wins::minimized(w) || self.wins.iter().any(|x| x.hwnd == w && wins::is_uac(&x.target)) {
            self.bring_up(w, h);
        } else if w == wins::foreground() {
            match (&self.genie, icon) {
                (Some(g), Some(icon)) => g.send(genie::Cmd::Minimise { hwnd: w, icon }),
                _ => wins::minimise(w),
            }
        } else {
            self.bring_up(w, h);
        }
    }

    fn icon_area(&self, h: Hit) -> Option<genie::Area> {
        let (_, r) = self.out.hits.iter().find(|x| x.0 == h)?;
        let (k, p) = (self.s.scale, self.s.pos);
        // Into the middle of the icon.
        let r = r.shrink(r.width() * 0.18);
        Some([p.0 as f32 + r.min.x * k, p.1 as f32 + r.min.y * k, r.width() * k, r.height() * k])
    }

    fn middle(&self) -> genie::Area {
        let (_, wa) = monitor_info(self.mon);
        let (w, h) = ((wa.right - wa.left) as f32, (wa.bottom - wa.top) as f32);
        [wa.left as f32 + w * 0.2, wa.top as f32 + h * 0.15, w * 0.6, h * 0.68]
    }

    // ---------------- the list above the dock ----------------

    fn open_list(&mut self, from: Hit, app: Option<(u64, Vec<isize>)>) {
        self.close_preview();
        self.list = None;
        let k = self.s.scale;
        let (_, r) = match self.out.hits.iter().find(|h| h.0 == from) {
            Some(h) => *h,
            None => return,
        };
        let (w, h) = ((dock_ui::LIST_W * k).round() as i32, (dock_ui::LIST_H * k).round() as i32);
        let x = self.s.pos.0 + (r.center().x * k) as i32 - w / 2;
        let x = x.clamp(self.screen.left + 4, (self.screen.right - w - 4).max(self.screen.left + 4));
        let y = self.s.pos.1 + ((self.out.bar.min.y - 8.0) * k) as i32 - h;
        let Some(mut s) = Surface::new(super::host::SURFACE_CLASS, w!("RustTM Dock List"), (x, y), vec2(dock_ui::LIST_W, dock_ui::LIST_H), k) else {
            return;
        };
        s.min_gap = self.s.min_gap;
        let tasks: Arc<Mutex<Vec<TaskRow>>> = Arc::default();
        let name = app.as_ref().and_then(|(k, _)| self.app(*k)).map(|a| a.name).unwrap_or_default();
        let app = app.and_then(|(_, w)| self.wins.iter().find(|x| w.contains(&x.hwnd)).map(|x| x.key.clone()));
        let adding = from == Hit::Add;
        let tasks_tx = (app.is_none() && !adding).then(|| {
            let host = self.host.0 as isize;
            let tx = tasks::spawn(tasks.clone(), move || super::host::dock_changed(host), |_| {});
            let _ = tx.send(TaskCmd::Watch(true));
            tx
        });
        let rows = app.as_ref().map(|a| window_rows(&self.wins, a, self.front)).unwrap_or_default();
        s.show();
        self.list = Some(List {
            s,
            glass: Glass::new(super::host::SURFACE_CLASS),
            ui: ListUi::default(),
            from,
            adding,
            seen: (0, 12),
            tray: (app.is_none() && !adding).then(wins::tray_programs).flatten(),
            app,
            name,
            query: String::new(),
            selected: 0,
            shown: true,
            typing: false,
            rows,
            tasks,
            tasks_tx,
            tex: HashMap::new(),
        });
        if adding {
            self.load_start();
            self.fill_list();
        }
        self.s.request(Instant::now());
    }

    /// Bring the rows up to date (background apps, or all apps to add).
    fn fill_list(&mut self) {
        let Some(l) = self.list.as_mut().filter(|l| l.app.is_none()) else { return };
        l.rows = if l.adding { add_rows(&l.query, &self.start_data, self.cfg.pins.as_deref().unwrap_or(&[])) } else { background_rows(l, &self.wins) };
        l.selected = l.selected.min(l.rows.len().saturating_sub(1));
        l.s.request(Instant::now());
    }

    // ---------------- RustTM's Start menu ----------------

    /// The Windows key: open the menu, or close it. `true` = it is open now and needs the keyboard.
    pub fn toggle_start(&mut self) -> bool {
        self.close_list();
        if self.start.as_ref().is_some_and(|s| s.shown) {
            self.close_start();
            return false;
        }
        self.start_at = Instant::now();
        self.open_start();
        self.wake();
        self.start.is_some()
    }

    fn open_start(&mut self) {
        self.close_preview();
        self.start = None;
        let k = self.s.scale;
        let (w, h) = ((start_ui::W * k).round() as i32, (start_ui::H * k).round() as i32);
        // Above the middle of the dock, or as close to it as a small screen allows.
        let c = (self.screen.left + self.screen.right) / 2;
        let x = (c - w / 2).clamp(self.screen.left, (self.screen.right - w).max(self.screen.left));
        // The dock may be hidden at the moment: where its bar is once it is out.
        let bar = if self.out.bar.is_positive() { self.out.bar.height() } else { dock_ui::bar_h(self.size()) };
        let y = self.s.pos.1 + self.s.size.1 - ((dock_ui::GAP + bar + 8.0) * k) as i32 - h;
        let Some(mut s) = Surface::new(super::host::SURFACE_CLASS, w!("RustTM Start"), (x, y), vec2(start_ui::W, start_ui::H), k) else { return };
        s.min_gap = self.s.min_gap;
        s.show();
        self.start = Some(StartWin {
            s,
            glass: Glass::new(super::host::SURFACE_CLASS),
            ui: StartUi::default(),
            query: String::new(),
            selected: 0,
            shown: true,
            typing: false,
            apps: HashMap::new(),
            pins: Vec::new(),
            recent: Vec::new(),
            all: Vec::new(),
            tex: HashMap::new(),
            picture: None,
            hover: None,
        });
        // What it showed last time is there at once; anything new follows in a moment.
        self.fill_start();
        self.load_start();
        self.s.request(Instant::now());
    }

    fn load_start(&self) {
        let host = self.host.0 as isize;
        start::load(self.start_data.clone(), move || super::host::dock_changed(host));
    }

    pub fn close_start(&mut self) {
        if let Some(s) = &mut self.start {
            s.shown = false;
            s.typing = false;
            s.s.request(Instant::now());
            self.s.request(Instant::now());
        }
    }

    /// Bring the menu's tiles up to date.
    fn fill_start(&mut self) {
        let Some(s) = &mut self.start else { return };
        let Ok(d) = self.start_data.lock() else { return };
        s.apps.clear();
        let words = index::words(&s.query);
        let apps = &mut s.apps;
        let mut tile = |name: &str, target: &str, sub: String| {
            let id = track_key("start", target, "");
            apps.entry(id).or_insert_with(|| Shortcut { name: name.to_string(), target: target.to_string() });
            Tile { id, title: name.to_string(), sub, tex: None }
        };
        let pins = self.cfg.start_pins.as_ref().or(self.cfg.pins.as_ref());
        s.pins = pins.into_iter().flatten().map(|p| tile(&p.name, &p.target, String::new())).collect();
        s.recent = d.recent.iter().map(|(a, t)| tile(&a.name, &a.target, start::ago(*t))).collect();
        s.all = if words.is_empty() {
            d.apps.iter().map(|a| tile(&a.name, &a.target, String::new())).collect()
        } else {
            let mut v: Vec<(f32, &apps::App)> = d.apps.iter().filter_map(|a| Some((index::name_score(&a.name, "", &words)?, a))).collect();
            v.sort_by(|a, b| b.0.total_cmp(&a.0));
            v.into_iter().take(30).map(|(_, a)| tile(&a.name, &a.target, String::new())).collect()
        };
        s.selected = s.selected.min(s.all.len().saturating_sub(1));
        if s.picture.is_none()
            && let Some((w, h, px)) = &d.picture
        {
            let side = (36.0 * s.s.scale).round() as usize;
            s.picture = Some(s.s.ctx.load_texture("account", super::host::to_image(*w, *h, px, side), TextureOptions::LINEAR));
        }
        s.s.request(Instant::now());
    }

    /// An app in the menu, and whether it is pinned there.
    pub fn start_app(&self, id: u64) -> Option<(Shortcut, bool)> {
        let s = self.start.as_ref()?;
        Some((s.apps.get(&id)?.clone(), s.pins.iter().any(|p| p.id == id)))
    }

    fn paint_start(&mut self, at: Instant, next: &mut impl FnMut() -> Instant, icons: &Icons, tx: &Sender<String>, asks: &mut Vec<Ask>) {
        self.keep_warm();
        let Some(s) = &mut self.start else { return };
        for t in s.pins.iter_mut().chain(&mut s.recent).chain(&mut s.all) {
            t.tex = s.tex.get(&t.id).map(TextureHandle::id);
        }
        let (user, loading) = self.start_data.lock().map(|d| (d.user.clone(), !d.ready)).unwrap_or_default();
        let v = start_ui::View {
            pins: &s.pins,
            recent: &s.recent,
            all: &s.all,
            query: &s.query,
            typing: s.typing,
            selected: s.selected,
            user: &user,
            picture: s.picture.as_ref().map(TextureHandle::id),
            loading,
            blurred: s.glass.is_some(),
            shown: s.shown,
            max_h: (self.screen.bottom - self.screen.top) as f32 / s.s.scale - 130.0,
        };
        let ui = &mut s.ui;
        let Some(out) = s.s.paint(at, |u| start_ui::ui(u, ui, &v)) else { return };
        let k = s.s.scale;
        if let Some(g) = &mut s.glass {
            let r = out.panel.shrink(0.75);
            g.set(s.s.hwnd, (s.s.pos.0, s.s.pos.1, s.s.size.0, s.s.size.1), [r.min.x * k, r.min.y * k, r.width() * k, r.height() * k], (out.radius - 0.75) * k, out.opacity);
        }
        s.hover = out.hover;
        if out.hidden {
            self.start = None;
            self.prune = true;
            self.s.request(Instant::now());
            return;
        }
        // Icons of what is on screen.
        let mut got = false;
        if let Ok(mut c) = icons.lock() {
            for id in &out.wanted {
                let Some(a) = s.apps.get(id) else { continue };
                if a.target == config::RUSTTM_TARGET {
                    let px = super::host::own_icon();
                    if let Some((w, h, rgba)) = px {
                        s.tex.insert(*id, s.s.ctx.load_texture("start", super::host::to_image(w, h, &rgba, (36.0 * k).round() as usize), TextureOptions::LINEAR));
                        got = true;
                    }
                    continue;
                }
                match c.get(&a.target) {
                    Some(Some(img)) => {
                        let (w, h, rgba) = &**img;
                        s.tex.insert(*id, s.s.ctx.load_texture("start", super::host::to_image(*w, *h, rgba, (36.0 * k).round() as usize), TextureOptions::LINEAR));
                        got = true;
                    }
                    Some(None) => {}
                    None => {
                        c.insert(a.target.clone(), None);
                        let _ = tx.send(a.target.clone());
                    }
                }
            }
        }
        if out.animating || got {
            s.s.request(next());
        } else if let Some(w) = out.wake {
            s.s.request(super::surface::after(w));
        }
        match out.click {
            Some(start_ui::Hit::App(id)) => asks.extend(self.start_open(id)),
            Some(start_ui::Hit::Settings) => {
                self.open_from_start("ms-settings:");
            }
            Some(start_ui::Hit::Account) => {
                self.open_from_start("ms-settings:yourinfo");
            }
            Some(start_ui::Hit::Do(a)) => {
                self.close_start();
                asks.push(Ask::Power(a));
            }
            _ => {}
        }
    }

    /// Open an app from the menu; its window pours out of the Start button.
    /// With Ctrl+Shift held: as administrator, like in Windows' own Start menu.
    fn start_open(&mut self, id: u64) -> Option<Ask> {
        let a = self.start.as_ref().and_then(|s| s.apps.get(&id)).cloned()?;
        if super::host::ctrl_shift() {
            self.admin = Some(a.target);
            self.close_start();
            return Some(Ask::Admin);
        }
        self.open_from_start(&a.target);
        None
    }

    pub fn take_admin(&mut self) -> Option<String> {
        self.admin.take()
    }

    fn open_from_start(&mut self, target: &str) {
        // At once: fading out it would end up in the picture of what is behind the new window.
        self.start = None;
        self.prune = true;
        self.s.request(Instant::now());
        self.expect_window();
        apps::launch(target, "");
    }

    /// Something a key asked for.
    pub fn take_ask(&mut self) -> Option<Ask> {
        self.ask.take()
    }

    fn start_key(&mut self, vk: u16) {
        let Some(s) = &mut self.start else { return };
        let last = s.all.len().saturating_sub(1);
        let searching = !s.query.trim().is_empty();
        match vk {
            0x26 if searching => s.selected = if s.selected == 0 { last } else { s.selected - 1 },
            0x28 | 0x09 if searching => s.selected = if s.selected >= last { 0 } else { s.selected + 1 },
            0x0D if searching => {
                match s.all.get(s.selected).map(|t| t.id) {
                    Some(id) => self.ask = self.start_open(id),
                    None => {
                        self.close_start();
                        self.ask = Some(Ask::StartSearch);
                    }
                }
                return;
            }
            0x1B if searching => {
                s.query.clear();
                s.selected = 0;
                self.fill_start();
                return;
            }
            0x1B => return self.close_start(),
            _ => return,
        }
        s.s.request(Instant::now());
    }

    pub fn close_list(&mut self) {
        if let Some(l) = &mut self.list {
            l.shown = false;
            l.typing = false;
            // Its worker isn't needed for the way out.
            l.tasks_tx = None;
            l.s.request(Instant::now());
            self.s.request(Instant::now());
        }
    }

    pub fn list_window(&self) -> Option<HWND> {
        let start = self.start.as_ref().filter(|s| s.shown).map(|s| s.s.hwnd);
        start.or_else(|| self.list.as_ref().filter(|l| l.shown).map(|l| l.s.hwnd))
    }

    pub fn list_focus(&mut self, on: bool) {
        if let Some(s) = self.start.as_mut().filter(|s| s.shown) {
            s.typing = on;
            s.s.request(Instant::now());
            if on {
                // Opened over a full-screen app: the dock comes out with it.
                self.set_fullscreen(crate::sys::gamewin::fullscreen_foreground().is_some());
            } else {
                self.close_start();
            }
            return;
        }
        if let Some(l) = &mut self.list
            && l.shown
        {
            l.typing = on;
            l.s.request(Instant::now());
            if !on {
                self.close_list();
            }
        }
    }

    /// Fresh process data for the background apps.
    pub fn tasks_changed(&mut self) {
        self.fill_start();
        if self.list.as_ref().is_some_and(|l| l.shown) {
            self.fill_list();
        }
    }

    fn paint_list(&mut self, at: Instant, next: &mut impl FnMut() -> Instant, icons: &Icons, tx: &Sender<String>) {
        self.keep_warm();
        let Some(l) = &mut self.list else { return };
        let targets: Vec<(u64, String)> = match &l.app {
            // One app's windows all have its icon: the names are what matters.
            Some(_) => Vec::new(),
            None if l.adding => self.start_data.lock().map(|d| d.apps.iter().map(|a| (track_key("start", &a.target, ""), a.target.clone())).collect()).unwrap_or_default(),
            None => l.tasks.lock().map(|t| t.iter().map(|t| (t.id, t.exe.clone())).collect()).unwrap_or_default(),
        };
        let px = (28.0 * l.s.scale).round() as usize;
        if let Ok(mut c) = icons.lock() {
            // All apps are far too many: only the icons that can be seen.
            let (from, many) = if l.adding { l.seen } else { (0, usize::MAX) };
            for r in l.rows.iter_mut().skip(from).take(many) {
                let target = match &l.app {
                    Some(k) => self.wins.iter().find(|w| w.key == *k).map(|w| w.target.clone()),
                    None => targets.iter().find(|t| t.0 == r.id).map(|t| t.1.clone()),
                };
                let Some(t) = target.filter(|t| !t.is_empty()) else { continue };
                r.tex = l.tex.get(&t).map(TextureHandle::id);
                if r.tex.is_some() {
                    continue;
                }
                match c.get(&t) {
                    Some(Some(img)) => {
                        let (w, h, rgba) = &**img;
                        let h = l.s.ctx.load_texture("dock-row", super::host::to_image(*w, *h, rgba, px), TextureOptions::LINEAR);
                        r.tex = Some(h.id());
                        l.tex.insert(t, h);
                    }
                    Some(None) => {}
                    None => {
                        c.insert(t.clone(), None);
                        let _ = tx.send(t);
                    }
                }
            }
        }
        let heading = l.app.as_ref().map(|_| l.name.clone());
        let v = ListView {
            heading: heading.as_deref(),
            rows: &l.rows,
            query: &l.query,
            typing: l.typing && l.app.is_none(),
            selected: l.selected,
            loading: if l.adding { self.start_data.lock().is_ok_and(|d| !d.ready) } else { l.tasks_tx.is_some() && l.tasks.lock().is_ok_and(|t| t.is_empty()) },
            hint: if l.adding { "Search apps to add" } else { "Search background apps" },
            empty: if l.adding { "No apps found" } else { "Nothing is running in the background" },
            foot: l.app.is_none().then_some(if l.adding { "Choose a file…  (or drag one onto the dock)" } else { "Show the Windows taskbar for a moment" }),
            confirm: l.app.is_none() && !l.adding,
            blurred: l.glass.is_some(),
            shown: l.shown,
            max_h: (self.screen.bottom - self.screen.top) as f32 / l.s.scale * 0.66,
        };
        let ui = &mut l.ui;
        let Some(out) = l.s.paint(at, |u| dock_ui::list(u, ui, &v)) else { return };
        if std::mem::replace(&mut l.seen, out.seen) != out.seen && l.adding {
            l.s.request(next());
        }
        let k = l.s.scale;
        if let Some(g) = &mut l.glass {
            let r = out.panel.shrink(0.75);
            g.set(l.s.hwnd, (l.s.pos.0, l.s.pos.1, l.s.size.0, l.s.size.1), [r.min.x * k, r.min.y * k, r.width() * k, r.height() * k], (out.radius - 0.75) * k, out.opacity);
        }
        if out.hidden {
            self.list = None;
            self.prune = true;
            self.s.request(Instant::now());
            return;
        }
        if out.animating {
            l.s.request(next());
        } else if let Some(w) = out.wake {
            l.s.request(super::surface::after(w));
        }
        if let Some(h) = out.click {
            self.list_click(h);
        }
    }

    fn list_click(&mut self, h: ListHit) {
        let Some(l) = &mut self.list else { return };
        match h {
            ListHit::Box => {}
            ListHit::Foot if l.adding => {
                self.close_list();
                self.ask = Some(Ask::Browse);
            }
            ListHit::Foot => self.show_taskbar(),
            // Stays open: several can be added one after the other.
            ListHit::Open(id) if l.adding => {
                let app = self.start_data.lock().ok().and_then(|d| d.apps.iter().find(|a| track_key("start", &a.target, "") == id).cloned());
                if let Some(a) = app {
                    self.new.push((Shortcut { name: a.name, target: a.target }, None));
                    self.ask = Some(Ask::Pin);
                }
            }
            ListHit::Open(id) => {
                if l.app.is_some() {
                    let (w, from) = (id as isize, l.from);
                    self.close_list();
                    self.bring_up(w, from);
                    return;
                }
                let row = l.tasks.lock().ok().and_then(|t| t.iter().find(|t| t.id == id).map(|t| t.exe.clone()));
                self.close_list();
                let Some(exe) = row.filter(|e| !e.is_empty()) else { return };
                let key = exe.to_lowercase();
                if key.ends_with("\\rusttm.exe") {
                    return super::launch::open_rusttm();
                }
                if key.ends_with("\\securityhealthsystray.exe") {
                    return apps::launch("windowsdefender:", "");
                }
                // Parts of Windows and drivers only answer to their icon: show the real one.
                if key.starts_with(&windows_dir()) {
                    return self.show_taskbar();
                }
                match self.wins.iter().find(|w| w.key == key) {
                    Some(w) => wins::activate(w.hwnd),
                    // Starting it again makes nearly every background app show its window.
                    None => apps::launch(&exe, ""),
                }
            }
            ListHit::End(id) => {
                if l.app.is_some() {
                    self.close_window(id as isize);
                    return;
                }
                let row = l.tasks.lock().ok().and_then(|t| t.iter().find(|t| t.id == id).cloned());
                if let (Some(r), Some(tx)) = (row.filter(|r| r.can_end), &l.tasks_tx) {
                    let _ = tx.send(TaskCmd::End(r.pids, r.name));
                }
            }
        }
    }

    /// A key while the list has the keyboard.
    pub fn key(&mut self, vk: u16) {
        if self.start.as_ref().is_some_and(|s| s.shown) {
            return self.start_key(vk);
        }
        let Some(l) = &mut self.list else { return };
        let last = l.rows.len().saturating_sub(1);
        match vk {
            0x26 => l.selected = if l.selected == 0 { last } else { l.selected - 1 },
            0x28 | 0x09 => l.selected = if l.selected >= last { 0 } else { l.selected + 1 },
            0x0D => {
                if let Some(id) = l.rows.get(l.selected).map(|r| r.id) {
                    self.list_click(ListHit::Open(id));
                }
                return;
            }
            0x1B => {
                if l.query.is_empty() {
                    self.close_list();
                    return;
                }
                l.query.clear();
                l.selected = 0;
                return self.fill_list();
            }
            _ => return,
        }
        l.s.request(Instant::now());
    }

    pub fn char(&mut self, unit: u16) {
        if let Some(s) = self.start.as_mut().filter(|s| s.shown) {
            if type_char(&mut s.query, unit) {
                s.selected = 0;
                self.fill_start();
            }
            return;
        }
        let Some(l) = self.list.as_mut().filter(|l| l.app.is_none() && l.shown) else { return };
        if !type_char(&mut l.query, unit) {
            return;
        }
        l.selected = 0;
        self.fill_list();
    }

    fn read_lang(&mut self) {
        let l = lang::now(self.lang.as_ref());
        if l != self.lang {
            self.lang = l;
            self.s.request(Instant::now());
        }
    }

    // ---------------- window previews ----------------

    /// The windows of an app, for its preview. Empty for a permission prompt.
    fn preview_of(&self, key: u64) -> Vec<preview::Info> {
        let Some((_, _, target, w)) = self.groups().into_iter().find(|g| g.0 == key) else { return Vec::new() };
        if wins::is_uac(&target) {
            return Vec::new();
        }
        w.iter()
            .filter_map(|h| self.wins.iter().find(|w| w.hwnd == *h))
            .map(|w| preview::Info { hwnd: w.hwnd, title: w.title.clone(), game: is_game(&w.key) })
            .collect()
    }

    /// Open, move or close the previews, depending on where the pointer is.
    fn follow_preview(&mut self) {
        self.preview_at = None;
        let now = Instant::now();
        let may = self.cfg.previews && !self.quiet && !self.leaving && !self.fullscreen && self.drag.is_none() && self.list.is_none() && self.start.is_none();
        let open = self.preview.as_ref().filter(|p| p.shown).map(|p| p.key);
        let mut wait = None;
        match self.on_app.filter(|_| may && self.out.over) {
            Some((k, _)) if open == Some(k) => {
                if let Some(p) = &mut self.preview {
                    p.going = None;
                }
            }
            Some((k, since)) => {
                // The first one takes a moment; from then on they follow the pointer.
                let due = since + Duration::from_millis(if open.is_some() { 70 } else { 420 });
                if now >= due {
                    let list = self.preview_of(k);
                    if list.is_empty() {
                        self.close_preview();
                    } else {
                        self.open_preview(k, list);
                    }
                } else {
                    wait = Some(due);
                }
            }
            None if open.is_some() => {
                let mut c = POINT::default();
                let _ = unsafe { GetCursorPos(&mut c) };
                let floor = self.s.pos.1 + (self.out.bar.center().y * self.s.scale) as i32;
                if let Some(p) = &mut self.preview {
                    if may && p.holds(c.x, c.y, floor) {
                        p.going = None;
                    } else if !may || p.going.is_some_and(|t| t <= now) {
                        p.close();
                    } else {
                        p.going.get_or_insert(now + Duration::from_millis(220));
                    }
                }
            }
            None => {}
        }
        // Look again soon for as long as there is something to follow.
        if self.preview.as_ref().is_some_and(|p| p.shown) {
            wait = Some(wait.map_or(now + Duration::from_millis(50), |w: Instant| w.min(now + Duration::from_millis(50))));
        }
        self.preview_at = wait;
    }

    fn open_preview(&mut self, key: u64, list: Vec<preview::Info>) {
        let Some((_, r)) = self.out.hits.iter().find(|h| h.0 == Hit::App(key)).copied() else { return };
        if self.preview.is_none() {
            self.preview = Preview::new(self.class, self.s.scale, self.s.min_gap);
        }
        let k = self.s.scale;
        let centre = self.s.pos.0 + (r.center().x * k) as i32;
        // Above the icons at their largest.
        let grown = if self.cfg.magnify { self.size() * dock_ui::GROW } else { 0.0 };
        let bottom = self.s.pos.1 + ((self.out.bar.min.y - 6.0 - grown * 0.8) * k) as i32;
        let (left, right) = (self.screen.left, self.screen.right);
        if let Some(p) = &mut self.preview {
            p.show(key, list, centre, bottom, left, right);
        }
    }

    /// Windows came, went or changed their title.
    fn fill_preview(&mut self) {
        let Some(k) = self.preview.as_ref().filter(|p| p.shown).map(|p| p.key) else { return };
        let list = self.preview_of(k);
        if list.is_empty() {
            self.close_preview();
        } else if self.out.hits.iter().any(|h| h.0 == Hit::App(k)) {
            self.open_preview(k, list);
        }
    }

    fn close_preview(&mut self) {
        // Not again before the pointer has been elsewhere.
        if let Some(a) = &mut self.on_app {
            a.1 = Instant::now() + Duration::from_secs(3600);
        }
        if let Some(p) = &mut self.preview {
            p.close();
        }
    }

    fn paint_preview(&mut self, at: Instant, next: &mut impl FnMut() -> Instant, icons: &Icons, tx: &Sender<String>) {
        let Some(p) = &mut self.preview else { return };
        for c in p.cards.iter_mut().filter(|c| c.shape.is_none() && c.tex.is_none()) {
            let Some(t) = self.wins.iter().find(|w| w.hwnd == c.hwnd).map(|w| w.target.clone()) else { continue };
            if let Some(h) = p.tex.get(&t) {
                c.tex = Some(h.id());
                continue;
            }
            let Ok(mut all) = icons.lock() else { continue };
            match all.get(&t) {
                Some(Some(img)) => {
                    let (w, h, rgba) = &**img;
                    let px = (40.0 * p.s.scale).round() as usize;
                    let h = p.s.ctx.load_texture("dock-preview", super::host::to_image(*w, *h, rgba, px), TextureOptions::LINEAR);
                    c.tex = Some(h.id());
                    p.tex.insert(t, h);
                }
                Some(None) => {}
                None => {
                    all.insert(t.clone(), None);
                    let _ = tx.send(t);
                }
            }
        }
        let key = p.key;
        let (click, gone) = p.paint(at, next);
        if gone {
            self.preview = None;
            return;
        }
        match click {
            Some(preview_ui::Hit::Open(w)) => {
                self.close_preview();
                self.bring_up(w, Hit::App(key));
            }
            Some(preview_ui::Hit::Close(w)) => self.close_window(w),
            None => {}
        }
    }

    /// The volume after a turn of the wheel.
    pub fn show_volume(&mut self, v: Option<(u8, bool)>) {
        if self.turned.is_some() && v != self.volume {
            self.volume = v;
            self.s.request(Instant::now());
        }
    }

    /// Turned over the quick controls: how much louder.
    pub fn wheel_volume(&mut self, delta: f32) -> Option<i8> {
        if self.start.is_some() || self.list.is_some() || self.out.hover != Some(Hit::Status) {
            return None;
        }
        // One notch is 2 %, like over the speaker in Windows' taskbar. Touchpads send less at a time.
        self.wheel += delta / 60.0;
        let n = self.wheel.trunc();
        self.wheel -= n;
        if n == 0.0 {
            return None;
        }
        self.turned = Some(Instant::now());
        Some(n.clamp(-50.0, 50.0) as i8)
    }

    pub fn wheel(&mut self, delta: f32) {
        if let Some(s) = &mut self.start {
            s.ui.wheel(delta / 120.0 * 92.0);
            s.s.request(Instant::now());
            return;
        }
        if let Some(l) = &mut self.list {
            l.ui.wheel(delta / 120.0 * 92.0);
            l.s.request(Instant::now());
        }
    }

    // ---------------- Windows' taskbar, for a moment ----------------

    pub fn show_taskbar(&mut self) {
        self.close_list();
        self.peek = Some(Instant::now() + Duration::from_secs(15));
        self.keeper = None;
        self.reserve();
        taskbar::restore();
        self.edge();
        self.s.request(Instant::now());
    }

    fn end_peek(&mut self) {
        self.peek = None;
        if taskbar::hide().is_ok() {
            self.keeper = taskbar::Keeper::start();
        }
        self.reserve();
        self.edge();
        self.out_until = Some(Instant::now() + Duration::from_secs(1));
        self.wake();
    }

    // ---------------- events ----------------

    /// Every second.
    pub fn second(&mut self, fullscreen: bool) {
        let (b, n) = (battery(), link::now());
        if b != self.battery || n != self.net {
            (self.battery, self.net) = (b, n);
            self.s.request(Instant::now());
        }
        self.set_fullscreen(fullscreen);
        if let Some(t) = self.peek {
            // Not while it is being used.
            let mut p = POINT::default();
            let busy = unsafe {
                let _ = GetCursorPos(&mut p);
                let root = GetAncestor(WindowFromPoint(p), GA_ROOT);
                const POPUPS: [&str; 3] = ["NotifyIconOverflowWindow", "TopLevelWindowForOverflowXamlIsland", "#32768"];
                let (under, front) = (wins::class_of(root), wins::class_of(GetForegroundWindow()));
                // The taskbar can keep the focus long after it was used: only the pointer counts.
                under.starts_with("Shell_") || POPUPS.iter().any(|p| *p == under || *p == front)
            };
            if busy {
                self.peek = Some(t.max(Instant::now() + Duration::from_secs(4)));
            } else if Instant::now() >= t {
                self.end_peek();
            }
        } else if self.topmost_at.elapsed() >= Duration::from_secs(5) && self.s.shown && !super::menu::open() {
            self.topmost_at = Instant::now();
            self.s.topmost();
            if let Some(g) = &self.glass {
                g.below(self.s.hwnd);
            }
            // Windows that came or went without a notification (Store apps do that).
            self.refresh_at = Some(Instant::now());
        }
    }

    fn set_fullscreen(&mut self, on: bool) {
        if on != self.fullscreen {
            self.fullscreen = on;
            if on {
                self.close_list();
                self.close_start();
                self.preview = None;
            } else if self.start.is_none() {
                // Windows silently drops a listener that was too slow, which a heavy game can
                // cause: start afresh after one.
                self.win_key = None;
            }
            self.listen();
            self.edge();
            self.wake();
        }
    }

    /// `RegisterShellHookWindow` messages.
    pub fn shell_event(&mut self, code: usize, w: isize) {
        const FLASH: usize = 0x8006;
        const RUDE: usize = 0x8004;
        match code & 0xFFFF {
            // activated
            4 | RUDE => {
                self.front = wins::foreground();
                self.urgent.remove(&self.front);
                self.set_fullscreen(crate::sys::gamewin::fullscreen_foreground().is_some());
                // Something was asked for: some windows (Store apps, Settings) only count as
                // open from this moment on.
                if self.started.is_some() || !self.launching.is_empty() {
                    // Not every window is reported as shown: Settings only comes up as it is activated.
                    self.appeared(self.front, 0);
                    let before = self.wins.len();
                    self.refresh();
                    // It was running already and only came forward.
                    if let Some(k) = self.wins.iter().find(|w| w.hwnd == self.front).map(|w| self.key_of(w)) {
                        self.launching.remove(&k);
                        if self.wins.len() == before {
                            self.expected.remove(&k);
                        }
                    }
                } else {
                    self.soon(15);
                }
            }
            FLASH => {
                if w != wins::foreground() {
                    self.urgent.insert(w);
                    if self.cfg.auto_hide {
                        self.out_until = Some(Instant::now() + Duration::from_secs(3));
                    }
                    self.wake();
                }
            }
            1 if self.started.is_some() || !self.launching.is_empty() => self.refresh(),
            2 => {
                // Closed (or gone to the background): into its icon, if there is a picture.
                if let (Some(g), Some(win)) = (&self.genie, self.wins.iter().find(|x| x.hwnd == w)) {
                    g.send(genie::Cmd::Closed { hwnd: w, icon: self.home_of(self.key_of(win)), since: Instant::now() });
                }
                self.soon(10);
            }
            1 => self.soon(10),
            // title changed, replaced, …
            _ => self.soon(150),
        }
    }

    fn soon(&mut self, ms: u64) {
        let t = Instant::now() + Duration::from_millis(ms);
        self.refresh_at = Some(self.refresh_at.map_or(t, |o| o.min(t)));
    }

    pub fn owns(&self, w: HWND) -> bool {
        w == self.s.hwnd || w == self.sensor || self.preview.as_ref().is_some_and(|p| p.s.hwnd == w) || self.start.as_ref().is_some_and(|l| l.s.hwnd == w) || self.list.as_ref().is_some_and(|l| l.s.hwnd == w)
    }

    /// Mouse messages of the dock's windows.
    pub fn mouse(&mut self, w: HWND, msg: u32, x: i32, y: i32) -> Option<Ask> {
        const LEAVE: u32 = 0x02A3;
        if w == self.sensor {
            if msg == WM_MOUSEMOVE && !self.visible() {
                self.out_until = Some(Instant::now() + Duration::from_millis(900));
                self.wake();
            }
            return None;
        }
        if let Some(s) = self.start.as_mut().filter(|s| s.s.hwnd == w) {
            match msg {
                WM_MOUSEMOVE => s.s.mouse_move(x, y),
                WM_LBUTTONDOWN => s.s.mouse_button(x, y, PointerButton::Primary, true),
                WM_LBUTTONUP => s.s.mouse_button(x, y, PointerButton::Primary, false),
                LEAVE => s.s.mouse_leave(),
                WM_RBUTTONUP => {
                    if let Some(start_ui::Hit::App(id)) = s.hover {
                        return Some(Ask::StartItem(id));
                    }
                }
                _ => {}
            }
            return None;
        }
        if let Some(p) = self.preview.as_mut().filter(|p| p.s.hwnd == w) {
            match msg {
                WM_MOUSEMOVE => p.s.mouse_move(x, y),
                WM_LBUTTONDOWN => p.s.mouse_button(x, y, PointerButton::Primary, true),
                WM_LBUTTONUP => p.s.mouse_button(x, y, PointerButton::Primary, false),
                LEAVE => p.s.mouse_leave(),
                _ => {}
            }
            return None;
        }
        let in_list = w != self.s.hwnd;
        let s = if in_list { &mut self.list.as_mut()?.s } else { &mut self.s };
        match msg {
            WM_MOUSEMOVE => s.mouse_move(x, y),
            WM_LBUTTONDOWN => s.mouse_button(x, y, PointerButton::Primary, true),
            WM_LBUTTONUP => s.mouse_button(x, y, PointerButton::Primary, false),
            LEAVE => s.mouse_leave(),
            WM_RBUTTONUP | WM_MBUTTONUP if !in_list => {
                let q = egui::pos2(x as f32 / s.scale, y as f32 / s.scale);
                let hit = self.out.hits.iter().find(|(_, r)| egui::Rect::from_min_max(egui::pos2(r.min.x - 4.0, r.min.y), egui::pos2(r.max.x + 4.0, f32::INFINITY)).contains(q));
                let hit = hit.map(|h| h.0);
                if msg == WM_RBUTTONUP {
                    self.close_list();
                    self.close_start();
                    return Some(Ask::Menu(hit));
                }
                // Middle click: a new window.
                if let Some(Hit::App(k)) = hit
                    && let Some(g) = self.groups().into_iter().find(|g| g.0 == k)
                {
                    self.launch(k, &g.2);
                }
            }
            _ => {}
        }
        None
    }

    // ---------------- right-click menu ----------------

    /// While a menu is open: no name above the icon.
    pub fn quiet(&mut self, on: bool) {
        self.quiet = on;
        if on {
            self.close_preview();
        }
        self.ui.quiet = on;
        self.wake();
    }

    /// Where a menu for this part of the dock stands: above its icon.
    pub fn menu_place(&self, hit: Option<Hit>) -> (i32, i32) {
        let k = self.s.scale;
        let mut p = POINT::default();
        let _ = unsafe { GetCursorPos(&mut p) };
        let r = hit.and_then(|h| self.out.hits.iter().find(|x| x.0 == h)).map(|x| x.1);
        let x = r.map_or(p.x, |r| self.s.pos.0 + (r.center().x * k) as i32);
        let top = r.map_or(self.out.bar.min.y, |r| r.min.y.min(self.out.bar.min.y));
        (x, self.s.pos.1 + ((top - 9.0) * k) as i32)
    }

    /// The icon of an app in the dock (as pixels, when it has a picture).
    pub fn picture(&self, target: &str, icons: &Icons) -> Option<Arc<(usize, usize, Vec<u8>)>> {
        icons.lock().ok()?.get(target).cloned().flatten()
    }

    /// Name, target, windows and pin position of an app in the dock.
    pub fn app(&self, key: u64) -> Option<AppInfo> {
        let g = self.groups().into_iter().find(|g| g.0 == key)?;
        let titles = g.3.iter().filter_map(|h| self.wins.iter().find(|w| w.hwnd == *h)).map(|w| (w.hwnd, w.title.clone())).collect();
        Some(AppInfo { name: g.1, target: g.2, windows: titles, pin: self.pins().iter().position(|p| pin_key(p) == key), pins: self.pins().len() })
    }

    pub fn begin_leave(&mut self) {
        self.leaving = true;
        self.preview = None;
        self.listen();
        self.close_list();
        self.close_start();
        self.edge();
        // The taskbar comes back while the dock slides away.
        self.keeper = None;
        self.release_room();
        taskbar::restore();
        self.s.request(Instant::now());
    }

    fn release_room(&mut self) {
        if std::mem::take(&mut self.appbar) {
            unsafe {
                SHAppBarMessage(ABM_REMOVE, &mut data(self.host));
            }
        }
    }
}

/// Windows tells us whenever a mouse button goes down in some window (it "captures" the mouse).
struct Presses(HWINEVENTHOOK);

static PRESS_HOST: AtomicIsize = AtomicIsize::new(0);

impl Presses {
    fn start(host: HWND) -> Option<Self> {
        PRESS_HOST.store(host.0 as isize, Ordering::Relaxed);
        let h = unsafe {
            SetWinEventHook(EVENT_SYSTEM_CAPTURESTART, EVENT_SYSTEM_CAPTURESTART, None, Some(on_press), 0, 0, WINEVENT_OUTOFCONTEXT | WINEVENT_SKIPOWNPROCESS)
        };
        (!h.is_invalid()).then_some(Self(h))
    }
}

impl Drop for Presses {
    fn drop(&mut self) {
        unsafe {
            let _ = UnhookWinEvent(self.0);
        }
    }
}

unsafe extern "system" fn on_press(_: HWINEVENTHOOK, _: u32, w: HWND, _: i32, _: i32, _: u32, _: u32) {
    let host = HWND(PRESS_HOST.load(Ordering::Relaxed) as *mut _);
    unsafe {
        let root = GetAncestor(w, GA_ROOT);
        let _ = PostMessageW(Some(host), WM_PRESS, WPARAM(root.0 as usize), LPARAM(0));
    }
}

/// Windows tells us whenever a window becomes visible. Only listened to while one is expected.
struct Appears([HWINEVENTHOOK; 3]);

impl Appears {
    fn start(host: HWND) -> Option<Self> {
        PRESS_HOST.store(host.0 as isize, Ordering::Relaxed);
        let hook = |e| unsafe { SetWinEventHook(e, e, None, Some(on_appear), 0, 0, WINEVENT_OUTOFCONTEXT | WINEVENT_SKIPOWNPROCESS) };
        // Store apps are "shown" long before they are uncovered.
        let h = Self([hook(EVENT_OBJECT_CREATE), hook(EVENT_OBJECT_SHOW), hook(EVENT_OBJECT_UNCLOAKED)]);
        (!h.0[1].is_invalid()).then_some(h)
    }
}

impl Drop for Appears {
    fn drop(&mut self) {
        for h in self.0.iter().filter(|h| !h.is_invalid()) {
            unsafe {
                let _ = UnhookWinEvent(*h);
            }
        }
    }
}

unsafe extern "system" fn on_appear(_: HWINEVENTHOOK, _: u32, w: HWND, object: i32, child: i32, _: u32, at: u32) {
    // Every button and menu reports here too.
    if object != OBJID_WINDOW.0 || child != 0 || w.is_invalid() || unsafe { GetAncestor(w, GA_ROOT) } != w {
        return;
    }
    let host = HWND(PRESS_HOST.load(Ordering::Relaxed) as *mut _);
    unsafe {
        let _ = PostMessageW(Some(host), WM_APPEARED, WPARAM(w.0 as usize), LPARAM(at as isize));
    }
}

/// Is the pointer on (or right next to) the close button of a window with these bounds?
fn near_close(p: POINT, r: &RECT, scale: f32) -> bool {
    let (w, h) = ((64.0 * scale) as i32, (52.0 * scale) as i32);
    p.x >= r.right - w && p.x <= r.right && p.y >= r.top && p.y <= r.top + h
}

/// Games are never touched or photographed: some watch closely for that.
fn is_game(key: &str) -> bool {
    crate::gaming::in_game_folder(key)
}

pub struct AppInfo {
    pub name: String,
    pub target: String,
    pub windows: Vec<(isize, String)>,
    pub pin: Option<usize>,
    pub pins: usize,
}

/// Put a typed character into a search box. False = nothing changed.
fn type_char(q: &mut String, unit: u16) -> bool {
    match unit {
        0x08 => {
            q.pop();
        }
        // Ctrl+Backspace: the last word.
        0x7F => {
            let t = q.trim_end();
            let cut = t.char_indices().rev().find(|(_, c)| c.is_whitespace()).map_or(0, |(i, c)| i + c.len_utf8());
            q.truncate(cut);
        }
        // Names of apps don't need the characters outside the basic plane.
        u => match char::from_u32(u32::from(u)) {
            Some(c) if !c.is_control() && q.chars().count() < 60 => q.push(c),
            _ => return false,
        },
    }
    true
}

/// Put something into the dock: where it was dropped, or at the end. What is there already
/// moves to the new place; chosen again in the list, it is taken off.
pub fn place(pins: &mut Vec<Shortcut>, s: Shortcut, at: Option<usize>) {
    let same = |p: &Shortcut| p.target.eq_ignore_ascii_case(&s.target) || (at.is_none() && p.name == s.name);
    let old = pins.iter().position(same);
    match (old, at) {
        (Some(o), None) => {
            pins.remove(o);
        }
        (Some(o), Some(a)) => {
            let p = pins.remove(o);
            let a = if a > o { a - 1 } else { a };
            pins.insert(a.min(pins.len()), p);
        }
        (None, _) if pins.len() >= MAX_PINS => {}
        (None, a) => pins.insert(a.unwrap_or(usize::MAX).min(pins.len()), s),
    }
}

/// All apps of this PC, for the plus.
fn add_rows(query: &str, data: &Mutex<StartData>, pins: &[Shortcut]) -> Vec<Row> {
    let Ok(d) = data.lock() else { return Vec::new() };
    let words = index::words(query);
    let mut v: Vec<(f32, &apps::App)> =
        d.apps.iter().filter_map(|a| Some((if words.is_empty() { 0.0 } else { index::name_score(&a.name, "", &words)? }, a))).collect();
    v.sort_by(|a, b| b.0.total_cmp(&a.0));
    v.into_iter()
        .map(|(_, a)| {
            let on = pins.iter().any(|p| p.target.eq_ignore_ascii_case(&a.target) || p.name == a.name);
            Row { id: track_key("start", &a.target, ""), title: a.name.clone(), sub: if on { "In the dock · click to remove".into() } else { String::new() }, tex: None, can_end: false, current: on }
        })
        .collect()
}

fn pin_key(p: &Shortcut) -> u64 {
    track_key("pin", &p.target.to_lowercase(), "")
}

fn rect_area(r: &RECT) -> genie::Area {
    [r.left as f32, r.top as f32, (r.right - r.left) as f32, (r.bottom - r.top) as f32]
}

fn window_rows(all: &[Win], key: &str, front: isize) -> Vec<Row> {
    all.iter()
        .filter(|w| w.key == key)
        .map(|w| Row {
            id: w.hwnd as u64,
            title: w.title.clone(),
            sub: if wins::minimized(w.hwnd) { "Minimised".into() } else { String::new() },
            tex: None,
            can_end: true,
            current: w.hwnd == front,
        })
        .collect()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Kind {
    /// Has an icon next to the clock.
    Tray,
    /// Another program without a window.
    Other,
    /// A helper of some app, or a part of Windows: only found by searching (or not at all).
    Helper,
    Windows,
}

/// What a running program is to the user. `exe` in lower case.
fn kind(exe: &str, tray: Option<&[(String, String)]>, windows_dir: &str) -> Kind {
    let file = exe.rsplit('\\').next().unwrap_or("");
    if exe.is_empty() || file == "explorer.exe" {
        return Kind::Windows;
    }
    if tray.is_some_and(|t| t.iter().any(|p| p.0 == file)) {
        return Kind::Tray;
    }
    if exe.starts_with(windows_dir) || exe.contains("\\windowsapps\\microsoft") {
        return Kind::Windows;
    }
    const HELPERS: [&str; 17] = [
        "crash", "webview", "helper", "service", "server", "container", "broker", "host", "update", "mon.exe", "agent", "session", "hal_", "daemon",
        "notification", "launcher.exe", "engine.exe",
    ];
    if HELPERS.iter().any(|h| file.contains(h)) { Kind::Helper } else { Kind::Other }
}

fn background_rows(l: &List, all: &[Win]) -> Vec<Row> {
    let dir = windows_dir();
    let Ok(tasks) = l.tasks.lock() else { return Vec::new() };
    let words = index::words(&l.query);
    let mut v: Vec<(f32, Kind, Row)> = tasks
        .iter()
        .filter_map(|t| {
            let exe = t.exe.to_lowercase();
            let k = kind(&exe, l.tray.as_deref(), &dir);
            let open = all.iter().any(|w| w.key == exe);
            // Without a search: what sits next to the clock, then what else runs unseen.
            if k == Kind::Windows || (words.is_empty() && (k == Kind::Helper || (k == Kind::Other && open))) {
                return None;
            }
            let file = exe.rsplit('\\').next().unwrap_or("");
            // Windows' own hosts say nothing about what they show: the icon's text does.
            let tip = l.tray.as_ref().filter(|_| exe.starts_with(&dir)).and_then(|t| t.iter().find(|p| p.0 == file && !p.1.is_empty()));
            let title = match file {
                "rusttm.exe" => "RustTM".to_string(),
                "securityhealthsystray.exe" => "Windows Security".to_string(),
                _ => tip.map_or_else(|| t.name.clone(), |p| p.1.clone()),
            };
            let score = if words.is_empty() { 0.0 } else { index::name_score(&title, file, &words)? };
            let mem = if t.mem >= 1 << 30 { format!("{} GB", fmt_gb(t.mem)) } else { format!("{} MB", t.mem >> 20) };
            let sub = format!("{mem}{}", if open { " · open" } else { "" });
            Some((score, k, Row { id: t.id, title, sub, tex: None, can_end: t.can_end, current: false }))
        })
        .collect();
    v.sort_by(|a, b| {
        let other = |k: Kind| k != Kind::Tray;
        b.0.total_cmp(&a.0).then(other(a.1).cmp(&other(b.1))).then_with(|| a.2.title.to_lowercase().cmp(&b.2.title.to_lowercase()))
    });
    v.into_iter().map(|x| x.2).collect()
}

/// Lower case, with a backslash at the end.
fn windows_dir() -> String {
    format!("{}\\", std::env::var("SystemRoot").unwrap_or_else(|_| "C:\\Windows".into())).to_lowercase()
}

impl Drop for Dock {
    fn drop(&mut self) {
        self.landings.clear();
        self.leaving = true;
        self.listen();
        self.keeper = None;
        self.release_room();
        taskbar::restore();
        unsafe {
            let _ = DeregisterShellHookWindow(self.host);
            if !self.sensor.is_invalid() {
                let _ = DestroyWindow(self.sensor);
            }
        }
        // Only once the taskbar is back.
        if let Some(mut g) = self.guard.take()
            && !taskbar::hidden()
        {
            let _ = g.kill();
            let _ = g.wait();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Against the RustTM that is running (dock and its Start menu on): the Windows key over a
    /// full-screen window. `cargo test over_full_screen -- --ignored --nocapture`
    #[test]
    #[ignore]
    fn windows_key_over_full_screen() {
        use windows::Win32::UI::WindowsAndMessaging::{
            CreateWindowExW, DestroyWindow, DispatchMessageW, GetSystemMetrics, GetWindowTextW, MSG, PM_REMOVE, PeekMessageW, SM_CXSCREEN, SM_CYSCREEN,
            SW_MINIMIZE, SW_SHOWMINNOACTIVE, WINDOW_EX_STYLE, WS_POPUP, WS_VISIBLE,
        };
        let pump = |ms: u64| unsafe {
            let end = Instant::now() + Duration::from_millis(ms);
            let mut m = MSG::default();
            while Instant::now() < end {
                while PeekMessageW(&mut m, None, 0, 0, PM_REMOVE).as_bool() {
                    DispatchMessageW(&m);
                }
                std::thread::sleep(Duration::from_millis(5));
            }
        };
        let press = |vk: u16| unsafe {
            for up in [false, true] {
                let ki = KEYBDINPUT { wVk: VIRTUAL_KEY(vk), dwFlags: if up { KEYEVENTF_KEYUP } else { KEYBD_EVENT_FLAGS(0) }, ..Default::default() };
                assert_eq!(SendInput(&[INPUT { r#type: INPUT_KEYBOARD, Anonymous: INPUT_0 { ki } }], std::mem::size_of::<INPUT>() as i32), 1);
                std::thread::sleep(Duration::from_millis(40));
            }
        };
        let front = || unsafe {
            let h = GetForegroundWindow();
            let mut b = [0u16; 128];
            let n = GetWindowTextW(h, &mut b).max(0) as usize;
            (h, format!("{} [{}]", String::from_utf16_lossy(&b[..n]), wins::class_of(h)))
        };
        unsafe {
            let (w, h) = (GetSystemMetrics(SM_CXSCREEN), GetSystemMetrics(SM_CYSCREEN));
            let game = CreateWindowExW(WINDOW_EX_STYLE(0), w!("STATIC"), w!("RustTM full-screen test"), WS_POPUP | WS_VISIBLE, 0, 0, w, h, None, None, None, None).unwrap();
            // A key press of our own gives the right to come forward.
            press(0xE8);
            let _ = SetForegroundWindow(game);
            pump(2500);
            let mut bad = Vec::new();
            let mut check = |what: &str, ok: bool, now: String| {
                println!("{} {what}: {now}", if ok { "ok  " } else { "FAIL" });
                if !ok {
                    bad.push(what.to_string());
                }
            };
            check("full screen in front", crate::sys::gamewin::fullscreen_foreground().is_some() && front().0 == game, front().1);
            for (round, minimises) in [(1, None), (2, None), (3, Some(SW_SHOWMINNOACTIVE)), (4, Some(SW_MINIMIZE))] {
                press(VK_LWIN.0);
                pump(900);
                check(&format!("{round}: opens RustTM's Start"), front().1.starts_with("RustTM Start"), front().1);
                // Some games minimise themselves when they lose the keyboard.
                if let Some(how) = minimises {
                    let _ = ShowWindow(game, how);
                    pump(400);
                    println!("     {round}: minimised, in front: {}", front().1);
                }
                press(if round == 2 { 0x1B } else { VK_LWIN.0 });
                pump(1200);
                check(&format!("{round}: back in the game"), front().0 == game && !wins::minimized(game.0 as isize), front().1);
            }
            let _ = DestroyWindow(game);
            assert!(bad.is_empty(), "{bad:?}");
        }
    }

    #[test]
    fn dropped_things_land_where_they_were_dropped() {
        let s = |t: &str| Shortcut { name: t.to_uppercase(), target: t.into() };
        let names = |v: &[Shortcut]| v.iter().map(|p| p.target.clone()).collect::<String>();
        let mut v = vec![s("a"), s("b"), s("c")];
        place(&mut v, s("x"), Some(1));
        assert_eq!(names(&v), "axbc");
        // There already: moves, also to the right.
        place(&mut v, s("A"), Some(3));
        assert_eq!(names(&v), "xbac");
        place(&mut v, s("c"), Some(0));
        assert_eq!(names(&v), "cxba");
        // From the list: at the end, and off again.
        place(&mut v, s("z"), None);
        assert_eq!(names(&v), "cxbaz");
        place(&mut v, s("z"), None);
        assert_eq!(names(&v), "cxba");
        place(&mut v, s("y"), Some(99));
        assert_eq!(names(&v), "cxbay");
        let mut full: Vec<_> = (0..MAX_PINS).map(|i| s(&format!("p{i}"))).collect();
        place(&mut full, s("x"), Some(0));
        assert_eq!(full.len(), MAX_PINS);
    }

    #[test]
    fn documents_are_told_from_programs() {
        assert!(apps::is_document(r"C:\d\notes.txt") && apps::is_document(r"C:\d\folder") && apps::is_document("https://a.com"));
        assert!(!apps::is_document(r"C:\d\App.EXE") && !apps::is_document("shell:AppsFolder\\x") && !apps::is_document("rusttm:") && !apps::is_document(r"C:\a.lnk"));
        assert_eq!(apps::shortcut_for("https://www.youtube.com/watch?v=1").unwrap().name, "youtube.com");
        assert!(apps::shortcut_for(r"C:\does\not\exist.txt").is_none());
    }

    #[test]
    fn close_button_zone() {
        let r = RECT { left: 100, top: 50, right: 1100, bottom: 800 };
        assert!(near_close(POINT { x: 1080, y: 60 }, &r, 1.0) && near_close(POINT { x: 1099, y: 51 }, &r, 1.0));
        assert!(!near_close(POINT { x: 990, y: 60 }, &r, 1.0) && !near_close(POINT { x: 1080, y: 200 }, &r, 1.0));
        assert!(near_close(POINT { x: 990, y: 60 }, &r, 2.0));
        assert!(is_game(r"c:\program files (x86)\steam\steamapps\common\x\x.exe") && !is_game(r"c:\program files (x86)\steam\steam.exe"));
    }

    #[test]
    fn background_apps() {
        let tray = vec![("steam.exe".to_string(), String::new()), ("explorer.exe".into(), String::new()), ("nvdisplay.container.exe".into(), "NVIDIA Settings".into())];
        let win = "c:\\windows\\";
        let k = |p: &str| kind(p, Some(&tray), win);
        assert_eq!(k(r"c:\apps\steam.exe"), Kind::Tray);
        assert_eq!(k(r"c:\windows\system32\driverstore\nvdisplay.container.exe"), Kind::Tray);
        assert_eq!(k(r"c:\apps\armourycrate.exe"), Kind::Other);
        assert_eq!(k(r"c:\apps\crashpad_handler.exe"), Kind::Helper);
        assert_eq!(k(r"c:\windows\explorer.exe"), Kind::Windows);
        assert_eq!(k(r"c:\windows\system32\svchost.exe"), Kind::Windows);
        assert_eq!(kind(r"c:\apps\steam.exe", None, win), Kind::Other);
        assert_eq!(k(""), Kind::Windows);
    }
}
