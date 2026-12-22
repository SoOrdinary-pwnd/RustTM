//! The genie: windows pour out of their dock icon when they open, and back into it when they
//! are minimised or closed.
//!
//! Runs on its own thread with its own GPU window over the screen, so nothing else RustTM does
//! can make it stutter. A picture of the window is drawn as ~100 rows whose shape the vertex
//! shader works out for the exact time of each frame.
//!
//! A window that opens is already on screen when we hear of it. It is covered at once with a
//! picture of what was behind it, and then flows out of its icon over that. When this can't
//! start straight away (the GPU isn't ready), the window simply opens: an animation that comes
//! after the window is worse than none.
//!
//! The GPU is only held while the dock is in use. Pictures of windows stay in memory only, at
//! reduced size, and are dropped when the window opens again or closes.

use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::time::{Duration, Instant};

use windows::Win32::Foundation::{COLORREF, HMODULE, HWND, LPARAM, RECT, WPARAM};
use windows::Win32::Graphics::Dwm::DwmFlush;
use windows::Win32::Graphics::Direct3D::Fxc::{D3DCOMPILE_OPTIMIZATION_LEVEL3, D3DCompile};
use windows::Win32::Graphics::Direct3D::{D3D_DRIVER_TYPE_HARDWARE, D3D_PRIMITIVE_TOPOLOGY_TRIANGLESTRIP, ID3DBlob};
use windows::Win32::Graphics::Direct3D11::*;
use windows::Win32::Graphics::DirectComposition::{DCompositionCreateDevice, IDCompositionDevice, IDCompositionTarget, IDCompositionVisual};
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::Win32::Graphics::Dxgi::*;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::Storage::Xps::{PRINT_WINDOW_FLAGS, PrintWindow};
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{Interface, PCSTR, PCWSTR, s, w};

use super::wins;

/// Left, top, width, height in screen pixels.
pub type Area = [f32; 4];

pub enum Cmd {
    /// The dock is being used: get the GPU ready.
    Warm,
    /// This window has just opened (`since`).
    /// A window was made that will be shown in a moment.
    Soon { hwnd: isize, icon: Area },
    Opened { hwnd: isize, icon: Area, since: Instant },
    Minimise { hwnd: isize, icon: Area },
    Restore { hwnd: isize, icon: Area, to: Area },
    /// Its close button is being pressed: take a picture while there is something to see.
    Shoot(isize),
    /// Take a picture, then close it.
    Close(isize),
    /// It has closed (`since`).
    Closed { hwnd: isize, icon: Area, since: Instant },
    /// The window is gone (or was opened some other way).
    Forget(isize),
}

pub struct Genie {
    tx: Sender<Cmd>,
}

impl Genie {
    /// `screen`: the monitor. The animation is drawn right below `below`.
    pub fn new(class: PCWSTR, screen: RECT, below: HWND) -> Self {
        let (tx, rx) = channel();
        let (class, below) = (class.0 as usize, below.0 as isize);
        let _ = std::thread::Builder::new().name("companion-genie".into()).spawn(move || {
            run(rx, PCWSTR(class as *const u16), screen, HWND(below as *mut _));
        });
        Self { tx }
    }

    pub fn send(&self, c: Cmd) {
        let _ = self.tx.send(c);
    }
}

/// Animations are off in Windows' accessibility settings.
pub fn wanted() -> bool {
    let mut on = windows::core::BOOL(1);
    unsafe {
        let _ = SystemParametersInfoW(SPI_GETCLIENTAREAANIMATION, 0, Some((&raw mut on).cast()), SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0));
    }
    on.as_bool()
}

/// How long the GPU is kept after the last use.
const IDLE: Duration = Duration::from_secs(12);
const KEEP: usize = 5;
const POUR: f32 = 0.42;
/// Later than this after a window opened or closed, playing would look like it happened twice.
const LATE: Duration = Duration::from_millis(60);
/// Windows itself fades a closing window out for a moment: that hides a slightly later start.
const LATE_CLOSE: Duration = Duration::from_millis(75);
/// A picture taken when the close button was pressed is only good for this long.
const FRESH: Duration = Duration::from_secs(4);

struct Shot {
    w: usize,
    h: usize,
    /// BGRA
    px: Vec<u8>,
    at: Area,
    taken: Instant,
    /// Of a minimised window: kept until that opens again.
    kept: bool,
}

