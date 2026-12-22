//! Files dragged onto the dock. The dock only ever keeps a link to them: nothing is moved.

use std::sync::Mutex;

use windows::Win32::Foundation::{HWND, LPARAM, POINT, POINTL, WPARAM};
use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance, DVASPECT_CONTENT, FORMATETC, IDataObject, TYMED_HGLOBAL};
use windows::Win32::System::Memory::{GlobalLock, GlobalSize, GlobalUnlock};
use windows::Win32::System::Ole::{
    CF_HDROP, CF_UNICODETEXT, DROPEFFECT, DROPEFFECT_COPY, DROPEFFECT_LINK, DROPEFFECT_NONE, IDropTarget, IDropTarget_Impl, RegisterDragDrop, ReleaseStgMedium,
    RevokeDragDrop,
};
use windows::Win32::System::SystemServices::MODIFIERKEYS_FLAGS;
use windows::Win32::UI::Shell::{CLSID_DragDropHelper, DragQueryFileW, HDROP, IDropTargetHelper};
use windows::Win32::UI::WindowsAndMessaging::PostMessageW;
use windows::core::{Ref, implement};

/// `wParam`: [`LEFT`], [`OVER`] or [`DROPPED`]; `lParam`: x on the screen.
pub const LEFT: usize = 0;
pub const OVER: usize = 1;
pub const DROPPED: usize = 2;

/// What was dropped (or chosen in the file dialog) and still has to be put into the dock.
static WAITING: Mutex<Vec<String>> = Mutex::new(Vec::new());

pub fn take() -> Vec<String> {
    WAITING.lock().map(|mut w| std::mem::take(&mut *w)).unwrap_or_default()
}

pub fn give(paths: Vec<String>) {
    if let Ok(mut w) = WAITING.lock() {
        w.extend(paths);
    }
}

/// One of the dock's windows, open for files until this is dropped.
pub struct Landing(HWND);

impl Landing {
    /// Needs `OleInitialize` on this thread. `msg` goes to `host`.
    pub fn new(window: HWND, host: HWND, msg: u32) -> Option<Self> {
        let helper = unsafe { CoCreateInstance(&CLSID_DragDropHelper, None, CLSCTX_INPROC_SERVER) }.ok();
        let t: IDropTarget = Target { window, host, msg, helper, good: Default::default() }.into();
        unsafe { RegisterDragDrop(window, &t) }.ok()?;
        Some(Self(window))
    }
}

impl Drop for Landing {
    fn drop(&mut self) {
        unsafe {
            let _ = RevokeDragDrop(self.0);
        }
    }
}

#[implement(IDropTarget)]
struct Target {
    window: HWND,
    host: HWND,
    msg: u32,
    /// Keeps the picture Windows drags along visible over the dock.
    helper: Option<IDropTargetHelper>,
    good: std::cell::Cell<bool>,
}

impl Target {
    // Only messages: these calls can arrive in the middle of anything.
    fn tell(&self, what: usize, x: i32) {
        unsafe {
            let _ = PostMessageW(Some(self.host), self.msg, WPARAM(what), LPARAM(x as isize));
        }
    }

    /// Never "move": the source would delete its file.
    fn effect(&self, allowed: DROPEFFECT) -> DROPEFFECT {
        if !self.good.get() {
            DROPEFFECT_NONE
        } else if allowed.0 & DROPEFFECT_LINK.0 != 0 {
            DROPEFFECT_LINK
        } else {
            DROPEFFECT(allowed.0 & DROPEFFECT_COPY.0)
        }
    }
}

impl IDropTarget_Impl for Target_Impl {
    fn DragEnter(&self, data: Ref<IDataObject>, _: MODIFIERKEYS_FLAGS, pt: &POINTL, effect: *mut DROPEFFECT) -> windows::core::Result<()> {
        self.good.set(data.as_ref().is_some_and(|d| !read(d).is_empty()));
        let e = self.effect(unsafe { *effect });
        unsafe { *effect = e };
        if let (Some(h), Some(d)) = (&self.helper, data.as_ref()) {
            let _ = unsafe { h.DragEnter(self.window, d, &POINT { x: pt.x, y: pt.y }, e) };
        }
        if self.good.get() {
            self.tell(OVER, pt.x);
        }
        Ok(())
    }

