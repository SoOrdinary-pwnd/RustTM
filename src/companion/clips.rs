//! Clipboard history for the island: text, links, colours, pictures and files. Kept in memory
//! only, except pinned text, which is stored encrypted for this Windows user (DPAPI).
//! Anything an app marks as private (password managers do) is never recorded.

use std::path::PathBuf;
use std::sync::mpsc::{Sender, channel};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use windows::Win32::Foundation::{GlobalFree, HANDLE, HGLOBAL, HLOCAL, HWND, LocalFree};
use windows::Win32::Security::Cryptography::{CRYPT_INTEGER_BLOB, CryptProtectData, CryptUnprotectData};
use windows::Win32::System::DataExchange::{
    CloseClipboard, EmptyClipboard, GetClipboardData, GetClipboardSequenceNumber, IsClipboardFormatAvailable, OpenClipboard,
    RegisterClipboardFormatW, SetClipboardData,
};
use windows::Win32::System::Memory::{GMEM_MOVEABLE, GlobalAlloc, GlobalLock, GlobalSize, GlobalUnlock};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    INPUT, INPUT_0, INPUT_KEYBOARD, KEYBD_EVENT_FLAGS, KEYBDINPUT, KEYEVENTF_KEYUP, SendInput, VIRTUAL_KEY, VK_CONTROL, VK_V,
};
use windows::Win32::UI::Shell::{DragQueryFileW, HDROP};
use windows::core::{PCWSTR, w};

use super::hub::ClipKind;

const CF_DIB: u32 = 8;
const CF_UNICODETEXT: u32 = 13;
const CF_HDROP: u32 = 15;
/// Unpinned entries kept, and the most memory the pictures among them may use.
const MAX_CLIPS: usize = 60;
const MAX_IMAGE_BYTES: usize = 32 << 20;
/// Largest picture read from the clipboard (uncompressed; 8K is 127 MB).
const MAX_DIB: usize = 160 << 20;
const MAX_TEXT: usize = 2 << 20;
/// Thumbnail size (pixels, square).
pub const THUMB: usize = 96;

#[derive(Clone)]
pub enum Data {
    Text(Arc<str>),
    /// PNG: a screenshot takes about 1 MB instead of 15.
    Image(Arc<Vec<u8>>),
    Files(Arc<Vec<PathBuf>>),
}

#[derive(Clone)]
pub struct Clip {
    pub id: u64,
    hash: u64,
    pub kind: ClipKind,
    pub preview: String,
    pub data: Data,
    pub pinned: bool,
    pub at: Instant,
    /// Straight RGBA, `THUMB` × `THUMB`.
    pub thumb: Option<Arc<Vec<u8>>>,
}

pub enum ClipCmd {
    /// The clipboard changed.
    Changed,
    Enable(bool),
    Copy(u64),
    Paste(u64),
    /// Put this text on the clipboard (calculator result, picked colour).
    SetText(String),
    /// The same for a password: kept out of every clipboard history.
    SetSecret(String),
    Pin(u64),
    Delete(u64),
    Clear,
}

pub type Clips = Arc<Mutex<Vec<Clip>>>;