fn run(rx: Receiver<Cmd>, class: PCWSTR, screen: RECT, below: HWND) {
    let mut gpu: Option<Gpu> = None;
    let mut failed = false;
    let mut shots: HashMap<isize, Shot> = HashMap::new();
    let mut queue: VecDeque<Cmd> = VecDeque::new();
    // Windows that were poured out already (Windows tells about them again afterwards).
    let mut done: VecDeque<isize> = VecDeque::new();
    loop {
        let cmd = match queue.pop_front() {
            Some(c) => c,
            None => {
                let idle = Instant::now();
                let r = loop {
                    shots.retain(|_, s| s.kept || s.taken.elapsed() < FRESH);
                    if gpu.is_none() && shots.values().all(|s| s.kept) {
                        break rx.recv().map_err(|_| RecvTimeoutError::Disconnected);
                    }
                    // This thread has a window now: it must keep answering Windows.
                    pump();
                    match rx.recv_timeout(Duration::from_millis(60)) {
                        Err(RecvTimeoutError::Timeout) if gpu.is_none() || idle.elapsed() < IDLE => {}
                        r => break r,
                    }
                };
                match r {
                    Ok(c) => c,
                    Err(RecvTimeoutError::Timeout) => {
                        gpu = None;
                        crate::sys::winutil::trim_memory();
                        continue;
                    }
                    Err(RecvTimeoutError::Disconnected) => return,
                }
            }
        };
        // Pictures first: the window may be gone by the time the GPU is ready.
        if let Cmd::Shoot(h) | Cmd::Close(h) = cmd {
            if let Some(s) = shoot(h) {
                shots.insert(h, s);
            }
            if matches!(cmd, Cmd::Close(_)) {
                wins::close(h);
            }
        }
        if !matches!(cmd, Cmd::Forget(_)) && gpu.is_none() && !failed {
            gpu = Gpu::new(class, screen).ok();
            // No usable GPU: windows then simply open and close.
            failed = gpu.is_none();
        }
        let more = Next { rx: &rx, queue: &mut queue };
        match cmd {
            Cmd::Warm | Cmd::Shoot(_) | Cmd::Close(_) => {}
            Cmd::Forget(h) => {
                done.retain(|d| *d != h);
                shots.remove(&h);
            }
            Cmd::Minimise { hwnd, icon } => {
                let shot = gpu.is_some().then(|| shoot(hwnd)).flatten();
                let Some((g, mut shot)) = gpu.as_mut().zip(shot) else {
                    minimise(hwnd);
                    continue;
                };
                let ok = g.picture(shot.w, shot.h, &shot.px).is_ok()
                    && g.play(below, more, |g, step| {
                        if step > 0 {
                            return Then::Stop;
                        }
                        // The picture already covers the window when it goes.
                        if !g.draw(shot.at, icon, 0.0, 1.0) || !quietly(|| minimise(hwnd)) {
                            return Then::Stop;
                        }
                        Then::Pour { from: 0.0, to: 1.0, at: shot.at, icon }
                    });
                if ok && wins::minimized(hwnd) {
                    shot.kept = true;
                    shots.insert(hwnd, shot);
                    if shots.values().filter(|s| s.kept).count() > KEEP
                        && let Some(h) = shots.iter().filter(|s| s.1.kept).min_by_key(|s| s.1.taken).map(|s| *s.0)
                    {
                        shots.remove(&h);
                    }
                } else if !wins::minimized(hwnd) {
                    minimise(hwnd);
                }
            }
            Cmd::Closed { hwnd, icon, since } => {
                let shot = shots.remove(&hwnd).filter(|s| s.taken.elapsed() < FRESH && since.elapsed() < LATE_CLOSE);
                if let Some((g, s)) = gpu.as_mut().zip(shot)
                    && g.picture(s.w, s.h, &s.px).is_ok()
                {
                    let at = s.at;
                    drop(s);
                    g.play(below, more, |_, step| if step == 0 { Then::Pour { from: 0.0, to: 1.0, at, icon } } else { Then::Stop });
                }
            }
            Cmd::Restore { hwnd, icon, to } => {
                let shot = shots.remove(&hwnd);
                let Some(g) = gpu.as_mut() else {
                    wins::activate(hwnd);
                    continue;
                };
                match shot {
                    Some(s) if g.picture(s.w, s.h, &s.px).is_ok() => {
                        let at = s.at;
                        drop(s);
                        g.play(below, more, |_, step| match step {
                            0 => Then::Pour { from: 1.0, to: 0.0, at, icon },
                            1 => {
                                quietly(|| {
                                    wins::activate(hwnd);
                                    true
                                });
                                // A moment for the window to draw itself under its picture.
                                Then::Fade { hold: 0.07, fade: 0.12, at }
                            }
                            _ => Then::Stop,
                        });
                    }
                    // Minimised some other way: there is no picture of it yet.
                    _ => reveal(g, below, more, hwnd, icon, to, false, None, || {
                        quietly(|| {
                            wins::activate(hwnd);
                            settle(|| !wins::minimized(hwnd))
                        });
                    }),
                }
                if wins::minimized(hwnd) {
                    wins::activate(hwnd);
                }
            }
            Cmd::Soon { hwnd, icon } => {
                let Some(g) = gpu.as_mut() else { continue };
                let mut more = more;
                if !done.contains(&hwnd)
                    && let Some((hwnd, icon, behind)) = await_window(g, below, &mut more, (hwnd, icon))
                    && let Some(at) = area_of(hwnd)
                {
                    done.push_back(hwnd);
                    if done.len() > 8 {
                        done.pop_front();
                    }
                    reveal(g, below, more, hwnd, icon, at, true, Some(behind), || {});
                }
                g.lower();
            }
            Cmd::Opened { hwnd, icon, since } => {
                if done.contains(&hwnd) {
                    continue;
                }
                if let (Some(g), Some(r)) = (gpu.as_mut(), wins::bounds(hwnd))
                    && since.elapsed() < LATE
                {
                    let at = [r.left as f32, r.top as f32, (r.right - r.left) as f32, (r.bottom - r.top) as f32];
                    reveal(g, below, more, hwnd, icon, at, true, None, || {});
                }
            }
        }
    }
}

/// A part of the screen: width, height, BGRA pixels, where.
type Pic = (usize, usize, Vec<u8>, Area);

/// Room for a window's shadow.
const MARGIN: f32 = 26.0;

fn around(a: Area) -> Area {
    [a[0] - MARGIN, a[1] - MARGIN, a[2] + 2.0 * MARGIN, a[3] + 2.0 * MARGIN]
}

fn area_of(h: isize) -> Option<Area> {
    wins::bounds(h).map(|r| [r.left as f32, r.top as f32, (r.right - r.left) as f32, (r.bottom - r.top) as f32])
}

