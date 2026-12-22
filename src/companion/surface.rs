//! A borderless, always-on-top, never-focused window that shows an egui UI rendered on the
//! CPU (see `raster.rs`) as a per-pixel-alpha layered window.
//!
//! Frames are drawn only when asked: on input, when the data shown changes, or while
//! something animates (then once per vblank, paced by the host's [`super::pacer::Pacer`]).
//! Only the parts of the picture that changed are redrawn and handed to Windows
//! (`UpdateLayeredWindowIndirect` with a dirty rectangle). Pixels are rendered straight into
//! the window's DIB section — no extra copy.

use std::ffi::c_void;
use std::time::{Duration, Instant};

use egui::{CursorIcon, Event, PointerButton, Pos2, ViewportId, pos2, vec2};
use windows::Win32::Foundation::{HWND, POINT, RECT, SIZE};
use windows::Win32::Graphics::Dwm::{DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_DONOTROUND, DwmSetWindowAttribute};
use windows::Win32::Graphics::Gdi::{
    AC_SRC_ALPHA, AC_SRC_OVER, BI_RGB, BITMAPINFO, BITMAPINFOHEADER, BLENDFUNCTION, CreateCompatibleDC, CreateDIBSection,
    DIB_RGB_COLORS, DeleteDC, DeleteObject, GetMonitorInfoW, HBITMAP, HDC, HGDIOBJ, HMONITOR, MONITORINFO, MONITORINFOEXW,
    SelectObject,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DestroyWindow, HWND_TOPMOST, SW_HIDE, SW_SHOWNOACTIVATE, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE,
    SetWindowPos, ShowWindow, UPDATELAYEREDWINDOWINFO, ULW_ALPHA, UpdateLayeredWindowIndirect, WS_EX_LAYERED, WS_EX_NOACTIVATE,
    WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_POPUP,
};
use windows::core::PCWSTR;

use super::raster::{IRect, Raster, Target, Textures};

#[link(name = "shcore")]
unsafe extern "system" {
    fn GetDpiForMonitor(hmon: HMONITOR, kind: i32, x: *mut u32, y: *mut u32) -> windows::core::HRESULT;
}

/// Effective DPI scale of a monitor (1.0 = 96 DPI).
pub fn monitor_scale(mon: HMONITOR) -> f32 {
    let (mut x, mut y) = (96u32, 96u32);
    let ok = unsafe { GetDpiForMonitor(mon, 0, &mut x, &mut y) }.is_ok();
    if ok && x > 0 { x as f32 / 96.0 } else { 1.0 }
}

pub fn monitor_info(mon: HMONITOR) -> (RECT, RECT) {
    let mut mi = MONITORINFO { cbSize: std::mem::size_of::<MONITORINFO>() as u32, ..Default::default() };
    if unsafe { GetMonitorInfoW(mon, &mut mi) }.as_bool() {
        (mi.rcMonitor, mi.rcWork)
    } else {
        let r = RECT { left: 0, top: 0, right: 1920, bottom: 1080 };
        (r, r)
    }
}

/// Device name of a monitor (`\\.\DISPLAY1`), used to remember positions per monitor.
pub fn monitor_name(mon: HMONITOR) -> String {
    let mut mi = MONITORINFOEXW::default();
    mi.monitorInfo.cbSize = std::mem::size_of::<MONITORINFOEXW>() as u32;
    if unsafe { GetMonitorInfoW(mon, &mut mi.monitorInfo) }.as_bool() {
        let end = mi.szDevice.iter().position(|&c| c == 0).unwrap_or(mi.szDevice.len());
        String::from_utf16_lossy(&mi.szDevice[..end])
    } else {
        String::new()
    }
}

struct Dib {
    hdc: HDC,
    bmp: HBITMAP,
    old: HGDIOBJ,
    bits: *mut u32,
    w: usize,
    h: usize,
}