    fn DragOver(&self, _: MODIFIERKEYS_FLAGS, pt: &POINTL, effect: *mut DROPEFFECT) -> windows::core::Result<()> {
        let e = self.effect(unsafe { *effect });
        unsafe { *effect = e };
        if let Some(h) = &self.helper {
            let _ = unsafe { h.DragOver(&POINT { x: pt.x, y: pt.y }, e) };
        }
        if self.good.get() {
            self.tell(OVER, pt.x);
        }
        Ok(())
    }

    fn DragLeave(&self) -> windows::core::Result<()> {
        if let Some(h) = &self.helper {
            let _ = unsafe { h.DragLeave() };
        }
        self.tell(LEFT, 0);
        Ok(())
    }

    fn Drop(&self, data: Ref<IDataObject>, _: MODIFIERKEYS_FLAGS, pt: &POINTL, effect: *mut DROPEFFECT) -> windows::core::Result<()> {
        let e = self.effect(unsafe { *effect });
        unsafe { *effect = e };
        if let (Some(h), Some(d)) = (&self.helper, data.as_ref()) {
            let _ = unsafe { h.Drop(d, &POINT { x: pt.x, y: pt.y }, e) };
        }
        let got = data.as_ref().map(read).unwrap_or_default();
        if got.is_empty() {
            self.tell(LEFT, 0);
        } else {
            give(got);
            self.tell(DROPPED, pt.x);
        }
        Ok(())
    }
}

/// Paths of the dragged files, or the address of a dragged web link.
fn read(d: &IDataObject) -> Vec<String> {
    let ask = |format: u16| FORMATETC { cfFormat: format, ptd: std::ptr::null_mut(), dwAspect: DVASPECT_CONTENT.0, lindex: -1, tymed: TYMED_HGLOBAL.0 as u32 };
    unsafe {
        if let Ok(mut m) = d.GetData(&ask(CF_HDROP.0)) {
            let h = HDROP(m.u.hGlobal.0);
            let n = DragQueryFileW(h, u32::MAX, None).min(20);
            let v = (0..n)
                .filter_map(|i| {
                    let mut b = vec![0u16; DragQueryFileW(h, i, None) as usize + 1];
                    let n = DragQueryFileW(h, i, Some(&mut b)) as usize;
                    (n > 0).then(|| String::from_utf16_lossy(&b[..n.min(b.len())]))
                })
                .collect();
            ReleaseStgMedium(&mut m);
            return v;
        }
        let Ok(mut m) = d.GetData(&ask(CF_UNICODETEXT.0)) else { return Vec::new() };
        let g = m.u.hGlobal;
        let p = GlobalLock(g) as *const u16;
        let text = if p.is_null() {
            String::new()
        } else {
            let all = std::slice::from_raw_parts(p, (GlobalSize(g) / 2).min(4096));
            let end = all.iter().position(|c| *c == 0).unwrap_or(all.len());
            let t = String::from_utf16_lossy(&all[..end]);
            let _ = GlobalUnlock(g);
            t
        };
        ReleaseStgMedium(&mut m);
        let t = text.trim();
        if super::apps::is_url(t) && !t.contains(char::is_whitespace) { vec![t.to_string()] } else { Vec::new() }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::System::Com::IBindCtx;
    use windows::Win32::System::Ole::OleInitialize;
    use windows::Win32::UI::Shell::{BHID_DataObject, IShellItem, SHCreateItemFromParsingName};
    use windows::core::HSTRING;

    /// With the very object File Explorer hands over when a file or folder is dragged.
    #[test]
    fn files_from_explorer_are_read() {
        unsafe {
            let _ = OleInitialize(None);
            let dir = std::env::temp_dir().join("RustTM drop tést");
            std::fs::create_dir_all(&dir).unwrap();
            let file = dir.join("my notes.txt");
            std::fs::write(&file, "x").unwrap();
            for p in [&dir, &file] {
                let p = p.display().to_string();
                let item: IShellItem = SHCreateItemFromParsingName(&HSTRING::from(p.as_str()), None::<&IBindCtx>).unwrap();
                let d: IDataObject = item.BindToHandler(None::<&IBindCtx>, &BHID_DataObject).unwrap();
                let got = read(&d);
                assert_eq!(got.len(), 1);
                assert!(std::path::Path::new(&got[0]).exists() && got[0].rsplit('\\').next() == p.rsplit('\\').next());
                let s = super::super::apps::shortcut_for(&got[0]).unwrap();
                assert_eq!((s.name.as_str(), s.target.as_str()), (p.rsplit('\\').next().unwrap(), got[0].as_str()));
            }
            let _ = std::fs::remove_dir_all(&dir);
        }
    }
}