/// A window is about to show up. Its place is covered with what is behind it *before* that:
/// Windows only says that a window is visible once it can be seen, which is too late.
/// Returns the window that came up, its icon, and the screen without it.
fn await_window(g: &mut Gpu, below: HWND, more: &mut Next, first: (isize, Area)) -> Option<(isize, Area, Pic)> {
    // The cover must not end up in its own pictures of the screen.
    let unseen = g.unseen(true);
    let start = Instant::now();
    let mut soon = vec![first];
    let mut behind: Option<Pic> = None;
    let up = |v: &[(isize, Area)]| v.iter().copied().find(|c| wins::is_app_window(HWND(c.0 as *mut _)));
    loop {
        more.poll();
        let mut wanted = false;
        more.queue.retain(|c| match c {
            Cmd::Soon { hwnd, icon } => {
                if !soon.iter().any(|s| s.0 == *hwnd) {
                    soon.push((*hwnd, *icon));
                }
                false
            }
            Cmd::Warm => false,
            // One of these: it is noticed right below.
            Cmd::Opened { hwnd, .. } if soon.iter().any(|s| s.0 == *hwnd) => false,
            Cmd::Forget(_) | Cmd::Shoot(_) => true,
            _ => {
                wanted = true;
                true
            }
        });
        soon.retain(|c| unsafe { IsWindow(Some(HWND(c.0 as *mut _))) }.as_bool());
        if let Some(c) = up(&soon) {
            if g.suits(c.0) {
                if let Some(b) = behind.take() {
                    return Some((c.0, c.1, b));
                }
                break;
            }
            soon.retain(|s| s.0 != c.0);
        }
        if soon.is_empty() || wanted || start.elapsed() > Duration::from_secs(4) {
            break;
        }
        if unseen || behind.is_none() {
            let now = grab([g.origin.0, g.origin.1, g.size.0, g.size.1]);
            // Came up while the picture was taken: it may be in it.
            if up(&soon).is_none() && now.is_some() {
                behind = now;
            }
        }
        if let (Some((w, h, px, a)), Some(at)) = (&behind, soon.last().and_then(|s| area_of(s.0)))
            && let Some((w, h, px, a)) = cut(px, *w, *h, *a, around(at))
            && !(g.backdrop(w, h, &px, a).is_ok() && g.raise(below) && g.draw([0.0; 4], [0.0; 4], 0.0, 1.0))
        {
            break;
        }
        for _ in 0..5 {
            std::thread::sleep(Duration::from_millis(3));
            pump();
            if up(&soon).is_some() {
                break;
            }
        }
    }
    g.lower();
    None
}

/// Pour a window out of its icon that is on screen already, or gets there with `open`.
/// `fresh`: its program has only just started. `behind`: the screen without it, if known.
#[allow(clippy::too_many_arguments)]
fn reveal(g: &mut Gpu, below: HWND, more: Next, hwnd: isize, icon: Area, to: Area, fresh: bool, behind: Option<Pic>, open: impl FnOnce()) {
    let known = behind.is_some();
    let place = behind.as_ref().map_or_else(|| grab(around(to)), |(w, h, px, a)| cut(px, *w, *h, *a, around(to)));
    let Some(place) = place.filter(|(w, h, px, at)| g.backdrop(*w, *h, px, *at).is_ok()) else {
        g.lower();
        return open();
    };
    let mut open = Some(open);
    let mut behind = behind;
    let mut at = to;
    g.view = None;
    // Store apps show a plain page with their icon first.
    let store = fresh && wins::class_of(HWND(hwnd as *mut _)) == "ApplicationFrameWindow";
    let limit = if store {
        800
    } else if fresh && !wins::above_us(hwnd) {
        350
    } else {
        130
    };
    let limit = Duration::from_millis(limit);
    g.play(below, more, |g, step| match step {
        0 => {
            if !g.draw([0.0; 4], [0.0; 4], 0.0, 1.0) {
                return Then::Stop;
            }
            if let Some(f) = open.take() {
                f();
            }
            if fresh && !known {
                let _ = unsafe { DwmFlush() };
                behind = grab([g.origin.0, g.origin.1, g.size.0, g.size.1]);
            }
            // Many programs show an empty window first: give them a moment for their content.
            // One that is only just starting gets longer, and often still changes its size: with
            // the cover on, the screen shows what is behind it wherever it goes.
            let start = Instant::now();
            let mut moved = start;
            let mut best: Option<Shot> = None;
            while start.elapsed() < limit {
                if fresh {
                    let Some(now) = area_of(hwnd) else { return Then::Stop };
                    if now != at {
                        (at, moved) = (now, Instant::now());
                        best = None;
                        let Some((w, h, px, a)) = behind.as_ref().and_then(|(w, h, px, a)| cut(px, *w, *h, *a, around(now))) else {
                            break;
                        };
                        if g.backdrop(w, h, &px, a).is_err() || !g.draw([0.0; 4], [0.0; 4], 0.0, 1.0) {
                            return Then::Stop;
                        }
                    }
                }
                if let Some(s) = shoot(hwnd) {
                    let full = !plain(&s, if store { 40 } else { 0 });
                    best = Some(s);
                    if full && (!fresh || moved.elapsed() > Duration::from_millis(40)) {
                        break;
                    }
                }
                std::thread::sleep(Duration::from_millis(18));
                pump();
            }
            behind = None;
            // An administrator's window can't be asked for its picture: take it off the screen.
            let best = best.or_else(|| g.look_under(hwnd));
            if known {
                g.unseen(false);
            }
            match best {
                // It was on the screen already: a second one flying in would look wrong.
                Some(s) if fresh && !known && shows(&place, &s) => Then::Stop,
                Some(s) if g.picture(s.w, s.h, &s.px).is_ok() => {
                    at = s.at;
                    Then::Pour { from: 1.0, to: 0.0, at, icon }
                }
                _ => Then::Fade { hold: 0.0, fade: 0.08, at },
            }
        }
        1 => Then::Fade { hold: 0.03, fade: 0.11, at },
        _ => Then::Stop,
    });
    g.under = None;
}

/// Is this window in this picture of the screen?
fn shows((w, h, px, a): &Pic, s: &Shot) -> bool {
    let (mut same, mut all) = (0, 0);
    for j in 1..24 {
        for i in 1..24 {
            let (u, v) = (i as f32 / 24.0, j as f32 / 24.0);
            let (x, y) = (s.at[0] + s.at[2] * u - a[0], s.at[1] + s.at[3] * v - a[1]);
            if x < 0.0 || y < 0.0 || x as usize >= *w || y as usize >= *h {
                continue;
            }
            let p = (y as usize * w + x as usize) * 4;
            let q = ((v * s.h as f32) as usize * s.w + (u * s.w as f32) as usize) * 4;
            all += 1;
            same += usize::from((0..3).all(|c| px[p + c].abs_diff(s.px[q + c]) <= 14));
        }
    }
    all > 0 && same * 100 >= all * 88
}

// ---------------- windows ----------------