pub fn spawn(host: isize, enabled: bool, clips: Clips, notify: impl Fn() + Send + 'static, note: impl Fn(String) + Send + 'static) -> Sender<ClipCmd> {
    let (tx, rx) = channel();
    let _ = std::thread::Builder::new().name("companion-clipboard".into()).spawn(move || {
        let mut w = Worker { host: HWND(host as *mut _), clips, on: enabled, next: 1, own: 0 };
        if enabled {
            w.load_pins();
        }
        while let Ok(cmd) = rx.recv() {
            match cmd {
                ClipCmd::Changed => {
                    if !w.on || unsafe { GetClipboardSequenceNumber() } == w.own {
                        continue;
                    }
                    // Apps often write several formats one after the other.
                    std::thread::sleep(Duration::from_millis(60));
                    w.record();
                }
                ClipCmd::Enable(on) => {
                    if on != w.on {
                        w.on = on;
                        if let Ok(mut c) = w.clips.lock() {
                            c.clear();
                        }
                        if on {
                            w.load_pins();
                        }
                    }
                }
                ClipCmd::Copy(id) => note(if w.put(id) { "Copied".into() } else { "Another app is using the clipboard, try again".into() }),
                ClipCmd::Paste(id) => {
                    if w.put(id) {
                        // The island never takes the focus, so this lands in the app in use.
                        std::thread::sleep(Duration::from_millis(40));
                        send_keys(&[VK_CONTROL, VK_V]);
                        note("Pasted".into());
                    } else {
                        note("Another app is using the clipboard, try again".into());
                    }
                }
                ClipCmd::SetText(t) => {
                    if let Some(_g) = open(w.host) {
                        unsafe {
                            let _ = EmptyClipboard();
                        }
                        set_text(&t);
                    }
                    // Not marked as ours: it belongs in the history too.
                }
                ClipCmd::SetSecret(t) => {
                    if let Some(_g) = open(w.host) {
                        unsafe {
                            let _ = EmptyClipboard();
                        }
                        set_text(&t);
                        set(registered(w!("ExcludeClipboardContentFromMonitorProcessing")), &[1, 0, 0, 0]);
                        set(registered(w!("CanIncludeInClipboardHistory")), &[0; 4]);
                        set(registered(w!("CanUploadToCloudClipboard")), &[0; 4]);
                    }
                }
                ClipCmd::Pin(id) => {
                    if let Ok(mut c) = w.clips.lock() {
                        if let Some(x) = c.iter_mut().find(|x| x.id == id) {
                            x.pinned = !x.pinned;
                        }
                        sort(&mut c);
                    }
                    w.save_pins();
                }
                ClipCmd::Delete(id) => {
                    if let Ok(mut c) = w.clips.lock() {
                        c.retain(|x| x.id != id);
                    }
                    w.save_pins();
                }
                ClipCmd::Clear => {
                    if let Ok(mut c) = w.clips.lock() {
                        c.retain(|x| x.pinned);
                        c.shrink_to_fit();
                    }
                }
            }
            notify();
        }
    });
    tx
}

/// Pinned first, then newest first.
fn sort(c: &mut [Clip]) {
    c.sort_by(|a, b| b.pinned.cmp(&a.pinned).then(b.at.cmp(&a.at)));
}

struct Open;
impl Drop for Open {
    fn drop(&mut self) {
        unsafe {
            let _ = CloseClipboard();
        }
    }
}

/// Another app may hold the clipboard for a moment: try for about 250 ms.
fn open(host: HWND) -> Option<Open> {
    for _ in 0..10 {
        if unsafe { OpenClipboard(Some(host)) }.is_ok() {
            return Some(Open);
        }
        std::thread::sleep(Duration::from_millis(25));
    }
    None
}

fn has(format: u32) -> bool {
    unsafe { IsClipboardFormatAvailable(format) }.is_ok()
}

fn bytes(format: u32, max: usize) -> Option<Vec<u8>> {
    unsafe {
        let h = GetClipboardData(format).ok()?;
        let g = HGLOBAL(h.0);
        let n = GlobalSize(g);
        if n == 0 || n > max {
            return None;
        }
        let p = GlobalLock(g) as *const u8;
        if p.is_null() {
            return None;
        }
        let v = std::slice::from_raw_parts(p, n).to_vec();
        let _ = GlobalUnlock(g);
        Some(v)
    }
}

fn set(format: u32, data: &[u8]) -> bool {
    unsafe {
        let Ok(g) = GlobalAlloc(GMEM_MOVEABLE, data.len().max(1)) else { return false };
        let p = GlobalLock(g) as *mut u8;
        if p.is_null() {
            return false;
        }
        std::ptr::copy_nonoverlapping(data.as_ptr(), p, data.len());
        let _ = GlobalUnlock(g);
        // The clipboard owns the memory from here on.
        if SetClipboardData(format, Some(HANDLE(g.0))).is_err() {
            let _ = GlobalFree(Some(g));
            return false;
        }
        true
    }
}

