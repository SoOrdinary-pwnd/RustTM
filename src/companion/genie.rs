//! The genie: windows pour out of their dock icon when they open, and back into it when they
//! are minimised.
//!
//! Runs on its own thread with its own GPU window over the screen, so nothing else RustTM does
//! can make it stutter. A picture of the window (or, for an app that is just starting, a glass
//! card with its icon) is drawn as ~100 rows whose shape the vertex shader works out for the
//! exact time of each frame. The GPU is only held while the dock is being used: everything is
//! released after half a minute without an animation.
//!
//! Pictures of minimised windows stay in memory only, at reduced size, and are dropped when the
//! window opens again or closes.

use std::collections::{HashMap, VecDeque};
use std::sync::Arc;
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::time::{Duration, Instant};

use windows::Win32::Foundation::{COLORREF, HMODULE, HWND, LPARAM, RECT, WPARAM};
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
pub type Image = Arc<(usize, usize, Vec<u8>)>;

/// What a starting app's card looks like.
#[derive(Clone)]
pub struct Card {
    /// The theme's gradient: top left, top right, bottom left, bottom right.
    pub grad: [[u8; 3]; 4],
    pub icon: Option<Image>,
    /// Pixels per point.
    pub scale: f32,
}

pub enum Cmd {
    /// The pointer is on the dock: get the GPU ready.
    Warm,
    /// An app was started: pour its card out of the icon into `to`.
    Launch { key: u64, icon: Area, to: Area, card: Card },
    /// …and its window is there now.
    Landed { key: u64, at: Area },
    Minimise { hwnd: isize, icon: Area },
    Restore { hwnd: isize, icon: Area, to: Area, card: Card },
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

const IDLE: Duration = Duration::from_secs(30);
const KEEP: usize = 6;
const POUR: f32 = 0.46;
/// How long a card waits for its window.
const WAIT: Duration = Duration::from_millis(1300);

struct Shot {
    w: usize,
    h: usize,
    /// BGRA
    px: Vec<u8>,
    at: Area,
}

fn run(rx: Receiver<Cmd>, class: PCWSTR, screen: RECT, below: HWND) {
    let mut gpu: Option<Gpu> = None;
    let mut failed = false;
    let mut shots: HashMap<isize, Shot> = HashMap::new();
    let mut order: Vec<isize> = Vec::new();
    let mut queue: VecDeque<Cmd> = VecDeque::new();
    loop {
        let cmd = match queue.pop_front() {
            Some(c) => c,
            None => {
                let idle = Instant::now();
                let r = loop {
                    if gpu.is_none() {
                        break rx.recv().map_err(|_| RecvTimeoutError::Disconnected);
                    }
                    // This thread has a window now: it must keep answering Windows.
                    pump();
                    match rx.recv_timeout(Duration::from_millis(60)) {
                        Err(RecvTimeoutError::Timeout) if idle.elapsed() < IDLE => {}
                        r => break r,
                    }
                };
                match r {
                    Ok(c) => c,
                    Err(RecvTimeoutError::Timeout) => {
                        gpu = None;
                        continue;
                    }
                    Err(RecvTimeoutError::Disconnected) => return,
                }
            }
        };
        if !matches!(cmd, Cmd::Forget(_) | Cmd::Landed { .. }) && gpu.is_none() && !failed {
            gpu = Gpu::new(class, screen).ok();
            // No usable GPU: windows then simply open and close.
            failed = gpu.is_none();
        }
        let more = Next { rx: &rx, queue: &mut queue };
        match cmd {
            Cmd::Warm | Cmd::Landed { .. } => {}
            Cmd::Forget(h) => {
                shots.remove(&h);
                order.retain(|x| *x != h);
            }
            Cmd::Minimise { hwnd, icon } => {
                let shot = gpu.is_some().then(|| shoot(hwnd)).flatten();
                let Some((g, shot)) = gpu.as_mut().zip(shot) else {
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
                        Then::Pour { from: 0.0, to: 1.0, at: shot.at, icon, key: None }
                    });
                if ok && wins::minimized(hwnd) {
                    order.retain(|x| *x != hwnd);
                    order.push(hwnd);
                    shots.insert(hwnd, shot);
                    if order.len() > KEEP {
                        shots.remove(&order.remove(0));
                    }
                } else if !wins::minimized(hwnd) {
                    minimise(hwnd);
                }
            }
            Cmd::Restore { hwnd, icon, to, card } => {
                let shot = shots.remove(&hwnd);
                order.retain(|x| *x != hwnd);
                let Some(g) = gpu.as_mut() else {
                    wins::activate(hwnd);
                    continue;
                };
                let (w, h, px, at) = match shot {
                    Some(s) => (s.w, s.h, s.px, s.at),
                    None => {
                        let (w, h, px) = card_picture(&card, to);
                        (w, h, px, to)
                    }
                };
                if g.picture(w, h, &px).is_ok() {
                    drop(px);
                    g.play(below, more, |_, step| match step {
                        0 => Then::Pour { from: 1.0, to: 0.0, at, icon, key: None },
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
                if wins::minimized(hwnd) {
                    wins::activate(hwnd);
                }
            }
            Cmd::Launch { key, icon, to, card } => {
                let Some(g) = gpu.as_mut() else { continue };
                let (w, h, px) = card_picture(&card, to);
                if g.picture(w, h, &px).is_ok() {
                    drop(px);
                    g.play(below, more, |_, step| match step {
                        0 => Then::Pour { from: 1.0, to: 0.0, at: to, icon, key: Some(key) },
                        1 => Then::Wait { key, at: to },
                        _ => Then::Stop,
                    });
                }
            }
        }
    }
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
        const PW_RENDERFULLCONTENT: u32 = 2;
        let ok = PrintWindow(hwnd, dc, PRINT_WINDOW_FLAGS(PW_RENDERFULLCONTENT)).as_bool() && !bits.is_null();
        let shot = ok.then(|| {
            let _ = GdiFlush();
            let src = std::slice::from_raw_parts(bits as *const u8, w as usize * h as usize * 4);
            let x0 = (at.left - full.left).clamp(0, w - 1) as usize;
            let y0 = (at.top - full.top).clamp(0, h - 1) as usize;
            let cw = (at.right - at.left).clamp(1, w - x0 as i32) as usize;
            let ch = (at.bottom - at.top).clamp(1, h - y0 as i32) as usize;
            let (w, h, px) = reduce(src, w as usize, (x0, y0, cw, ch));
            Shot { w, h, px, at: [at.left as f32, at.top as f32, cw as f32, ch as f32] }
        });
        SelectObject(dc, old);
        let _ = DeleteObject(bmp.into());
        let _ = DeleteDC(dc);
        shot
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

/// The glass card of an app that is starting (BGRA, half size).
fn card_picture(c: &Card, to: Area) -> (usize, usize, Vec<u8>) {
    let (w, h) = (((to[2] / 2.0) as usize).clamp(16, 2048), ((to[3] / 2.0) as usize).clamp(16, 2048));
    let mut px = Vec::with_capacity(w * h * 4);
    let g = c.grad.map(|c| c.map(|v| v as f32));
    for y in 0..h {
        let v = y as f32 / h as f32;
        for x in 0..w {
            let u = x as f32 / w as f32;
            let sheen = 14.0 * (1.0 - v * 2.0).max(0.0);
            for i in [2, 1, 0] {
                let top = g[0][i] + (g[1][i] - g[0][i]) * u;
                let bottom = g[2][i] + (g[3][i] - g[2][i]) * u;
                px.push((top + (bottom - top) * v + sheen).clamp(0.0, 255.0) as u8);
            }
            px.push(255);
        }
    }
    if let Some(icon) = &c.icon {
        let (iw, ih, rgba) = &**icon;
        let side = ((44.0 * c.scale) as usize).min(w.min(h) * 2 / 3).max(8);
        if *iw > 0 && *ih > 0 && rgba.len() >= iw * ih * 4 {
            let (ox, oy) = ((w - side) / 2, (h - side) / 2);
            for y in 0..side {
                for x in 0..side {
                    let q = sample(rgba, *iw, *ih, (x as f32 + 0.5) / side as f32, (y as f32 + 0.5) / side as f32);
                    let at = ((oy + y) * w + ox + x) * 4;
                    for i in 0..3 {
                        px[at + i] = (px[at + i] as f32 * (1.0 - q[3]) + q[2 - i] * q[3]) as u8;
                    }
                }
            }
        }
    }
    (w, h, px)
}

/// Bilinear sample of straight RGBA; alpha comes back as 0..1.
fn sample(px: &[u8], w: usize, h: usize, u: f32, v: f32) -> [f32; 4] {
    let (x, y) = ((u * w as f32 - 0.5).max(0.0), (v * h as f32 - 0.5).max(0.0));
    let (x0, y0) = ((x as usize).min(w - 1), (y as usize).min(h - 1));
    let (x1, y1) = ((x0 + 1).min(w - 1), (y0 + 1).min(h - 1));
    let (fx, fy) = (x.fract(), y.fract());
    let mut out = [0.0; 4];
    let mut sum = 0.0;
    for (xx, yy, k) in [(x0, y0, (1.0 - fx) * (1.0 - fy)), (x1, y0, fx * (1.0 - fy)), (x0, y1, (1.0 - fx) * fy), (x1, y1, fx * fy)] {
        let i = (yy * w + xx) * 4;
        let a = px[i + 3] as f32 / 255.0 * k;
        for c in 0..3 {
            out[c] += px[i + c] as f32 * a;
        }
        sum += a;
    }
    if sum > 0.0 {
        out[..3].iter_mut().for_each(|c| *c /= sum);
    }
    out[3] = sum;
    out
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
    /// `key`: the app whose window it is heading for, if that isn't there yet.
    Pour { from: f32, to: f32, at: Area, icon: Area, key: Option<u64> },
    /// Stay, then fade away.
    Fade { hold: f32, fade: f32, at: Area },
    /// Stay until the app's window is there, glide to it and fade.
    Wait { key: u64, at: Area },
    Stop,
}

struct Next<'a> {
    rx: &'a Receiver<Cmd>,
    queue: &'a mut VecDeque<Cmd>,
}

impl Next<'_> {
    /// Take in what was asked meanwhile. Returns where the awaited window appeared.
    fn poll(&mut self, key: Option<u64>) -> Option<Area> {
        self.queue.extend(self.rx.try_iter());
        let i = self.queue.iter().position(|c| matches!(c, Cmd::Landed { key: k, .. } if Some(*k) == key))?;
        match self.queue.remove(i) {
            Some(Cmd::Landed { at, .. }) => Some(at),
            _ => None,
        }
    }

    /// Someone is waiting: hurry.
    fn waiting(&self) -> bool {
        self.queue.iter().any(|c| matches!(c, Cmd::Launch { .. } | Cmd::Minimise { .. } | Cmd::Restore { .. }))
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
    scale: f32,
    _dcomp: (IDCompositionDevice, IDCompositionTarget, IDCompositionVisual),
}

fn compile(entry: PCSTR, model: PCSTR) -> windows::core::Result<ID3DBlob> {
    let mut code = None;
    unsafe {
        D3DCompile(SHADER.as_ptr().cast(), SHADER.len(), None, None, None, entry, model, D3DCOMPILE_OPTIMIZATION_LEVEL3, 0, &mut code, None)?;
    }
    code.ok_or_else(windows::core::Error::empty)
}

fn bytes(b: &ID3DBlob) -> &[u8] {
    unsafe { std::slice::from_raw_parts(b.GetBufferPointer() as *const u8, b.GetBufferSize()) }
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
            let (vs, ps) = (compile(s!("vs"), s!("vs_4_0"))?, compile(s!("ps"), s!("ps_4_0"))?);
            let (mut v, mut p) = (None, None);
            dev.CreateVertexShader(bytes(&vs), None, Some(&mut v))?;
            dev.CreatePixelShader(bytes(&ps), None, Some(&mut p))?;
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
                scale,
                _dcomp: (dc, target, visual),
            })
        }
    }

    /// Hand the picture to the GPU, with smaller versions for when it is squeezed.
    fn picture(&mut self, w: usize, h: usize, px: &[u8]) -> windows::core::Result<()> {
        self.view = None;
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
            self.view = Some(view);
        }
        Ok(())
    }

    /// Draw and show one frame; returns once the previous one is on screen (that paces the
    /// animation to the monitor). False = the GPU is gone (driver update, sleep).
    fn draw(&mut self, at: Area, icon: Area, t: f32, opacity: f32) -> bool {
        let shift = |a: Area| [a[0] - self.origin.0, a[1] - self.origin.1, a[2], a[3]];
        let c = Consts {
            win: shift(at),
            icon: shift(icon),
            screen: [self.size.0, self.size.1],
            t,
            // Melts into the icon at the very end.
            opacity: opacity * (1.0 - ((t - 0.88) / 0.12).clamp(0.0, 1.0)),
            radius: 9.0 * self.scale,
            rows: (ROWS - 1) as f32,
            pad: [0.0; 2],
        };
        unsafe {
            self.ctx.UpdateSubresource(&self.consts, 0, None, (&raw const c).cast(), 0, 0);
            // Flip-model swap chains unbind the target with every frame.
            self.ctx.OMSetRenderTargets(Some(&[self.target.clone()]), None);
            if let Some(t) = &self.target {
                self.ctx.ClearRenderTargetView(t, &[0.0; 4]);
            }
            self.ctx.PSSetShaderResources(0, Some(&[self.view.clone()]));
            if opacity > 0.0 {
                self.ctx.Draw(ROWS * 2, 0);
            }
            pump();
            self.swap.Present(1, DXGI_PRESENT(0)).is_ok()
        }
    }

    /// Run through the steps `plan` gives. Returns false when it had to stop early.
    fn play(&mut self, below: HWND, mut next: Next, mut plan: impl FnMut(&mut Self, usize) -> Then) -> bool {
        // An empty first frame, so nothing from last time flashes up.
        if !self.draw([0.0; 4], [0.0; 4], 0.0, 0.0) {
            return false;
        }
        unsafe {
            let _ = SetWindowPos(self.hwnd, Some(below), 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_SHOWWINDOW);
        }
        let mut ok = true;
        let mut landed = None;
        // Where a pour ended up.
        let mut here = [0.0; 4];
        let key = |t: &Then| if let Then::Wait { key, .. } = t { Some(*key) } else { None };
        // No animation has more steps than this: whatever a plan says, it ends.
        for n in 0..4 {
            let step = plan(self, n);
            let waits_for = key(&step);
            match step {
                Then::Stop => {
                    ok = n > 0;
                    break;
                }
                Then::Pour { from, to, mut at, icon, key } => {
                    let mut x = 0.0f32;
                    let mut last = Instant::now();
                    while x < 1.0 {
                        let now = Instant::now();
                        let there = next.poll(key);
                        landed = there.or(landed);
                        let speed = if next.waiting() { 2.5 } else { 1.0 };
                        // A hiccup of the PC slows it down for a moment instead of jumping.
                        let dt = now.duration_since(last).as_secs_f32().min(0.034);
                        x += dt / POUR * speed;
                        // The window is up already: bend towards where it really is.
                        if let Some(l) = landed {
                            let k = 1.0 - (-dt * 14.0).exp();
                            at = std::array::from_fn(|i| at[i] + (l[i] - at[i]) * k);
                            here = at;
                        }
                        last = now;
                        let e = ease(x.min(1.0));
                        if !self.draw(at, icon, from + (to - from) * e, 1.0) {
                            ok = false;
                            break;
                        }
                    }
                }
                Then::Fade { hold, fade, at } => ok = self.fade(at, at, hold, fade),
                Then::Wait { at, .. } => {
                    let until = Instant::now() + WAIT;
                    // Nothing moves: no frames either, just look now and then.
                    while landed.is_none() && Instant::now() < until && !next.waiting() {
                        landed = next.poll(waits_for);
                        if landed.is_none() {
                            std::thread::sleep(Duration::from_millis(8));
                        }
                    }
                    let at = if here[2] > 0.0 { here } else { at };
                    let to = landed.unwrap_or(at);
                    ok = self.fade(at, to, if landed.is_some() { 0.06 } else { 0.0 }, 0.20);
                }
            }
            if !ok {
                break;
            }
        }
        self.draw([0.0; 4], [0.0; 4], 0.0, 0.0);
        unsafe {
            let _ = ShowWindow(self.hwnd, SW_HIDE);
            self.ctx.PSSetShaderResources(0, Some(&[None]));
        }
        self.view = None;
        pump();
        ok
    }

    fn fade(&mut self, from: Area, to: Area, hold: f32, fade: f32) -> bool {
        let start = Instant::now();
        loop {
            let t = start.elapsed().as_secs_f32();
            let m = ease((t / (hold + fade)).min(1.0));
            let at = std::array::from_fn(|i| from[i] + (to[i] - from[i]) * m);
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
    fn card_survives_any_size() {
        let icon = Some(Arc::new((2, 2, vec![255u8; 16])));
        let c = Card { grad: [[10, 20, 30]; 4], icon, scale: 1.5 };
        for to in [[0.0, 0.0, 1.0, 1.0], [0.0, 0.0, 9000.0, 40.0], [0.0, 0.0, 1200.0, 800.0]] {
            let (w, h, px) = card_picture(&c, to);
            assert_eq!(px.len(), w * h * 4);
        }
    }
}