fn minimise(h: isize) -> bool {
    unsafe { ShowWindowAsync(HWND(h as *mut _), SW_MINIMIZE).as_bool() && settle(|| wins::minimized(h)) }
}

/// Wait (briefly) until `done`: the window belongs to another program.
fn settle(done: impl Fn() -> bool) -> bool {
    for _ in 0..40 {
        if done() {
            return true;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    done()
}

/// Run `f` with Windows' own minimise / restore animation off, then put the setting back.
fn quietly(f: impl FnOnce() -> bool) -> bool {
    let mut a = ANIMATIONINFO { cbSize: std::mem::size_of::<ANIMATIONINFO>() as u32, ..Default::default() };
    let size = a.cbSize;
    let none = SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0);
    unsafe {
        let known = SystemParametersInfoW(SPI_GETANIMATION, size, Some((&raw mut a).cast()), none).is_ok();
        let was = a.iMinAnimate;
        if !known || was == 0 {
            return f();
        }
        a.iMinAnimate = 0;
        let _ = SystemParametersInfoW(SPI_SETANIMATION, size, Some((&raw mut a).cast()), none);
        let r = f();
        // Restoring is asynchronous: give the other program time to get there.
        std::thread::sleep(Duration::from_millis(12));
        a.iMinAnimate = was;
        let _ = SystemParametersInfoW(SPI_SETANIMATION, size, Some((&raw mut a).cast()), none);
        r
    }
}

/// A picture of what the window shows, without its shadow. `None` when it doesn't answer.
fn shoot(h: isize) -> Option<Shot> {
    // A program that is busy starting can keep us waiting: ask from a thread of its own.
    static BUSY: AtomicBool = AtomicBool::new(false);
    if BUSY.swap(true, Ordering::AcqRel) {
        return None;
    }
    let (tx, rx) = channel();
    let made = std::thread::Builder::new().name("companion-shot".into()).spawn(move || {
        let s = ask(h);
        BUSY.store(false, Ordering::Release);
        let _ = tx.send(s);
    });
    if made.is_err() {
        BUSY.store(false, Ordering::Release);
        return None;
    }
    rx.recv_timeout(Duration::from_millis(120)).ok().flatten()
}

/// Is there nothing in the picture but one colour? `spare`: this many of the 576 points looked
/// at may differ (an icon in the middle).
fn plain(s: &Shot, spare: usize) -> bool {
    let at = |x: usize, y: usize| {
        let i = (y * s.w + x) * 4;
        [s.px[i], s.px[i + 1], s.px[i + 2]]
    };
    // Below the title bar, which is there from the start.
    let (x0, y0) = (s.w / 12, s.h / 6);
    let first = at(x0, y0);
    let other = |i: usize, j: usize| at(x0 + (s.w - 2 * x0) * i / 24, y0 + (s.h - y0) * j / 25) != first;
    (0..24 * 24).filter(|n| other(n % 24, n / 24)).take(spare + 1).count() <= spare
}

/// This part of the screen as it is now.
fn grab(a: Area) -> Option<(usize, usize, Vec<u8>, Area)> {
    let (x, y, w, h) = (a[0].round() as i32, a[1].round() as i32, a[2].round() as i32, a[3].round() as i32);
    if !(8..=16384).contains(&w) || !(8..=16384).contains(&h) {
        return None;
    }
    let px = drawn(w, h, |dc| unsafe {
        let screen = GetDC(None);
        let ok = BitBlt(dc, 0, 0, w, h, Some(screen), x, y, SRCCOPY).is_ok();
        ReleaseDC(None, screen);
        ok
    }, |src| src.to_vec())?;
    Some((w as usize, h as usize, px, [x as f32, y as f32, w as f32, h as f32]))
}

/// The part `want` of a picture of the area `a`.
fn cut(px: &[u8], w: usize, h: usize, a: Area, want: Area) -> Option<(usize, usize, Vec<u8>, Area)> {
    let x0 = (want[0] - a[0]).max(0.0) as usize;
    let y0 = (want[1] - a[1]).max(0.0) as usize;
    let x1 = ((want[0] + want[2] - a[0]).max(0.0) as usize).min(w);
    let y1 = ((want[1] + want[3] - a[1]).max(0.0) as usize).min(h);
    if x1 <= x0 || y1 <= y0 || px.len() < w * h * 4 {
        return None;
    }
    let mut out = Vec::with_capacity((x1 - x0) * (y1 - y0) * 4);
    for y in y0..y1 {
        out.extend_from_slice(&px[(y * w + x0) * 4..(y * w + x1) * 4]);
    }
    Some((x1 - x0, y1 - y0, out, [a[0] + x0 as f32, a[1] + y0 as f32, (x1 - x0) as f32, (y1 - y0) as f32]))
}

/// Let `draw` paint into a bitmap of this size, then read its pixels (BGRA).
fn drawn<T>(w: i32, h: i32, draw: impl FnOnce(HDC) -> bool, read: impl FnOnce(&[u8]) -> T) -> Option<T> {
    unsafe {
        let dc = CreateCompatibleDC(None);
        if dc.is_invalid() {
            return None;
        }
        let bmi = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: w,
                biHeight: -h,
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut bits = std::ptr::null_mut();
        let Ok(bmp) = CreateDIBSection(Some(dc), &bmi, DIB_RGB_COLORS, &mut bits, None, 0) else {
            let _ = DeleteDC(dc);
            return None;
        };
        let old = SelectObject(dc, bmp.into());
        let ok = !bits.is_null() && draw(dc);
        let out = ok.then(|| {
            let _ = GdiFlush();
            read(std::slice::from_raw_parts(bits as *const u8, w as usize * h as usize * 4))
        });
        SelectObject(dc, old);
        let _ = DeleteObject(bmp.into());
        let _ = DeleteDC(dc);
        out
    }
}

fn ask(h: isize) -> Option<Shot> {
    let hwnd = HWND(h as *mut _);
    let at = wins::bounds(h)?;
    unsafe {
        if IsHungAppWindow(hwnd).as_bool() || SendMessageTimeoutW(hwnd, WM_NULL, WPARAM(0), LPARAM(0), SMTO_ABORTIFHUNG, 80, None).0 == 0 {
            return None;
        }
        let mut full = RECT::default();
        GetWindowRect(hwnd, &mut full).ok()?;
        let (w, h) = (full.right - full.left, full.bottom - full.top);
        if !(8..=16384).contains(&w) || !(8..=16384).contains(&h) {
            return None;
        }
        const PW_RENDERFULLCONTENT: u32 = 2;
        drawn(w, h, |dc| PrintWindow(hwnd, dc, PRINT_WINDOW_FLAGS(PW_RENDERFULLCONTENT)).as_bool(), |src| {
            let x0 = (at.left - full.left).clamp(0, w - 1) as usize;
            let y0 = (at.top - full.top).clamp(0, h - 1) as usize;
            let cw = (at.right - at.left).clamp(1, w - x0 as i32) as usize;
            let ch = (at.bottom - at.top).clamp(1, h - y0 as i32) as usize;
            let (w, h, px) = reduce(src, w as usize, (x0, y0, cw, ch));
            Shot { w, h, px, at: [at.left as f32, at.top as f32, cw as f32, ch as f32], taken: Instant::now(), kept: false }
        })
    }
}

/// Cut out a part of a BGRA picture, opaque, at half size when it is large (it is only seen
/// in motion).
fn reduce(src: &[u8], stride: usize, (x0, y0, w, h): (usize, usize, usize, usize)) -> (usize, usize, Vec<u8>) {
    let k = if w * h > 1_300_000 { 2 } else { 1 };
    let (ow, oh) = ((w / k).max(1), (h / k).max(1));
    let mut out = Vec::with_capacity(ow * oh * 4);
    for y in 0..oh {
        let row = ((y0 + y * k) * stride + x0) * 4;
        for x in 0..ow {
            let i = row + x * k * 4;
            if k == 1 {
                out.extend_from_slice(&[src[i], src[i + 1], src[i + 2], 255]);
            } else {
                let j = i + stride * 4;
                for c in 0..3 {
                    out.push(((src[i + c] as u32 + src[i + 4 + c] as u32 + src[j + c] as u32 + src[j + 4 + c] as u32 + 2) / 4) as u8);
                }
                out.push(255);
            }
        }
    }
    (ow, oh, out)
}

// ---------------- drawing ----------------

const ROWS: u32 = 110;

const SHADER: &str = r"
cbuffer C : register(b0) {
    float4 win;     // where the window is: x, y, w, h
    float4 icon;
    float2 screen;  // size of the drawing area
    float t;        // 0 = window, 1 = in the icon
    float opacity;
    float radius;   // corner radius
    float rows;
    float2 pad;
};
struct V { float4 pos : SV_Position; float2 uv : TEXCOORD0; };

V vs(uint id : SV_VertexID) {
    float v = (id / 2) / rows;
    float u = id & 1;
    // The bottom leads and the top follows: that stretches the window into the neck.
    float lag = 0.55;
    float s = saturate(t * (1 + lag) - (1 - v) * lag);
    s = s * s * (3 - 2 * s);
    float y = lerp(win.y + v * win.w, icon.y + v * icon.w, s);
    // Sides bend towards the icon the closer a row is to it.
    float k = saturate((y - win.y) / max(icon.y - win.y, 1));
    k = k * k * (3 - 2 * k);
    float pinch = saturate(t / 0.5);
    pinch = pinch * pinch * (3 - 2 * pinch);
    k *= pinch;
    float x = lerp(win.x + u * win.z, icon.x + u * icon.z, k);
    V o;
    o.pos = float4(x / screen.x * 2 - 1, 1 - y / screen.y * 2, 0, 1);
    o.uv = float2(u, v);
    return o;
}

Texture2D tex : register(t0);
SamplerState smp : register(s0);

float4 ps(V i) : SV_Target {
    float4 c = tex.Sample(smp, i.uv);
    // Rounded, smooth edges: distance to the window's outline, measured in screen pixels.
    float2 q = abs(i.uv - 0.5) * win.zw - (win.zw * 0.5 - radius);
    float d = length(max(q, 0)) + min(max(q.x, q.y), 0) - radius;
    float a = saturate(0.5 - d / max(fwidth(d), 0.001)) * opacity;
    return float4(c.rgb * a, a);
}
";

#[repr(C)]
#[derive(Clone, Copy)]
struct Consts {
    win: Area,
    icon: Area,
    screen: [f32; 2],
    t: f32,
    opacity: f32,
    radius: f32,
    rows: f32,
    pad: [f32; 2],
}

enum Then {
    /// Move between the window (0) and the icon (1).
    Pour { from: f32, to: f32, at: Area, icon: Area },
    /// Stay, then fade away.
    Fade { hold: f32, fade: f32, at: Area },
    Stop,
}

struct Next<'a> {
    rx: &'a Receiver<Cmd>,
    queue: &'a mut VecDeque<Cmd>,
}