fn set_text(t: &str) -> bool {
    let b: Vec<u8> = t.encode_utf16().chain([0]).flat_map(u16::to_le_bytes).collect();
    set(CF_UNICODETEXT, &b)
}

fn registered(name: PCWSTR) -> u32 {
    unsafe { RegisterClipboardFormatW(name) }
}

/// Marked by the app that copied it as not for clipboard histories.
fn private() -> bool {
    if has(registered(w!("ExcludeClipboardContentFromMonitorProcessing"))) || has(registered(w!("Clipboard Viewer Ignore"))) {
        return true;
    }
    let f = registered(w!("CanIncludeInClipboardHistory"));
    has(f) && bytes(f, 64).is_none_or(|b| b.iter().take(4).all(|x| *x == 0))
}

fn hash(tag: u8, b: &[u8]) -> u64 {
    use std::hash::{DefaultHasher, Hash, Hasher};
    let mut h = DefaultHasher::new();
    tag.hash(&mut h);
    b.hash(&mut h);
    h.finish()
}

fn hex_color(t: &str) -> Option<[u8; 3]> {
    let h = t.strip_prefix('#')?;
    if h.len() != 6 || !h.is_ascii() {
        return None;
    }
    let n = u32::from_str_radix(h, 16).ok()?;
    Some([(n >> 16) as u8, (n >> 8) as u8, n as u8])
}

fn text_kind(t: &str) -> ClipKind {
    let s = t.trim();
    if let Some(c) = hex_color(s) {
        ClipKind::Color(c)
    } else if super::apps::is_url(s) && !s.contains(char::is_whitespace) {
        ClipKind::Link
    } else {
        ClipKind::Text
    }
}

fn text_preview(t: &str) -> String {
    let mut s = String::new();
    for w in t.split_whitespace() {
        if !s.is_empty() {
            s.push(' ');
        }
        s.extend(w.chars().take(160));
        if s.len() > 160 {
            break;
        }
    }
    s
}

struct Worker {
    host: HWND,
    clips: Clips,
    on: bool,
    next: u64,
    /// Clipboard sequence number after our own last write.
    own: u32,
}

