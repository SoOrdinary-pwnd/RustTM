//! Real blurred glass behind the dock: a second window right below it that only shows Windows'
//! own blur of whatever is behind, cut to a rounded shape. Costs no drawing on our side (DWM
//! does it). Not available on Windows 10: the dock is then simply less see-through.

use windows::System::DispatcherQueueController;
use windows::UI::Composition::Desktop::DesktopWindowTarget;
use windows::UI::Composition::{CompositionRoundedRectangleGeometry, Compositor, SpriteVisual};
use windows::Win32::Foundation::{COLORREF, HWND};
use windows::Win32::Graphics::Dwm::{DWMWA_USE_HOSTBACKDROPBRUSH, DwmSetWindowAttribute};
use windows::Win32::System::WinRT::Composition::ICompositorDesktopInterop;
use windows::Win32::System::WinRT::{CreateDispatcherQueueController, DQTAT_COM_NONE, DQTYPE_THREAD_CURRENT, DispatcherQueueOptions};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DestroyWindow, LWA_ALPHA, SetLayeredWindowAttributes, WS_EX_LAYERED, SW_HIDE, SW_SHOWNOACTIVATE, SWP_NOACTIVATE, SetWindowPos, ShowWindow, WS_EX_NOACTIVATE,
    WS_EX_NOREDIRECTIONBITMAP, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_EX_TRANSPARENT, WS_POPUP,
};
use windows::core::{BOOL, Interface, PCWSTR, w};
use windows_numerics::Vector2;

pub struct Glass {
    hwnd: HWND,
    visual: SpriteVisual,
    shape: CompositionRoundedRectangleGeometry,
    _target: DesktopWindowTarget,
    _compositor: Compositor,
    /// Window position and size, and the shape in it, as last applied.
    win: (i32, i32, i32, i32),
    last: [f32; 6],
    shown: bool,
}

thread_local! {
    /// Composition needs one per thread, for as long as the thread lives.
    static QUEUE: std::cell::OnceCell<Option<DispatcherQueueController>> = const { std::cell::OnceCell::new() };
}

impl Glass {
    pub fn new(class: PCWSTR) -> Option<Self> {
        // The blur brush works on ordinary windows from Windows 11 on (build 22000).
        if !crate::sys::winutil::is_windows_11() {
            return None;
        }
        let ready = QUEUE.with(|q| {
            q.get_or_init(|| unsafe {
                CreateDispatcherQueueController(DispatcherQueueOptions {
                    dwSize: std::mem::size_of::<DispatcherQueueOptions>() as u32,
                    threadType: DQTYPE_THREAD_CURRENT,
                    apartmentType: DQTAT_COM_NONE,
                })
                .ok()
            })
            .is_some()
        });
        if !ready {
            return None;
        }
        unsafe {
            let inst = windows::Win32::System::LibraryLoader::GetModuleHandleW(None).ok()?;
            let hwnd = CreateWindowExW(
                // Layered + transparent: the mouse goes straight through to whatever is behind.
                WS_EX_NOREDIRECTIONBITMAP | WS_EX_LAYERED | WS_EX_TOOLWINDOW | WS_EX_TOPMOST | WS_EX_NOACTIVATE | WS_EX_TRANSPARENT,
                class,
                w!("RustTM Dock Glass"),
                WS_POPUP,
                0,
                0,
                1,
                1,
                None,
                None,
                Some(inst.into()),
                None,
            )
            .ok()?;
            let made = (|| -> windows::core::Result<Self> {
                SetLayeredWindowAttributes(hwnd, COLORREF(0), 255, LWA_ALPHA)?;
                let on = BOOL(1);
                DwmSetWindowAttribute(hwnd, DWMWA_USE_HOSTBACKDROPBRUSH, (&raw const on).cast(), 4)?;
                let c = Compositor::new()?;
                let target = c.cast::<ICompositorDesktopInterop>()?.CreateDesktopWindowTarget(hwnd, false)?;
                let visual = c.CreateSpriteVisual()?;
                visual.SetBrush(&c.CreateHostBackdropBrush()?)?;
                let shape = c.CreateRoundedRectangleGeometry()?;
                visual.SetClip(&c.CreateGeometricClipWithGeometry(&shape)?)?;
                target.SetRoot(&visual)?;
                Ok(Self {
                    hwnd,
                    visual,
                    shape,
                    _target: target,
                    _compositor: c,
                    win: (0, 0, 0, 0),
                    last: [f32::NAN; 6],
                    shown: false,
                })
            })();
            if made.is_err() {
                let _ = DestroyWindow(hwnd);
            }
            made.ok()
        }
    }

    pub fn hwnd(&self) -> HWND {
        self.hwnd
    }

    /// `win`: where the dock's own window is (pixels). `rect`: the glass inside it, left, top,
    /// width, height. Kept right below `above`.
    pub fn set(&mut self, above: HWND, win: (i32, i32, i32, i32), rect: [f32; 4], radius: f32, opacity: f32) {
        if win != self.win {
            self.win = win;
            unsafe {
                let _ = SetWindowPos(self.hwnd, Some(above), win.0, win.1, win.2, win.3, SWP_NOACTIVATE);
            }
        }
        let now = [rect[0], rect[1], rect[2], rect[3], radius, opacity];
        if now != self.last {
            self.last = now;
            let size = Vector2 { X: win.2 as f32, Y: win.3 as f32 };
            let _ = self.visual.SetSize(size);
            let _ = self.shape.SetOffset(Vector2 { X: rect[0], Y: rect[1] });
            let _ = self.shape.SetSize(Vector2 { X: rect[2].max(0.0), Y: rect[3].max(0.0) });
            let _ = self.shape.SetCornerRadius(Vector2 { X: radius, Y: radius });
            let _ = self.visual.SetOpacity(opacity.clamp(0.0, 1.0));
        }
        self.show(opacity > 0.01);
    }

    pub fn show(&mut self, on: bool) {
        if on != self.shown {
            self.shown = on;
            unsafe {
                let _ = ShowWindow(self.hwnd, if on { SW_SHOWNOACTIVATE } else { SW_HIDE });
            }
        }
    }

    /// Back right below the dock (topmost windows shuffle now and then).
    pub fn below(&self, above: HWND) {
        let (x, y, w, h) = self.win;
        unsafe {
            let _ = SetWindowPos(self.hwnd, Some(above), x, y, w, h, SWP_NOACTIVATE);
        }
    }
}

impl Drop for Glass {
    fn drop(&mut self) {
        unsafe {
            let _ = DestroyWindow(self.hwnd);
        }
    }
}