impl Next<'_> {
    /// Take in what was asked meanwhile.
    fn poll(&mut self) {
        self.queue.extend(self.rx.try_iter());
    }

    /// Someone is waiting: hurry.
    fn waiting(&self) -> bool {
        self.queue.iter().any(|c| matches!(c, Cmd::Soon { .. } | Cmd::Opened { .. } | Cmd::Minimise { .. } | Cmd::Restore { .. }))
    }
}

struct Gpu {
    hwnd: HWND,
    origin: (f32, f32),
    size: (f32, f32),
    dev: ID3D11Device,
    ctx: ID3D11DeviceContext,
    swap: IDXGISwapChain1,
    target: Option<ID3D11RenderTargetView>,
    consts: ID3D11Buffer,
    view: Option<ID3D11ShaderResourceView>,
    /// What is drawn below the picture, and where.
    under: Option<(ID3D11ShaderResourceView, Area)>,
    scale: f32,
    /// On the screen now / left out of pictures of it.
    up: bool,
    hidden: bool,
    _dcomp: (IDCompositionDevice, IDCompositionTarget, IDCompositionVisual),
}

fn compile(entry: PCSTR, model: PCSTR) -> windows::core::Result<ID3DBlob> {
    let mut code = None;
    unsafe {
        D3DCompile(SHADER.as_ptr().cast(), SHADER.len(), None, None, None, entry, model, D3DCOMPILE_OPTIMIZATION_LEVEL3, 0, &mut code, None)?;
    }
    code.ok_or_else(windows::core::Error::empty)
}