impl Worker {
    fn read(&self) -> Option<(u64, ClipKind, String, Data, Option<Arc<Vec<u8>>>)> {
        let _open = open(self.host)?;
        if private() {
            return None;
        }
        if has(CF_HDROP) {
            let h = HDROP(unsafe { GetClipboardData(CF_HDROP) }.ok()?.0);
            let n = unsafe { DragQueryFileW(h, u32::MAX, None) };
            let mut files = Vec::new();
            for i in 0..n.min(2000) {
                let mut buf = vec![0u16; unsafe { DragQueryFileW(h, i, None) } as usize + 1];
                let k = unsafe { DragQueryFileW(h, i, Some(&mut buf)) } as usize;
                files.push(PathBuf::from(String::from_utf16_lossy(&buf[..k])));
            }
            if files.is_empty() {
                return None;
            }
            let names: Vec<_> = files.iter().take(6).filter_map(|f| f.file_name()).map(|f| f.to_string_lossy()).collect();
            let all: String = files.iter().map(|f| f.to_string_lossy() + "\n").collect();
            return Some((hash(1, all.as_bytes()), ClipKind::Files(files.len()), names.join(", "), Data::Files(Arc::new(files)), None));
        }
        if has(CF_UNICODETEXT)
            && let Some(b) = bytes(CF_UNICODETEXT, MAX_TEXT * 2)
        {
            let u: Vec<u16> = b.chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).take_while(|c| *c != 0).collect();
            let t = String::from_utf16_lossy(&u);
            if !t.trim().is_empty() {
                return Some((hash(2, t.as_bytes()), text_kind(&t), text_preview(&t), Data::Text(t.into()), None));
            }
        }
        if has(CF_DIB) {
            let b = bytes(CF_DIB, MAX_DIB)?;
            // Let other apps have the clipboard while this is compressed.
            drop(_open);
            let (w, h, thumb) = dib_thumb(&b)?;
            let png = dib_to_png(&b)?;
            return Some((hash(3, &b), ClipKind::Image, format!("{w} × {h}"), Data::Image(Arc::new(png)), Some(Arc::new(thumb))));
        }
        None
    }

    fn record(&mut self) {
        let Some((hash, kind, preview, data, thumb)) = self.read() else { return };
        let Ok(mut c) = self.clips.lock() else { return };
        if let Some(x) = c.iter_mut().find(|x| x.hash == hash) {
            x.at = Instant::now();
        } else {
            c.push(Clip { id: self.next, hash, kind, preview, data, pinned: false, at: Instant::now(), thumb });
            self.next += 1;
        }
        sort(&mut c);
        // Oldest go first when there are too many, or the pictures get too big.
        let (mut n, mut img) = (0, 0);
        c.retain(|x| {
            if x.pinned {
                return true;
            }
            n += 1;
            if let Data::Image(b) = &x.data {
                img += b.len();
                return n <= MAX_CLIPS && (img <= MAX_IMAGE_BYTES || img == b.len());
            }
            n <= MAX_CLIPS
        });
    }

    fn put(&mut self, id: u64) -> bool {
        let Some(data) = self.clips.lock().ok().and_then(|c| c.iter().find(|x| x.id == id).map(|x| x.data.clone())) else { return false };
        let dib = match &data {
            Data::Image(png) => match png_to_dib(png) {
                Some(d) => Some(d),
                None => return false,
            },
            _ => None,
        };
        let Some(g) = open(self.host) else { return false };
        unsafe {
            let _ = EmptyClipboard();
        }
        let ok = match &data {
            Data::Text(t) => set_text(t),
            Data::Image(_) => dib.is_some_and(|b| set(CF_DIB, &b)),
            Data::Files(f) => {
                // DROPFILES header (offset 20, wide characters), then the names, each ended by 0.
                let mut b: Vec<u8> = Vec::new();
                for v in [20u32, 0, 0, 0, 1] {
                    b.extend(v.to_le_bytes());
                }
                for p in f.iter() {
                    b.extend(p.to_string_lossy().encode_utf16().chain([0]).flat_map(u16::to_le_bytes));
                }
                b.extend([0, 0]);
                set(CF_HDROP, &b)
            }
        };
        drop(g);
        self.own = unsafe { GetClipboardSequenceNumber() };
        if ok && let Ok(mut c) = self.clips.lock() {
            if let Some(x) = c.iter_mut().find(|x| x.id == id) {
                x.at = Instant::now();
            }
            sort(&mut c);
        }
        ok
    }

    fn save_pins(&self) {
        let Some(p) = pins_path() else { return };
        let Ok(c) = self.clips.lock() else { return };
        let pins: Vec<&str> = c.iter().filter(|x| x.pinned).filter_map(|x| if let Data::Text(t) = &x.data { Some(&**t) } else { None }).collect();
        if pins.is_empty() {
            let _ = std::fs::remove_file(p);
            return;
        }
        if let Some(b) = serde_json::to_vec(&pins).ok().and_then(|j| dpapi(&j, true)) {
            if let Some(d) = p.parent() {
                let _ = std::fs::create_dir_all(d);
            }
            let _ = std::fs::write(p, b);
        }
    }

    fn load_pins(&mut self) {
        let Some(list) = pins_path()
            .and_then(|p| std::fs::read(p).ok())
            .and_then(|b| dpapi(&b, false))
            .and_then(|j| serde_json::from_slice::<Vec<String>>(&j).ok())
        else {
            return;
        };
        let Ok(mut c) = self.clips.lock() else { return };
        for t in list {
            c.push(Clip {
                id: self.next,
                hash: hash(2, t.as_bytes()),
                kind: text_kind(&t),
                preview: text_preview(&t),
                data: Data::Text(t.into()),
                pinned: true,
                at: Instant::now(),
                thumb: None,
            });
            self.next += 1;
        }
    }
}