impl Dib {
    fn new(w: usize, h: usize) -> Option<Self> {
        unsafe {
            let hdc = CreateCompatibleDC(None);
            if hdc.is_invalid() {
                return None;
            }
            let bmi = BITMAPINFO {
                bmiHeader: BITMAPINFOHEADER {
                    biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                    biWidth: w as i32,
                    biHeight: -(h as i32), // top-down
                    biPlanes: 1,
                    biBitCount: 32,
                    biCompression: BI_RGB.0,
                    ..Default::default()
                },
                ..Default::default()
            };
            let mut bits: *mut c_void = std::ptr::null_mut();
            let Ok(bmp) = CreateDIBSection(Some(hdc), &bmi, DIB_RGB_COLORS, &mut bits, None, 0) else {
                let _ = DeleteDC(hdc);
                return None;
            };
            if bits.is_null() {
                let _ = DeleteObject(bmp.into());
                let _ = DeleteDC(hdc);
                return None;
            }
            let old = SelectObject(hdc, bmp.into());
            // A fresh DIB section is zero-filled (fully transparent).
            Some(Self { hdc, bmp, old, bits: bits.cast(), w, h })
        }
    }

    fn pixels(&mut self) -> &mut [u32] {
        // SAFETY: the section holds w × h 32-bit pixels and lives as long as `self`.
        unsafe { std::slice::from_raw_parts_mut(self.bits, self.w * self.h) }
    }
}

impl Drop for Dib {
    fn drop(&mut self) {
        unsafe {
            SelectObject(self.hdc, self.old);
            let _ = DeleteObject(self.bmp.into());
            let _ = DeleteDC(self.hdc);
        }
    }
}

/// This many seconds from now; "never" (infinite, or not a number) is a day.
pub fn after(secs: f64) -> Instant {
    Instant::now() + Duration::from_secs_f64(if secs.is_finite() { secs.clamp(0.005, 86400.0) } else { 86400.0 })
}

pub struct Surface {
    pub hwnd: HWND,
    pub ctx: egui::Context,
    textures: Textures,
    raster: Raster,
    dib: Option<Dib>,
    /// Pixels per point.
    pub scale: f32,
    /// Window position and size in physical pixels (applied at the next present).
    pub pos: (i32, i32),
    pub size: (i32, i32),
    /// What Windows currently shows.
    presented: Option<((i32, i32), (i32, i32))>,
    /// Opacity of the whole window (appearing / leaving), and as last presented.
    pub alpha: u8,
    presented_alpha: u8,
    /// Vertical offset while appearing / leaving (physical pixels).
    pub nudge: i32,
    events: Vec<Event>,
    start: Instant,
    /// When the next frame is wanted (`None` = nothing scheduled).
    pub due: Option<Instant>,
    /// Frames are at least this far apart (≈ one refresh period), however fast input comes.
    pub min_gap: Duration,
    last_paint: Option<Instant>,
    pub cursor: CursorIcon,
    pub shown: bool,
    /// Cursor offset from the window origin while the user drags the window (mini monitor).
    pub drag: Option<(i32, i32)>,
    pub cjk: bool,
    /// Mouse goes straight through to the window below (over a game being played).
    click_through: bool,
}

impl Surface {
    /// Create the (hidden) window. `size` is in points; it is scaled by `scale`.
    pub fn new(class: PCWSTR, title: PCWSTR, pos: (i32, i32), size: egui::Vec2, scale: f32) -> Option<Self> {
        let (w, h) = ((size.x * scale).round() as i32, (size.y * scale).round() as i32);
        let hinst = unsafe { windows::Win32::System::LibraryLoader::GetModuleHandleW(None) }.ok()?;
        let hwnd = unsafe {
            CreateWindowExW(
                WS_EX_LAYERED | WS_EX_TOOLWINDOW | WS_EX_TOPMOST | WS_EX_NOACTIVATE,
                class,
                title,
                WS_POPUP,
                pos.0,
                pos.1,
                w,
                h,
                None,
                None,
                Some(hinst.into()),
                None,
            )
        }
        .ok()?;
        // Our own pixels are already rounded; keep Windows 11 from clipping them again.
        unsafe {
            let pref = DWMWCP_DONOTROUND;
            let _ = DwmSetWindowAttribute(
                hwnd,
                DWMWA_WINDOW_CORNER_PREFERENCE,
                &pref as *const _ as *const c_void,
                std::mem::size_of_val(&pref) as u32,
            );
        }
        let ctx = egui::Context::default();
        ctx.set_fonts(super::fonts::definitions(false));
        ctx.options_mut(|o| {
            o.theme_preference = egui::ThemePreference::Dark;
        });
        // Glyphs on whole pixels: crisper, like native Windows text.
        ctx.all_styles_mut(|s| s.visuals.text_options.subpixel_binning = false);
        Some(Self {
            hwnd,
            ctx,
            textures: Textures::default(),
            raster: Raster::default(),
            dib: None,
            scale,
            pos,
            size: (w, h),
            presented: None,
            alpha: 255,
            presented_alpha: 255,
            nudge: 0,
            events: Vec::new(),
            start: Instant::now(),
            due: None,
            min_gap: Duration::from_millis(4),
            last_paint: None,
            cursor: CursorIcon::Default,
            shown: false,
            drag: None,
            cjk: false,
            click_through: false,
        })
    }