/// The compiled shaders. Compiled once: that is a good part of the time it takes to get ready.
fn shaders() -> windows::core::Result<(&'static [u8], &'static [u8])> {
    static CODE: std::sync::OnceLock<(Vec<u8>, Vec<u8>)> = std::sync::OnceLock::new();
    if CODE.get().is_none() {
        let copy = |b: ID3DBlob| unsafe { std::slice::from_raw_parts(b.GetBufferPointer() as *const u8, b.GetBufferSize()).to_vec() };
        let _ = CODE.set((copy(compile(s!("vs"), s!("vs_4_0"))?), copy(compile(s!("ps"), s!("ps_4_0"))?)));
    }
    CODE.get().map(|c| (&c.0[..], &c.1[..])).ok_or_else(windows::core::Error::empty)
}

fn some<T>(o: Option<T>) -> windows::core::Result<T> {
    o.ok_or_else(windows::core::Error::empty)
}

impl Gpu {
    fn new(class: PCWSTR, screen: RECT) -> windows::core::Result<Self> {
        let (w, h) = (screen.right - screen.left, screen.bottom - screen.top);
        unsafe {
            let inst = windows::Win32::System::LibraryLoader::GetModuleHandleW(None)?;
            let hwnd = CreateWindowExW(
                WS_EX_NOREDIRECTIONBITMAP | WS_EX_LAYERED | WS_EX_TRANSPARENT | WS_EX_TOOLWINDOW | WS_EX_TOPMOST | WS_EX_NOACTIVATE,
                class,
                w!("RustTM Genie"),
                WS_POPUP,
                screen.left,
                screen.top,
                w,
                h,
                None,
                None,
                Some(inst.into()),
                None,
            )?;
            let made = Self::build(hwnd, screen, w as u32, h as u32);
            if made.is_err() {
                let _ = DestroyWindow(hwnd);
            }
            made
        }
    }

    unsafe fn build(hwnd: HWND, screen: RECT, w: u32, h: u32) -> windows::core::Result<Self> {
        unsafe {
            SetLayeredWindowAttributes(hwnd, COLORREF(0), 255, LWA_ALPHA)?;
            let (mut dev, mut ctx) = (None, None);
            D3D11CreateDevice(
                None,
                D3D_DRIVER_TYPE_HARDWARE,
                HMODULE::default(),
                D3D11_CREATE_DEVICE_BGRA_SUPPORT | D3D11_CREATE_DEVICE_SINGLETHREADED,
                None,
                D3D11_SDK_VERSION,
                Some(&mut dev),
                None,
                Some(&mut ctx),
            )?;
            let (dev, ctx) = (some(dev)?, some(ctx)?);
            let dxgi: IDXGIDevice1 = dev.cast()?;
            let _ = dxgi.SetMaximumFrameLatency(1);
            let factory: IDXGIFactory2 = dxgi.GetAdapter()?.GetParent()?;
            let desc = DXGI_SWAP_CHAIN_DESC1 {
                Width: w,
                Height: h,
                Format: DXGI_FORMAT_B8G8R8A8_UNORM,
                SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                BufferUsage: DXGI_USAGE_RENDER_TARGET_OUTPUT,
                BufferCount: 2,
                Scaling: DXGI_SCALING_STRETCH,
                SwapEffect: DXGI_SWAP_EFFECT_FLIP_SEQUENTIAL,
                AlphaMode: DXGI_ALPHA_MODE_PREMULTIPLIED,
                ..Default::default()
            };
            let swap = factory.CreateSwapChainForComposition(&dev, &desc, None)?;
            let dc: IDCompositionDevice = DCompositionCreateDevice(&dxgi)?;
            let target = dc.CreateTargetForHwnd(hwnd, true)?;
            let visual = dc.CreateVisual()?;
            visual.SetContent(&swap)?;
            target.SetRoot(&visual)?;
            dc.Commit()?;

            let back: ID3D11Texture2D = swap.GetBuffer(0)?;
            let mut rtv = None;
            dev.CreateRenderTargetView(&back, None, Some(&mut rtv))?;
            let (vs, ps) = shaders()?;
            let (mut v, mut p) = (None, None);
            dev.CreateVertexShader(vs, None, Some(&mut v))?;
            dev.CreatePixelShader(ps, None, Some(&mut p))?;
            let mut consts = None;
            let bd = D3D11_BUFFER_DESC {
                ByteWidth: std::mem::size_of::<Consts>() as u32,
                Usage: D3D11_USAGE_DEFAULT,
                BindFlags: D3D11_BIND_CONSTANT_BUFFER.0 as u32,
                ..Default::default()
            };
            dev.CreateBuffer(&bd, None, Some(&mut consts))?;
            let consts = some(consts)?;
            let mut smp = None;
            let sd = D3D11_SAMPLER_DESC {
                Filter: D3D11_FILTER_ANISOTROPIC,
                AddressU: D3D11_TEXTURE_ADDRESS_CLAMP,
                AddressV: D3D11_TEXTURE_ADDRESS_CLAMP,
                AddressW: D3D11_TEXTURE_ADDRESS_CLAMP,
                MaxAnisotropy: 8,
                MaxLOD: f32::MAX,
                ComparisonFunc: D3D11_COMPARISON_NEVER,
                ..Default::default()
            };
            dev.CreateSamplerState(&sd, Some(&mut smp))?;
            let mut raster = None;
            let rd = D3D11_RASTERIZER_DESC { FillMode: D3D11_FILL_SOLID, CullMode: D3D11_CULL_NONE, ..Default::default() };
            dev.CreateRasterizerState(&rd, Some(&mut raster))?;

            ctx.IASetPrimitiveTopology(D3D_PRIMITIVE_TOPOLOGY_TRIANGLESTRIP);
            ctx.VSSetShader(v.as_ref(), None);
            ctx.PSSetShader(p.as_ref(), None);
            ctx.VSSetConstantBuffers(0, Some(&[Some(consts.clone())]));
            ctx.PSSetConstantBuffers(0, Some(&[Some(consts.clone())]));
            ctx.PSSetSamplers(0, Some(&[smp]));
            ctx.RSSetState(raster.as_ref());
            ctx.RSSetViewports(Some(&[D3D11_VIEWPORT { Width: w as f32, Height: h as f32, MaxDepth: 1.0, ..Default::default() }]));
            let scale = windows::Win32::UI::HiDpi::GetDpiForWindow(hwnd).max(96) as f32 / 96.0;
            Ok(Self {
                hwnd,
                origin: (screen.left as f32, screen.top as f32),
                size: (w as f32, h as f32),
                dev,
                ctx,
                swap,
                target: rtv,
                consts,
                view: None,
                up: false,
            hidden: false,
            under: None,
                scale,
                _dcomp: (dc, target, visual),
            })
        }
    }

