//! Window previews above the dock. The pictures are DWM thumbnails, the ones Windows' own
//! taskbar uses: live, drawn by Windows, and never seen or stored by us. They can't be shown in
//! a window that is drawn like ours, so each has a small plain window of its own on top.

use std::ffi::c_void;
use std::time::{Duration, Instant};

use egui::vec2;
use windows::Win32::Foundation::{COLORREF, HWND, RECT};
use windows::Win32::Graphics::Dwm::{
    DWM_THUMBNAIL_PROPERTIES, DWM_TNP_OPACITY, DWM_TNP_RECTDESTINATION, DWM_TNP_RECTSOURCE, DWM_TNP_VISIBLE, DWMWA_BORDER_COLOR, DWMWA_WINDOW_CORNER_PREFERENCE,
    DWMWCP_ROUNDSMALL, DwmQueryThumbnailSourceSize, DwmRegisterThumbnail, DwmSetWindowAttribute, DwmUnregisterThumbnail, DwmUpdateThumbnailProperties,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DestroyWindow, GetWindowRect, HWND_TOPMOST, LWA_ALPHA, SWP_NOACTIVATE, SWP_SHOWWINDOW, SetLayeredWindowAttributes, SetWindowPos, WS_EX_LAYERED,
    WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_EX_TRANSPARENT, WS_POPUP,
};
use windows::core::{PCWSTR, w};

use super::glass::Glass;
use super::preview_ui::{self, Card, Hit, PreviewUi};
use super::surface::Surface;
use super::wins;

/// One live picture.
struct Picture {
    source: isize,
    host: HWND,
    thumb: isize,
    place: (i32, i32, i32, i32),
    alpha: u8,
}

impl Picture {
    fn new(class: PCWSTR, source: isize) -> Option<Self> {
        unsafe {
            let inst = windows::Win32::System::LibraryLoader::GetModuleHandleW(None).ok()?;
            // Layered + transparent: the mouse goes through to the card below.
            let ex = WS_EX_LAYERED | WS_EX_TRANSPARENT | WS_EX_TOOLWINDOW | WS_EX_TOPMOST | WS_EX_NOACTIVATE;
            let host = CreateWindowExW(ex, class, w!("RustTM Preview"), WS_POPUP, 0, 0, 1, 1, None, None, Some(inst.into()), None).ok()?;
            let _ = SetLayeredWindowAttributes(host, COLORREF(0), 0, LWA_ALPHA);
            let round = DWMWCP_ROUNDSMALL;
            let _ = DwmSetWindowAttribute(host, DWMWA_WINDOW_CORNER_PREFERENCE, (&raw const round).cast::<c_void>(), 4);
            // DWMWA_COLOR_NONE
            let none = 0xFFFF_FFFEu32;
            let _ = DwmSetWindowAttribute(host, DWMWA_BORDER_COLOR, (&raw const none).cast::<c_void>(), 4);
            match DwmRegisterThumbnail(host, HWND(source as *mut _)) {
                Ok(thumb) => Some(Self { source, host, thumb, place: (0, 0, 0, 0), alpha: 0 }),
                Err(_) => {
                    let _ = DestroyWindow(host);
                    None
                }
            }
        }
    }

    /// The part of the picture that is the window: Windows adds the invisible frame it can be
    /// resized by.
    fn visible_part(&self) -> Option<RECT> {
        let size = unsafe { DwmQueryThumbnailSourceSize(self.thumb) }.ok()?;
        if size.cx < 8 || size.cy < 8 {
            return None;
        }
        let whole = RECT { left: 0, top: 0, right: size.cx, bottom: size.cy };
        let mut o = RECT::default();
        let inner = wins::bounds(self.source);
        if unsafe { GetWindowRect(HWND(self.source as *mut _), &mut o) }.is_err() || (o.right - o.left, o.bottom - o.top) != (size.cx, size.cy) {
            return Some(whole);
        }
        let Some(b) = inner else { return Some(whole) };
        let r = RECT { left: (b.left - o.left).max(0), top: (b.top - o.top).max(0), right: (b.right - o.left).min(size.cx), bottom: (b.bottom - o.top).min(size.cy) };
        Some(if r.right - r.left > 8 && r.bottom - r.top > 8 { r } else { whole })
    }

    fn set(&mut self, place: (i32, i32, i32, i32), alpha: u8) {
        unsafe {
            if place != self.place {
                self.place = place;
                let _ = SetWindowPos(self.host, Some(HWND_TOPMOST), place.0, place.1, place.2, place.3, SWP_NOACTIVATE | SWP_SHOWWINDOW);
                let mut p = DWM_THUMBNAIL_PROPERTIES {
                    dwFlags: DWM_TNP_RECTDESTINATION | DWM_TNP_VISIBLE | DWM_TNP_OPACITY,
                    rcDestination: RECT { left: 0, top: 0, right: place.2, bottom: place.3 },
                    opacity: 255,
                    fVisible: true.into(),
                    ..Default::default()
                };
                if let Some(r) = self.visible_part() {
                    p.dwFlags |= DWM_TNP_RECTSOURCE;
                    p.rcSource = r;
                }
                let _ = DwmUpdateThumbnailProperties(self.thumb, &p);
            }
            if alpha != self.alpha {
                self.alpha = alpha;
                let _ = SetLayeredWindowAttributes(self.host, COLORREF(0), alpha, LWA_ALPHA);
            }
        }
    }
}