fn pins_path() -> Option<PathBuf> {
    std::env::var("APPDATA").ok().map(|a| PathBuf::from(a).join("RustTM").join("clipboard-pins.dat"))
}

/// Encrypt / decrypt for the current Windows user.
fn dpapi(data: &[u8], protect: bool) -> Option<Vec<u8>> {
    let input = CRYPT_INTEGER_BLOB { cbData: data.len() as u32, pbData: data.as_ptr() as *mut u8 };
    let mut out = CRYPT_INTEGER_BLOB::default();
    unsafe {
        if protect {
            CryptProtectData(&input, PCWSTR::null(), None, None, None, 1, &mut out).ok()?;
        } else {
            CryptUnprotectData(&input, None, None, None, None, 1, &mut out).ok()?;
        }
        let v = std::slice::from_raw_parts(out.pbData, out.cbData as usize).to_vec();
        LocalFree(Some(HLOCAL(out.pbData as *mut _)));
        Some(v)
    }
}

/// Where the pixels of a CF_DIB picture are (24 / 32 bit only, which is what Windows hands out
/// for screenshots and copied pictures).
struct Dib {
    w: usize,
    h: usize,
    /// Rows run bottom to top.
    up: bool,
    bpp: usize,
    start: usize,
    stride: usize,
}

fn dib_layout(b: &[u8]) -> Option<Dib> {
    let u32_at = |i: usize| b.get(i..i + 4).map(|x| u32::from_le_bytes([x[0], x[1], x[2], x[3]]));
    let head = u32_at(0)? as usize;
    let (w, h) = (u32_at(4)? as i32, u32_at(8)? as i32);
    let bpp = u16::from_le_bytes([*b.get(14)?, *b.get(15)?]) as usize;
    let (comp, used) = (u32_at(16)?, u32_at(32)? as usize);
    if head < 40 || w <= 0 || h == 0 || h == i32::MIN || !(bpp == 24 || bpp == 32) || !(comp == 0 || comp == 3) || used > 256 {
        return None;
    }
    let (w, up, h) = (w as usize, h > 0, h.unsigned_abs() as usize);
    let start = head + if comp == 3 && head == 40 { 12 } else { 0 } + used * 4;
    let stride = (w * bpp / 8).div_ceil(4) * 4;
    if stride.checked_mul(h)?.checked_add(start)? > b.len() {
        return None;
    }
    Some(Dib { w, h, up, bpp, start, stride })
}

fn dib_to_png(b: &[u8]) -> Option<Vec<u8>> {
    use image::ImageEncoder;
    use image::codecs::png::{CompressionType, FilterType, PngEncoder};
    let Dib { w, h, up, bpp, start, stride } = dib_layout(b)?;
    let mut rgb = Vec::with_capacity(w * h * 3);
    for y in 0..h {
        let i = start + if up { h - 1 - y } else { y } * stride;
        for p in b[i..i + w * bpp / 8].chunks_exact(bpp / 8) {
            rgb.extend([p[2], p[1], p[0]]);
        }
    }
    let mut out = Vec::new();
    PngEncoder::new_with_quality(&mut out, CompressionType::Fast, FilterType::Adaptive)
        .write_image(&rgb, w as u32, h as u32, image::ExtendedColorType::Rgb8)
        .ok()?;
    out.shrink_to_fit();
    Some(out)
}