    /// Hand the picture to the GPU, with smaller versions for when it is squeezed.
    fn picture(&mut self, w: usize, h: usize, px: &[u8]) -> windows::core::Result<()> {
        self.view = None;
        self.view = Some(self.texture(w, h, px)?);
        Ok(())
    }

    fn backdrop(&mut self, w: usize, h: usize, px: &[u8], at: Area) -> windows::core::Result<()> {
        self.under = Some((self.texture(w, h, px)?, at));
        Ok(())
    }

    /// Off the screen, as if this overlay weren't there.
    fn look_under(&self, hwnd: isize) -> Option<Shot> {
        unsafe {
            SetWindowDisplayAffinity(self.hwnd, WDA_EXCLUDEFROMCAPTURE).ok()?;
            // Windows fades new windows in: wait for that to finish.
            std::thread::sleep(Duration::from_millis(60));
            let r = wins::bounds(hwnd).and_then(|r| {
                grab([r.left as f32, r.top as f32, (r.right - r.left) as f32, (r.bottom - r.top) as f32])
            });
            let _ = SetWindowDisplayAffinity(self.hwnd, WDA_NONE);
            let (w, h, px, at) = r?;
            let (w, h, px) = reduce(&px, w, (0, 0, w, h));
            Some(Shot { w, h, px, at, taken: Instant::now(), kept: false })
        }
    }

    fn texture(&self, w: usize, h: usize, px: &[u8]) -> windows::core::Result<ID3D11ShaderResourceView> {
        if px.len() < w * h * 4 || w == 0 || h == 0 {
            return Err(windows::core::Error::empty());
        }
        let desc = D3D11_TEXTURE2D_DESC {
            Width: w as u32,
            Height: h as u32,
            MipLevels: 0,
            ArraySize: 1,
            Format: DXGI_FORMAT_B8G8R8A8_UNORM,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Usage: D3D11_USAGE_DEFAULT,
            BindFlags: (D3D11_BIND_SHADER_RESOURCE.0 | D3D11_BIND_RENDER_TARGET.0) as u32,
            MiscFlags: D3D11_RESOURCE_MISC_GENERATE_MIPS.0 as u32,
            ..Default::default()
        };
        unsafe {
            let mut tex = None;
            self.dev.CreateTexture2D(&desc, None, Some(&mut tex))?;
            let tex = some(tex)?;
            self.ctx.UpdateSubresource(&tex, 0, None, px.as_ptr().cast(), w as u32 * 4, 0);
            let mut view = None;
            self.dev.CreateShaderResourceView(&tex, None, Some(&mut view))?;
            let view = some(view)?;
            self.ctx.GenerateMips(&view);
            Ok(view)
        }
    }

    /// Draw and show one frame; returns once the previous one is on screen (that paces the
    /// animation to the monitor). False = the GPU is gone (driver update, sleep).
    fn draw(&mut self, at: Area, icon: Area, t: f32, opacity: f32) -> bool {
        let shift = |a: Area| [a[0] - self.origin.0, a[1] - self.origin.1, a[2], a[3]];
        let layer = |win: Area, t: f32, opacity: f32, radius: f32| Consts {
            win: shift(win),
            icon: shift(icon),
            screen: [self.size.0, self.size.1],
            t,
            opacity,
            radius,
            rows: (ROWS - 1) as f32,
            pad: [0.0; 2],
        };
        // Flip-model swap chains unbind the target with every frame.
        unsafe {
            self.ctx.OMSetRenderTargets(Some(&[self.target.clone()]), None);
            if let Some(t) = &self.target {
                self.ctx.ClearRenderTargetView(t, &[0.0; 4]);
            }
            let show = |view: &ID3D11ShaderResourceView, c: Consts| {
                self.ctx.UpdateSubresource(&self.consts, 0, None, (&raw const c).cast(), 0, 0);
                self.ctx.PSSetShaderResources(0, Some(&[Some(view.clone())]));
                self.ctx.Draw(ROWS * 2, 0);
            };
            if opacity > 0.0 {
                if let Some((v, a)) = &self.under {
                    show(v, layer(*a, 0.0, opacity, 0.0));
                }
                if let Some(v) = self.view.as_ref().filter(|_| at[2] > 0.0) {
                    // Melts into the icon at the very end.
                    show(v, layer(at, t, opacity * (1.0 - ((t - 0.88) / 0.12).clamp(0.0, 1.0)), 9.0 * self.scale));
                }
            }
            pump();
            self.swap.Present(1, DXGI_PRESENT(0)).is_ok()
        }
    }

    /// Put the overlay on the screen, empty. Stays as it is when it is there already.
    fn raise(&mut self, below: HWND) -> bool {
        if self.up {
            return true;
        }
        // An empty first frame, so nothing from last time flashes up.
        if !self.draw([0.0; 4], [0.0; 4], 0.0, 0.0) {
            return false;
        }
        self.up = true;
        unsafe {
            let _ = SetWindowPos(self.hwnd, Some(below), 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_SHOWWINDOW);
        }
        true
    }

