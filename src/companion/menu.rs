//! Shows a [`Menu`] and waits for the choice, like Windows' own popup menus do. The rest of
//! the companion stands still meanwhile, so the dock keeps the look it had.

use std::cell::RefCell;
use std::sync::Arc;
use std::time::{Duration, Instant};

use egui::{PointerButton, vec2};
use windows::Win32::Foundation::{HWND, LPARAM, POINT, WPARAM};
use windows::Win32::Graphics::Gdi::{MONITOR_DEFAULTTONEAREST, MonitorFromPoint};
use windows::Win32::UI::Input::KeyboardAndMouse::{GetAsyncKeyState, ReleaseCapture, SetCapture};
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::w;

use super::dock_ui::Icon;
use super::glass::Glass;
use super::menu_ui::{self, EDGE, MAX_W, Menu, MenuUi};
use super::surface::{Surface, monitor_info, monitor_scale};

/// Where a menu opens.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Place {
    /// At the pointer.
    Pointer,
    /// Standing on this point (pixels), centred: above an icon of the dock.
    On(i32, i32),
}

struct Popup {
    s: Surface,
    glass: Option<Glass>,
    ui: MenuUi,
    menu: Menu,
    align: f32,
    up: bool,
    shown: bool,
    hidden: bool,
    choice: Option<usize>,
    /// The panel, in points.
    panel: egui::Rect,
}

thread_local! {
    static POPUP: RefCell<Option<Popup>> = const { RefCell::new(None) };
}

fn with<R>(f: impl FnOnce(&mut Popup) -> R) -> Option<R> {
    POPUP.with(|p| p.try_borrow_mut().ok().and_then(|mut g| g.as_mut().map(f)))
}

impl Popup {
    fn close(&mut self) {
        if self.shown {
            self.shown = false;
            self.s.request(Instant::now());
        }
    }

    fn choose(&mut self, i: usize) {
        if let Some(id) = self.menu.id_at(i).filter(|_| self.shown) {
            self.choice = Some(id);
            self.close();
        }
    }

    fn paint(&mut self, at: Instant) {
        let (ui, menu, align, up, shown) = (&mut self.ui, &self.menu, self.align, self.up, self.shown);
        let Some(out) = self.s.paint(at, |u| menu_ui::ui(u, ui, menu, align, up, shown)) else { return };
        self.panel = out.panel;
        self.hidden = out.hidden;
        let (k, s) = (self.s.scale, &self.s);
        if let Some(g) = &mut self.glass {
            let r = out.panel.shrink(0.75);
            g.set(s.hwnd, (s.pos.0, s.pos.1, s.size.0, s.size.1), [r.min.x * k, r.min.y * k, r.width() * k, r.height() * k], (out.radius - 0.75) * k, out.opacity);
        }
        if let Some(i) = out.click {
            self.choose(i);
        }
        if out.animating {
            self.s.request(Instant::now());
        }
    }

    fn covers(&self, x: i32, y: i32) -> bool {
        let q = egui::pos2((x - self.s.pos.0) as f32, (y - self.s.pos.1) as f32) / self.s.scale;
        self.panel.contains(q)
    }
}

/// Is a menu open now?
pub fn open() -> bool {
    POPUP.with(|p| p.try_borrow().map_or(true, |g| g.is_some()))
}

/// Is this the menu's window? Its messages go to [`message`].
pub fn owns(w: HWND) -> bool {
    with(|p| p.s.hwnd == w).unwrap_or(false)
}

pub fn message(msg: u32, wp: WPARAM, lp: LPARAM) {
    let (x, y) = ((lp.0 & 0xFFFF) as u16 as i16 as i32, (lp.0 >> 16 & 0xFFFF) as u16 as i16 as i32);
    with(|p| match msg {
        WM_MOUSEMOVE => p.s.mouse_move(x, y),
        WM_LBUTTONDOWN | WM_RBUTTONDOWN | WM_LBUTTONUP | WM_RBUTTONUP => {
            let down = matches!(msg, WM_LBUTTONDOWN | WM_RBUTTONDOWN);
            if p.covers(x + p.s.pos.0, y + p.s.pos.1) {
                p.s.mouse_button(x, y, PointerButton::Primary, down);
            } else if down {
                p.close();
            }
        }
        WM_KEYDOWN => {
            match wp.0 {
                0x26 | 0x28 => p.ui.key = p.menu.step(p.ui.key, wp.0 == 0x28),
                0x24 => p.ui.key = p.menu.step(None, true),
                0x23 => p.ui.key = p.menu.step(None, false),
                0x0D | 0x20 => {
                    if let Some(k) = p.ui.key {
                        p.choose(k);
                    }
                }
                0x1B => p.close(),
                _ => {}
            }
            p.s.request(Instant::now());
        }
        WM_KILLFOCUS => p.close(),
        _ => {}
    });
}