    pub fn show(&mut self) {
        if !self.shown {
            self.shown = true;
            self.raster.invalidate();
            unsafe {
                let _ = ShowWindow(self.hwnd, SW_SHOWNOACTIVATE);
            }
            self.topmost();
            self.request(Instant::now());
        }
    }

    pub fn hide(&mut self) {
        if self.shown {
            self.shown = false;
            self.events.push(Event::PointerGone);
            unsafe {
                let _ = ShowWindow(self.hwnd, SW_HIDE);
            }
            self.due = None;
            // Nothing is drawn while hidden: drop the pixel buffers too.
            self.dib = None;
            self.presented = None;
            self.raster.release();
        }
    }

    /// Let clicks and mouse moves pass through to the window underneath (a game being played),
    /// so the island never takes a shot or a camera turn.
    pub fn set_click_through(&mut self, on: bool) {
        if self.click_through == on {
            return;
        }
        self.click_through = on;
        unsafe {
            use windows::Win32::UI::WindowsAndMessaging::{GWL_EXSTYLE, GetWindowLongPtrW, SetWindowLongPtrW, WS_EX_TRANSPARENT};
            let ex = GetWindowLongPtrW(self.hwnd, GWL_EXSTYLE);
            let t = WS_EX_TRANSPARENT.0 as isize;
            SetWindowLongPtrW(self.hwnd, GWL_EXSTYLE, if on { ex | t } else { ex & !t });
        }
        if on {
            self.events.push(Event::PointerGone);
            self.request(Instant::now());
        }
    }

    pub fn click_through(&self) -> bool {
        self.click_through
    }

    pub fn topmost(&self) {
        unsafe {
            let _ = SetWindowPos(self.hwnd, Some(HWND_TOPMOST), 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE);
        }
    }

    /// Move right away (no repaint needed).
    pub fn move_to(&mut self, x: i32, y: i32) {
        self.pos = (x, y);
        if let Some((p, _)) = self.presented.as_mut() {
            *p = (x, y);
        }
        unsafe {
            let _ = SetWindowPos(self.hwnd, Some(HWND_TOPMOST), x, y, 0, 0, SWP_NOSIZE | SWP_NOACTIVATE);
        }
    }

    /// Position and size (physical pixels) for the next frame.
    pub fn set_geometry(&mut self, pos: (i32, i32), size: (i32, i32)) {
        self.pos = pos;
        self.size = (size.0.max(1), size.1.max(1));
    }

    /// Ask for a frame at `at` (the earliest request wins).
    pub fn request(&mut self, at: Instant) {
        let at = self.last_paint.map_or(at, |l| at.max(l + self.min_gap));
        if self.shown && self.due.is_none_or(|d| at < d) {
            self.due = Some(at);
        }
    }

    fn to_points(&self, x: i32, y: i32) -> Pos2 {
        pos2(x as f32 / self.scale, y as f32 / self.scale)
    }

    pub fn mouse_move(&mut self, x: i32, y: i32) {
        self.events.push(Event::PointerMoved(self.to_points(x, y)));
        self.request(Instant::now());
    }

    pub fn mouse_button(&mut self, x: i32, y: i32, button: PointerButton, pressed: bool) {
        let pos = self.to_points(x, y);
        self.events.push(Event::PointerMoved(pos));
        self.events.push(Event::PointerButton { pos, button, pressed, modifiers: Default::default() });
        self.request(Instant::now());
    }

    pub fn mouse_leave(&mut self) {
        self.events.push(Event::PointerGone);
        self.request(Instant::now());
    }