    fn lower(&mut self) {
        if std::mem::take(&mut self.up) {
            self.draw([0.0; 4], [0.0; 4], 0.0, 0.0);
            unsafe {
                let _ = ShowWindow(self.hwnd, SW_HIDE);
                self.ctx.PSSetShaderResources(0, Some(&[None]));
            }
            self.view = None;
            self.under = None;
            pump();
        }
        self.unseen(false);
    }

    /// Leave the overlay out of pictures of the screen. False = this Windows can't.
    fn unseen(&mut self, on: bool) -> bool {
        if self.hidden != on {
            self.hidden = on && unsafe { SetWindowDisplayAffinity(self.hwnd, WDA_EXCLUDEFROMCAPTURE) }.is_ok();
            if !on {
                let _ = unsafe { SetWindowDisplayAffinity(self.hwnd, WDA_NONE) };
            }
        }
        self.hidden
    }

    /// Splash screens, tiny windows and full-screen ones just open.
    fn suits(&self, h: isize) -> bool {
        let w = HWND(h as *mut _);
        let Some(a) = area_of(h) else { return false };
        let full = a[0] <= self.origin.0 && a[1] <= self.origin.1 && a[0] + a[2] >= self.origin.0 + self.size.0 && a[1] + a[3] >= self.origin.1 + self.size.1;
        !wins::is_splash(w) && a[2] >= 120.0 && a[3] >= 80.0 && (!full || unsafe { IsZoomed(w) }.as_bool())
    }

    /// Run through the steps `plan` gives. Returns false when it had to stop early.
    fn play(&mut self, below: HWND, mut next: Next, mut plan: impl FnMut(&mut Self, usize) -> Then) -> bool {
        if !self.raise(below) {
            return false;
        }
        let mut ok = true;
        // No animation has more steps than this: whatever a plan says, it ends.
        for n in 0..4 {
            match plan(self, n) {
                Then::Stop => {
                    ok = n > 0;
                    break;
                }
                Then::Pour { from, to, at, icon } => {
                    let mut x = 0.0f32;
                    let mut last = Instant::now();
                    while x < 1.0 {
                        let now = Instant::now();
                        next.poll();
                        let speed = if next.waiting() { 2.5 } else { 1.0 };
                        // A hiccup of the PC slows it down for a moment instead of jumping.
                        x += now.duration_since(last).as_secs_f32().min(0.034) / POUR * speed;
                        last = now;
                        if !self.draw(at, icon, from + (to - from) * ease(x.min(1.0)), 1.0) {
                            ok = false;
                            break;
                        }
                    }
                }
                Then::Fade { hold, fade, at } => ok = self.fade(at, hold, fade),
            }
            if !ok {
                break;
            }
        }
        self.lower();
        ok
    }

    fn fade(&mut self, at: Area, hold: f32, fade: f32) -> bool {
        let start = Instant::now();
        loop {
            let t = start.elapsed().as_secs_f32();
            let o = 1.0 - ((t - hold) / fade).clamp(0.0, 1.0);
            if !self.draw(at, at, 0.0, o) {
                return false;
            }
            if o <= 0.0 {
                return true;
            }
        }
    }
}

/// Starts and stops softly.
fn ease(x: f32) -> f32 {
    let s = x * x * (3.0 - 2.0 * x);
    0.35 * x + 0.65 * s
}

/// This thread has a window, so Windows sends it a message now and then.
fn pump() {
    let mut m = MSG::default();
    unsafe {
        while PeekMessageW(&mut m, None, 0, 0, PM_REMOVE).as_bool() {
            DispatchMessageW(&m);
        }
    }
}

impl Drop for Gpu {
    fn drop(&mut self) {
        unsafe {
            self.ctx.ClearState();
            let _ = DestroyWindow(self.hwnd);
        }
        pump();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cuts_stay_inside() {
        let px: Vec<u8> = (0..4 * 3 * 4).map(|i| (i / 4) as u8).collect();
        let a = [100.0, 50.0, 4.0, 3.0];
        let (w, h, p, at) = cut(&px, 4, 3, a, [102.0, 51.0, 9.0, 9.0]).unwrap();
        assert_eq!((w, h, at), (2, 2, [102.0, 51.0, 2.0, 2.0]));
        assert_eq!(p.chunks(4).map(|c| c[0]).collect::<Vec<_>>(), [6, 7, 10, 11]);
        assert_eq!(cut(&px, 4, 3, a, [0.0, 0.0, 200.0, 200.0]).unwrap().0, 4);
        assert!(cut(&px, 4, 3, a, [200.0, 50.0, 5.0, 5.0]).is_none());
    }

    #[test]
    fn pictures_are_cut_and_reduced() {
        // 4 × 3 picture, take the 2 × 2 at (1, 1).
        let src: Vec<u8> = (0..12u8).flat_map(|i| [i, i, i, 0]).collect();
        let (w, h, px) = reduce(&src, 4, (1, 1, 2, 2));
        assert_eq!((w, h), (2, 2));
        assert_eq!(px, [5, 5, 5, 255, 6, 6, 6, 255, 9, 9, 9, 255, 10, 10, 10, 255]);
        let big = vec![7u8; 2561 * 1441 * 4];
        let (w, h, px) = reduce(&big, 2561, (0, 0, 2561, 1441));
        assert_eq!((w, h, px.len()), (1280, 720, 1280 * 720 * 4));
        assert_eq!(px[..4], [7, 7, 7, 255]);
    }

    #[test]
    fn empty_windows_are_recognised() {
        let mut s = Shot { w: 120, h: 90, px: vec![40; 120 * 90 * 4], at: [0.0; 4], taken: Instant::now(), kept: false };
        assert!(plain(&s, 0));
        // A title bar alone doesn't count, content does.
        s.px[..120 * 10 * 4].fill(200);
        assert!(plain(&s, 0));
        for y in 40..60 {
            s.px[(y * 120 + 30) * 4..(y * 120 + 80) * 4].fill(220);
        }
        assert!(!plain(&s, 0));
    }
}