/// Show `menu` and return the id of what was chosen (0 = nothing).
pub fn track(menu: Menu, place: Place) -> usize {
    track_with(menu, place, None)
}

/// The same, with this picture as the icon at the top.
pub fn track_with(mut menu: Menu, place: Place, picture: Option<Arc<(usize, usize, Vec<u8>)>>) -> usize {
    // One at a time.
    if menu.entries.is_empty() || open() {
        return 0;
    }
    let mut at = POINT::default();
    let _ = unsafe { GetCursorPos(&mut at) };
    if let Place::On(x, y) = place {
        at = POINT { x, y };
    }
    let mon = unsafe { MonitorFromPoint(at, MONITOR_DEFAULTTONEAREST) };
    let (screen, _) = monitor_info(mon);
    let k = monitor_scale(mon);
    let size = vec2(MAX_W + 2.0 * EDGE, menu.height() + 2.0 * EDGE);
    let (w, h) = ((size.x * k).round() as i32, (size.y * k).round() as i32);
    let e = (EDGE * k).round() as i32;
    let (align, x) = match place {
        Place::On(..) => {
            let x = at.x - w / 2;
            // Near a side of the screen: against that side.
            if x + e < screen.left { (0.0, screen.left) } else if x + w - e > screen.right { (1.0, screen.right - w) } else { (0.5, x) }
        }
        Place::Pointer if at.x + w - 2 * e > screen.right => (1.0, (at.x + e).min(screen.right) - w),
        Place::Pointer => (0.0, at.x - e),
    };
    let up = matches!(place, Place::On(..)) || at.y + h - 2 * e > screen.bottom;
    let y = if up { (at.y + e - h).max(screen.top - e) } else { at.y - e };
    let Some(mut s) = Surface::new(super::host::SURFACE_CLASS, w!("RustTM Menu"), (x, y), size, k) else { return 0 };
    let hwnd = s.hwnd;
    let tex = picture.map(|p| s.ctx.load_texture("menu", super::host::to_image(p.0, p.1, &p.2, (30.0 * k).round() as usize), egui::TextureOptions::LINEAR));
    if let (Some(h), Some(t)) = (&mut menu.head, &tex) {
        h.icon = Icon::Image(t.id(), t.id());
    }
    s.show();
    let popup = Popup {
        s,
        glass: Glass::new(super::host::SURFACE_CLASS),
        ui: MenuUi::default(),
        menu,
        align,
        up,
        shown: true,
        hidden: false,
        choice: None,
        panel: egui::Rect::NOTHING,
    };
    POPUP.with(|p| *p.borrow_mut() = Some(popup));
    let focused = super::host::take_focus(hwnd);
    unsafe {
        SetCapture(hwnd);
    }
    run(focused);
    unsafe {
        let _ = ReleaseCapture();
    }
    // The keyboard goes back to the app that had it.
    if focused && unsafe { GetForegroundWindow() } == hwnd {
        super::host::give_focus_back();
    }
    // Out of the cell first: destroying the window sends it messages.
    let popup = POPUP.with(|p| p.borrow_mut().take());
    popup.and_then(|p| p.choice).unwrap_or(0)
}

/// Messages and frames until the menu has gone.
fn run(focused: bool) {
    let mut msg = MSG::default();
    let held = |vk: i32| unsafe { GetAsyncKeyState(vk) } as u16 & 0x8000 != 0;
    // The buttons that opened it may still be down.
    let mut free = false;
    loop {
        while unsafe { PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE) }.as_bool() {
            if msg.message == WM_QUIT {
                unsafe { PostQuitMessage(msg.wParam.0 as i32) };
                return;
            }
            unsafe {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }
        // A click somewhere else, also where Windows doesn't tell us about it.
        let down = held(1) || held(2);
        if !down {
            free = true;
        }
        let mut c = POINT::default();
        let _ = unsafe { GetCursorPos(&mut c) };
        let front = unsafe { GetForegroundWindow() };
        let gone = with(|p| {
            if (down && free && !p.covers(c.x, c.y)) || (focused && front != p.s.hwnd) {
                p.close();
            }
            if p.s.due.is_some_and(|d| d <= Instant::now() + Duration::from_micros(500)) {
                p.paint(Instant::now());
            }
            p.hidden
        });
        if gone != Some(false) {
            return;
        }
        let wait = with(|p| p.s.due.map_or(40, |d| d.saturating_duration_since(Instant::now()).as_millis() as u32)).unwrap_or(0);
        unsafe {
            MsgWaitForMultipleObjectsEx(None, wait.clamp(1, 40), QS_ALLINPUT, MWMO_INPUTAVAILABLE);
        }
    }
}
