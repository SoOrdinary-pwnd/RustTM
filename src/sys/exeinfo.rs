//! Friendly names (FileDescription) and icons for executables, used by the
//! Processes page. Everything is read on one worker thread and cached by path;
//! callers never block: they get "pending" until the worker has the answer.

use std::collections::{HashMap, VecDeque};
use std::ffi::c_void;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex, OnceLock};

use windows::Win32::Graphics::Gdi::{
    BI_RGB, BITMAP, BITMAPINFO, BITMAPINFOHEADER, DIB_RGB_COLORS, DeleteObject, GetDC, GetDIBits, GetObjectW,
    HBITMAP, HGDIOBJ, ReleaseDC,
};
use windows::Win32::Storage::FileSystem::{
    FILE_FLAGS_AND_ATTRIBUTES, GetFileVersionInfoSizeW, GetFileVersionInfoW, VerQueryValueW,
};
use windows::Win32::System::Com::{COINIT_APARTMENTTHREADED, CoInitializeEx};
use windows::Win32::UI::Shell::{SHFILEINFOW, SHGFI_ICON, SHGFI_SMALLICON, SHGetFileInfoW};
use windows::Win32::UI::WindowsAndMessaging::{DestroyIcon, GetIconInfo, HICON, ICONINFO, PrivateExtractIconsW};
use windows::core::{HSTRING, PCWSTR};

/// Icon edge in pixels. Drawn at 16 logical px: 20 px is pixel-exact at 125 % scaling and
/// still crisp at 100–150 %, at under half the memory of 32 px icons.
pub const ICON_PX: i32 = 20;

pub enum Icon {
    Pending,
    Missing,
    Ready(Arc<egui::ColorImage>),
}

#[derive(Default)]
struct Inner {
    desc: HashMap<PathBuf, Option<Arc<str>>>,
    icons: HashMap<PathBuf, Option<Arc<egui::ColorImage>>>,
    desc_q: VecDeque<PathBuf>,
    icon_q: VecDeque<PathBuf>,
    queued_desc: std::collections::HashSet<PathBuf>,
    queued_icon: std::collections::HashSet<PathBuf>,
}

struct Service {
    inner: Mutex<Inner>,
    cv: Condvar,
    ctx: Mutex<Option<egui::Context>>,
}

fn svc() -> &'static Service {
    static S: OnceLock<Service> = OnceLock::new();
    S.get_or_init(|| {
        let s = Service { inner: Mutex::new(Inner::default()), cv: Condvar::new(), ctx: Mutex::new(None) };
        let _ = std::thread::Builder::new().name("exeinfo".into()).spawn(worker);
        s
    })
}

/// Give the worker a context so it can repaint when icons arrive.
pub fn set_ctx(ctx: &egui::Context) {
    if let Ok(mut c) = svc().ctx.lock() {
        *c = Some(ctx.clone());
    }
}

/// `Some(Some(desc))` known, `Some(None)` no description, `None` pending.
pub fn description(path: &Path) -> Option<Option<Arc<str>>> {
    let s = svc();
    let mut g = s.inner.lock().ok()?;
    if let Some(d) = g.desc.get(path) {
        return Some(d.clone());
    }
    if g.queued_desc.insert(path.to_path_buf()) {
        g.desc_q.push_back(path.to_path_buf());
        s.cv.notify_one();
    }
    None
}

pub fn icon(path: &Path) -> Icon {
    let s = svc();
    let Ok(mut g) = s.inner.lock() else { return Icon::Missing };
    match g.icons.get(path) {
        Some(Some(img)) => Icon::Ready(img.clone()),
        Some(None) => Icon::Missing,
        None => {
            if g.queued_icon.insert(path.to_path_buf()) {
                g.icon_q.push_back(path.to_path_buf());
                s.cv.notify_one();
            }
            Icon::Pending
        }
    }
}

/// Drop the cached image of an exe once the UI has made a texture of it. Asking for the
/// icon again later simply extracts it again.
pub fn forget_icon(path: &Path) {
    if let Ok(mut g) = svc().inner.lock() {
        g.icons.remove(path);
    }
}

enum Job {
    Desc(PathBuf),
    Icon(PathBuf),
}