impl Drop for Picture {
    fn drop(&mut self) {
        unsafe {
            let _ = DwmUnregisterThumbnail(self.thumb);
            let _ = DestroyWindow(self.host);
        }
    }
}

pub struct Preview {
    pub s: Surface,
    glass: Option<Glass>,
    ui: PreviewUi,
    class: PCWSTR,
    /// The app these windows belong to.
    pub key: u64,
    pub shown: bool,
    pub cards: Vec<Card>,
    pictures: Vec<Picture>,
    /// App icons, for windows without a picture.
    pub tex: std::collections::HashMap<String, egui::TextureHandle>,
    /// The pointer has left: goes at this time unless it comes back.
    pub going: Option<Instant>,
}

/// What a card needs to know about a window.
pub struct Info {
    pub hwnd: isize,
    pub title: String,
    pub game: bool,
}

impl Preview {
    pub fn new(class: PCWSTR, scale: f32, min_gap: Duration) -> Option<Self> {
        let mut s = Surface::new(class, w!("RustTM Window Previews"), (0, 0), vec2(100.0, preview_ui::HEIGHT), scale)?;
        s.min_gap = min_gap;
        Some(Self { s, glass: Glass::new(class), ui: PreviewUi::default(), class, key: 0, shown: false, cards: Vec::new(), pictures: Vec::new(), tex: Default::default(), going: None })
    }

    /// Show these windows. `centre`: middle of the icon; `bottom`: where the panel ends; both
    /// in pixels, as are the screen's edges.
    pub fn show(&mut self, key: u64, windows: Vec<Info>, centre: i32, bottom: i32, left: i32, right: i32) {
        let old = std::mem::take(&mut self.cards);
        self.pictures.retain(|p| windows.iter().any(|w| w.hwnd == p.source));
        for i in windows {
            let mut shape = None;
            let min = wins::minimized(i.hwnd);
            // Games are left alone, and a minimised window has no picture to show.
            if !i.game && !min {
                if !self.pictures.iter().any(|p| p.source == i.hwnd)
                    && let Some(p) = Picture::new(self.class, i.hwnd)
                {
                    self.pictures.push(p);
                }
                let part = self.pictures.iter().find(|p| p.source == i.hwnd).and_then(Picture::visible_part);
                shape = part.map(|r| (r.right - r.left) as f32 / (r.bottom - r.top) as f32);
            }
            if shape.is_none() {
                self.pictures.retain(|p| p.source != i.hwnd);
            }
            let tex = old.iter().find(|c| c.hwnd == i.hwnd).and_then(|c| c.tex);
            self.cards.push(Card { hwnd: i.hwnd, title: i.title, shape, tex, note: if min { "Minimised" } else { "Open" } });
        }
        let k = self.s.scale;
        let (w, _) = preview_ui::measure(&self.cards, (right - left) as f32 / k - 8.0);
        let size = ((w * k).round() as i32, (preview_ui::HEIGHT * k).round() as i32);
        let x = (centre - size.0 / 2).clamp(left + 4, (right - size.0 - 4).max(left + 4));
        self.s.set_geometry((x, bottom - size.1), size);
        self.key = key;
        self.shown = true;
        self.going = None;
        self.s.alpha = (self.ui.fade.value.clamp(0.0, 1.0) * 255.0) as u8;
        self.s.show();
        self.s.request(Instant::now());
    }

    pub fn close(&mut self) {
        if self.shown {
            self.shown = false;
            self.s.request(Instant::now());
        }
    }

    /// Is this spot on the panel, or on the way from it down to `floor`?
    pub fn holds(&self, x: i32, y: i32, floor: i32) -> bool {
        let ((l, t), (w, _)) = (self.s.pos, self.s.size);
        self.shown && x >= l && x < l + w && y >= t && y < floor
    }

    /// Draw; what was clicked, and whether it is gone. `next`: the time of the next frame.
    pub fn paint(&mut self, at: Instant, next: impl FnOnce() -> Instant) -> (Option<Hit>, bool) {
        let (ui, cards, shown, blurred) = (&mut self.ui, &self.cards, self.shown, self.glass.is_some());
        let Some(out) = self.s.paint(at, |u| preview_ui::ui(u, ui, cards, shown, blurred)) else { return (None, false) };
        let alpha = (out.opacity * 255.0) as u8;
        if alpha != self.s.alpha {
            // Takes effect with the next frame.
            self.s.alpha = alpha;
            self.s.request(next());
        } else if out.animating {
            self.s.request(next());
        }
        let k = self.s.scale;
        let ((x, y), (w, h)) = (self.s.pos, self.s.size);
        if let Some(g) = &mut self.glass {
            let (w, h) = (w as f32, h as f32);
            g.set(self.s.hwnd, (x, y, self.s.size.0, self.s.size.1), [k, k, w - 2.0 * k, h - 2.0 * k], (out.radius - 1.0) * k, out.opacity);
        }
        let _ = h;
        for p in &mut self.pictures {
            match out.pictures.iter().find(|o| o.0 == p.source) {
                Some((_, r)) => p.set((x + (r.min.x * k).round() as i32, y + (r.min.y * k).round() as i32, (r.width() * k).round() as i32, (r.height() * k).round() as i32), alpha),
                None => p.set(p.place, 0),
            }
        }
        (out.click, out.hidden)
    }
}