    /// Run one egui frame for display time `at` and present what changed. Returns what the UI
    /// closure returned. egui's own repaint requests (hover fades …) are scheduled here.
    pub fn paint<R>(&mut self, at: Instant, mut ui_fn: impl FnMut(&mut egui::Ui) -> R) -> Option<R> {
        self.due = None;
        self.last_paint = Some(Instant::now());
        let (w, h) = (self.size.0.max(1) as usize, self.size.1.max(1) as usize);
        let mut raw = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(Pos2::ZERO, vec2(w as f32, h as f32) / self.scale)),
            time: Some(at.saturating_duration_since(self.start).as_secs_f64()),
            focused: false,
            events: std::mem::take(&mut self.events),
            max_texture_side: Some(4096),
            ..Default::default()
        };
        raw.viewports.entry(ViewportId::ROOT).or_default().native_pixels_per_point = Some(self.scale);
        let mut result = None;
        let out = self.ctx.run_ui(raw, |ui| {
            result = Some(ui_fn(ui));
        });
        let replaced = self.textures.set(&out.textures_delta);
        let prims = self.ctx.tessellate(out.shapes, out.pixels_per_point);
        let mut full = replaced;
        if self.dib.as_ref().is_none_or(|d| d.w != w || d.h != h) {
            self.dib = Dib::new(w, h);
            full = true;
        }
        let dirty = self.raster.damage(&prims, out.pixels_per_point, w, h, full);
        if let Some(dib) = self.dib.as_mut() {
            let mut t = Target { px: dib.pixels(), w, h };
            self.raster.render(&mut t, &prims, &self.textures, out.pixels_per_point, &dirty);
        }
        drop(prims);
        self.textures.free(out.textures_delta);
        self.cursor = out.platform_output.cursor_icon;
        let bounds = dirty.iter().fold(IRect::default(), |a, r| a.union(r));
        self.present(bounds, full);
        let delay = out.viewport_output.get(&ViewportId::ROOT).map(|v| v.repaint_delay).unwrap_or(Duration::MAX);
        if delay < Duration::from_secs(24 * 3600) {
            self.request(Instant::now() + delay);
        }
        result
    }

    fn present(&mut self, dirty: IRect, full: bool) {
        let Some(dib) = &self.dib else { return };
        let (w, h) = (dib.w as i32, dib.h as i32);
        let pos = (self.pos.0, self.pos.1 + self.nudge);
        let geometry = (pos, (w, h));
        let moved = self.presented != Some(geometry) || self.presented_alpha != self.alpha;
        if dirty.is_empty() && !moved {
            return;
        }
        let dst = POINT { x: pos.0, y: pos.1 };
        let size = SIZE { cx: w, cy: h };
        let src = POINT { x: 0, y: 0 };
        let blend = BLENDFUNCTION {
            BlendOp: AC_SRC_OVER as u8,
            BlendFlags: 0,
            SourceConstantAlpha: self.alpha,
            AlphaFormat: AC_SRC_ALPHA as u8,
        };
        // A resized window needs all of its pixels; otherwise just the changed rectangle.
        let resized = self.presented.is_none_or(|(_, s)| s != (w, h));
        let rect = if full || resized || dirty.is_empty() {
            RECT { left: 0, top: 0, right: w, bottom: h }
        } else {
            RECT { left: dirty.x0, top: dirty.y0, right: dirty.x1, bottom: dirty.y1 }
        };
        let info = UPDATELAYEREDWINDOWINFO {
            cbSize: std::mem::size_of::<UPDATELAYEREDWINDOWINFO>() as u32,
            hdcDst: HDC::default(),
            pptDst: &dst,
            psize: &size,
            hdcSrc: dib.hdc,
            pptSrc: &src,
            crKey: windows::Win32::Foundation::COLORREF(0),
            pblend: &blend,
            dwFlags: ULW_ALPHA,
            prcDirty: &rect,
        };
        let ok = unsafe { UpdateLayeredWindowIndirect(self.hwnd, &info) }.as_bool();
        if ok {
            self.presented = Some(geometry);
            self.presented_alpha = self.alpha;
        } else {
            // Try again in full next time.
            self.presented = None;
            self.raster.invalidate();
        }
    }
}

impl Drop for Surface {
    fn drop(&mut self) {
        self.dib = None;
        unsafe {
            let _ = DestroyWindow(self.hwnd);
        }
    }
}