fn worker() {
    // Shell icon APIs want COM on the calling thread.
    unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
    }
    // Wait until the OnceLock is initialised (spawned from inside get_or_init).
    std::thread::sleep(std::time::Duration::from_millis(50));
    let s = svc();
    let mut icons_since_repaint = 0;
    loop {
        let job = {
            let Ok(mut g) = s.inner.lock() else { return };
            loop {
                if let Some(p) = g.desc_q.pop_front() {
                    break Job::Desc(p);
                }
                if let Some(p) = g.icon_q.pop_front() {
                    break Job::Icon(p);
                }
                if icons_since_repaint > 0 {
                    icons_since_repaint = 0;
                    if let Ok(c) = s.ctx.lock()
                        && let Some(c) = c.as_ref()
                    {
                        c.request_repaint();
                    }
                }
                g = match s.cv.wait(g) {
                    Ok(g) => g,
                    Err(_) => return,
                };
            }
        };
        match job {
            Job::Desc(p) => {
                let d = file_description(&p).map(Arc::from);
                if let Ok(mut g) = s.inner.lock() {
                    g.queued_desc.remove(&p);
                    g.desc.insert(p, d);
                }
            }
            Job::Icon(p) => {
                let img = exe_icon(&p).map(Arc::new);
                if let Ok(mut g) = s.inner.lock() {
                    g.queued_icon.remove(&p);
                    g.icons.insert(p, img);
                }
                icons_since_repaint += 1;
                if icons_since_repaint >= 24 {
                    icons_since_repaint = 0;
                    if let Ok(c) = s.ctx.lock()
                        && let Some(c) = c.as_ref()
                    {
                        c.request_repaint();
                    }
                }
            }
        }
    }
}

// ---------- version info ----------

fn query_string(block: &[u8], sub: &str) -> Option<String> {
    let mut ptr: *mut c_void = std::ptr::null_mut();
    let mut len = 0u32;
    let ok = unsafe { VerQueryValueW(block.as_ptr() as *const c_void, &HSTRING::from(sub), &mut ptr, &mut len) };
    if !ok.as_bool() || ptr.is_null() || len == 0 {
        return None;
    }
    let s = unsafe { std::slice::from_raw_parts(ptr as *const u16, len as usize) };
    let end = s.iter().position(|&c| c == 0).unwrap_or(s.len());
    let out = String::from_utf16_lossy(&s[..end]).trim().to_string();
    (!out.is_empty()).then_some(out)
}

/// The exe's FileDescription (what Task Manager shows), or ProductName.
pub fn file_description(path: &Path) -> Option<String> {
    let wide = HSTRING::from(path.as_os_str());
    let size = unsafe { GetFileVersionInfoSizeW(&wide, None) };
    if size == 0 {
        return None;
    }
    let mut buf = vec![0u8; size as usize];
    unsafe { GetFileVersionInfoW(&wide, None, size, buf.as_mut_ptr() as *mut c_void) }.ok()?;

    let mut langs: Vec<(u16, u16)> = Vec::new();
    let mut ptr: *mut c_void = std::ptr::null_mut();
    let mut len = 0u32;
    let ok = unsafe {
        VerQueryValueW(buf.as_ptr() as *const c_void, &HSTRING::from(r"\VarFileInfo\Translation"), &mut ptr, &mut len)
    };
    if ok.as_bool() && !ptr.is_null() {
        let n = len as usize / 4;
        let pairs = unsafe { std::slice::from_raw_parts(ptr as *const u16, n * 2) };
        for c in pairs.chunks_exact(2) {
            langs.push((c[0], c[1]));
        }
    }
    langs.extend([(0x0409, 0x04B0), (0x0409, 0x04E4), (0x0000, 0x04B0)]);
    for key in ["FileDescription", "ProductName"] {
        for (l, cp) in &langs {
            if let Some(v) = query_string(&buf, &format!(r"\StringFileInfo\{l:04x}{cp:04x}\{key}")) {
                return Some(v);
            }
        }
    }
    None
}

// ---------- icons ----------