/// 32-bit bottom-up CF_DIB bytes.
fn png_to_dib(png: &[u8]) -> Option<Vec<u8>> {
    let img = image::load_from_memory_with_format(png, image::ImageFormat::Png).ok()?.into_rgb8();
    let (w, h) = img.dimensions();
    let mut b = Vec::with_capacity(40 + (w * h * 4) as usize);
    for v in [40u32, w, h, 1 | 32 << 16, 0, w * h * 4, 0, 0, 0, 0] {
        b.extend(v.to_le_bytes());
    }
    for row in img.as_raw().chunks_exact(w as usize * 3).rev() {
        for p in row.chunks_exact(3) {
            b.extend([p[2], p[1], p[0], 255]);
        }
    }
    Some(b)
}

/// Size of a CF_DIB picture and a square thumbnail from its middle (24 / 32 bit only, which
/// is what Windows hands out for screenshots and copied pictures).
fn dib_thumb(b: &[u8]) -> Option<(usize, usize, Vec<u8>)> {
    let Dib { w, h, up, bpp, start, stride } = dib_layout(b)?;
    let side = w.min(h);
    let (ox, oy) = ((w - side) / 2, (h - side) / 2);
    let mut out = Vec::with_capacity(THUMB * THUMB * 4);
    let step = side as f32 / THUMB as f32;
    for ty in 0..THUMB {
        for tx in 0..THUMB {
            // 3 × 3 samples per pixel: smooth enough at this size, and fast for huge pictures.
            let mut sum = [0u32; 3];
            for sy in 0..3 {
                for sx in 0..3 {
                    let x = ox + (((tx as f32 + (sx as f32 + 0.5) / 3.0) * step) as usize).min(side - 1);
                    let y = oy + (((ty as f32 + (sy as f32 + 0.5) / 3.0) * step) as usize).min(side - 1);
                    let row = if up { h - 1 - y } else { y };
                    let i = start + row * stride + x * bpp / 8;
                    for (s, k) in sum.iter_mut().zip([2, 1, 0]) {
                        *s += b[i + k] as u32;
                    }
                }
            }
            out.extend([(sum[0] / 9) as u8, (sum[1] / 9) as u8, (sum[2] / 9) as u8, 255]);
        }
    }
    Some((w, h, out))
}

/// Press `keys` together and let go.
pub fn send_keys(keys: &[VIRTUAL_KEY]) {
    let key = |vk: VIRTUAL_KEY, up: bool| INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT { wVk: vk, wScan: 0, dwFlags: if up { KEYEVENTF_KEYUP } else { KEYBD_EVENT_FLAGS(0) }, time: 0, dwExtraInfo: 0 },
        },
    };
    let seq: Vec<INPUT> = keys.iter().map(|k| key(*k, false)).chain(keys.iter().rev().map(|k| key(*k, true))).collect();
    unsafe {
        SendInput(&seq, std::mem::size_of::<INPUT>() as i32);
    }
}

/// Clipboard text right now (Ctrl+V in the search box).
pub fn paste_text(host: HWND) -> Option<String> {
    let _g = open(host)?;
    let b = bytes(CF_UNICODETEXT, 4096)?;
    let u: Vec<u16> = b.chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).take_while(|c| *c != 0).collect();
    Some(String::from_utf16_lossy(&u))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn picture_round_trip() {
        let img = image::RgbImage::from_fn(5, 3, |x, y| image::Rgb([x as u8 * 40, y as u8 * 90, 7]));
        let mut png = Vec::new();
        img.write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png).unwrap();
        let dib = png_to_dib(&png).unwrap();
        let back = image::load_from_memory(&dib_to_png(&dib).unwrap()).unwrap().into_rgb8();
        assert_eq!(back, img);
        assert_eq!(dib_thumb(&dib).map(|t| (t.0, t.1)), Some((5, 3)));
        // A cut-off or nonsense picture is refused, not a crash.
        assert!(dib_thumb(&dib[..dib.len() - 1]).is_none() && dib_to_png(&dib[..20]).is_none());
    }
}