fn exe_icon(path: &Path) -> Option<egui::ColorImage> {
    let s: Vec<u16> = path.as_os_str().encode_wide_vec();
    let mut hicon = None;
    if s.len() < 260 {
        let mut name = [0u16; 260];
        name[..s.len()].copy_from_slice(&s);
        let mut icons = [HICON::default(); 1];
        let mut id = 0u32;
        let n = unsafe { PrivateExtractIconsW(&name, 0, ICON_PX, ICON_PX, Some(&mut icons), Some(&mut id), 0) };
        if n > 0 && n != u32::MAX && !icons[0].is_invalid() {
            hicon = Some(icons[0]);
        }
    }
    if hicon.is_none() {
        // No icon resource: ask the shell (gives the generic application icon).
        let mut info = SHFILEINFOW::default();
        let wide = HSTRING::from(path.as_os_str());
        let r = unsafe {
            SHGetFileInfoW(
                PCWSTR(wide.as_ptr()),
                FILE_FLAGS_AND_ATTRIBUTES(0),
                Some(&mut info),
                std::mem::size_of::<SHFILEINFOW>() as u32,
                SHGFI_ICON | SHGFI_SMALLICON,
            )
        };
        if r != 0 && !info.hIcon.is_invalid() {
            hicon = Some(info.hIcon);
        }
    }
    let hicon = hicon?;
    let img = icon_to_rgba(hicon);
    unsafe {
        let _ = DestroyIcon(hicon);
    }
    img
}

trait EncodeWideVec {
    fn encode_wide_vec(&self) -> Vec<u16>;
}
impl EncodeWideVec for std::ffi::OsStr {
    fn encode_wide_vec(&self) -> Vec<u16> {
        use std::os::windows::ffi::OsStrExt;
        self.encode_wide().collect()
    }
}

fn bitmap_pixels(hbm: HBITMAP, w: i32, h: i32) -> Option<Vec<u8>> {
    let mut bmi = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: w,
            biHeight: -h, // top-down
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            ..Default::default()
        },
        ..Default::default()
    };
    let mut px = vec![0u8; (w * h * 4) as usize];
    unsafe {
        let dc = GetDC(None);
        let lines = GetDIBits(dc, hbm, 0, h as u32, Some(px.as_mut_ptr() as *mut c_void), &mut bmi, DIB_RGB_COLORS);
        ReleaseDC(None, dc);
        (lines == h).then_some(px)
    }
}

fn icon_to_rgba(hicon: HICON) -> Option<egui::ColorImage> {
    let mut ii = ICONINFO::default();
    unsafe { GetIconInfo(hicon, &mut ii) }.ok()?;
    let color = ii.hbmColor;
    let mask = ii.hbmMask;
    let result = (|| {
        if color.is_invalid() {
            return None; // monochrome icon: not worth supporting
        }
        let mut bm = BITMAP::default();
        let got = unsafe {
            GetObjectW(HGDIOBJ(color.0), std::mem::size_of::<BITMAP>() as i32, Some(&mut bm as *mut _ as *mut c_void))
        };
        if got == 0 || bm.bmWidth <= 0 || bm.bmHeight <= 0 || bm.bmWidth > 256 || bm.bmHeight > 256 {
            return None;
        }
        let (w, h) = (bm.bmWidth, bm.bmHeight);
        let mut px = bitmap_pixels(color, w, h)?;
        let has_alpha = px.chunks_exact(4).any(|c| c[3] != 0);
        if !has_alpha {
            // Old-style icon: alpha comes from the AND mask (white = transparent).
            let m = if mask.is_invalid() { None } else { bitmap_pixels(mask, w, h) };
            for (i, c) in px.chunks_exact_mut(4).enumerate() {
                let transparent = m.as_ref().is_some_and(|m| m[i * 4] != 0);
                c[3] = if transparent { 0 } else { 255 };
            }
        }
        // BGRA -> RGBA
        for c in px.chunks_exact_mut(4) {
            c.swap(0, 2);
        }
        Some(egui::ColorImage::from_rgba_unmultiplied([w as usize, h as usize], &px))
    })();
    unsafe {
        if !color.is_invalid() {
            let _ = DeleteObject(HGDIOBJ(color.0));
        }
        if !mask.is_invalid() {
            let _ = DeleteObject(HGDIOBJ(mask.0));
        }
    }
    result
}
