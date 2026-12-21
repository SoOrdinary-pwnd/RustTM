//! RustTM in the Windows 11 right-click menu.
//!
//! A tiny in-process COM server implementing `IExplorerCommand`, registered by the sparse
//! package RustTM.ContextMenu (packaging/AppxManifest.xml). Windows loads it in a COM
//! surrogate (dllhost.exe), not in Explorer itself, so a problem here can't take Explorer down.
//!
//! * Desktop / folder background → "RustTM" › Open RustTM, Performance, Mini monitor,
//!   Dynamic Island.
//! * A file or folder → "What's locking this? (RustTM)".
//!
//! Every command just starts `rusttm.exe` (next to this DLL) with the matching argument; the
//! running RustTM picks the request up through its single-instance handover.

#![allow(non_snake_case)] // COM method names

use std::ffi::c_void;
use std::path::PathBuf;
use std::sync::atomic::{AtomicIsize, AtomicUsize, Ordering};

use windows::Win32::Foundation::{
    CLASS_E_CLASSNOTAVAILABLE, CLASS_E_NOAGGREGATION, E_FAIL, E_INVALIDARG, E_NOTIMPL, E_POINTER, HMODULE, S_FALSE,
    S_OK,
};
use windows::Win32::System::Com::{CoTaskMemFree, IBindCtx, IClassFactory, IClassFactory_Impl};
use windows::Win32::System::LibraryLoader::{
    GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS, GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT, GetModuleFileNameW,
    GetModuleHandleExW,
};
use windows::Win32::UI::Shell::{
    ECF_DEFAULT, ECF_HASSUBCOMMANDS, ECS_ENABLED, ECS_HIDDEN, IEnumExplorerCommand, IEnumExplorerCommand_Impl,
    IExplorerCommand, IExplorerCommand_Impl, IShellItemArray, SHStrDupW, SIGDN_FILESYSPATH,
};
use windows::Win32::UI::WindowsAndMessaging::{ASFW_ANY, AllowSetForegroundWindow};
use windows::core::{BOOL, GUID, HRESULT, HSTRING, IUnknown, Interface, PWSTR, Ref, implement};

/// Desktop / folder background: the "RustTM" submenu. Must match packaging/AppxManifest.xml.
pub const CLSID_RUSTTM_MENU: GUID = GUID::from_u128(0x5b0f_e6a4_7c3d_4e8a_9a61_2f4b_8d1c_7e01);
/// Files and folders: "What's locking this? (RustTM)". Must match packaging/AppxManifest.xml.
pub const CLSID_RUSTTM_LOCKS: GUID = GUID::from_u128(0x5b0f_e6a4_7c3d_4e8a_9a61_2f4b_8d1c_7e02);

/// Live COM objects + LockServer count (DllCanUnloadNow).
static LIVE: AtomicUsize = AtomicUsize::new(0);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Kind {
    /// The submenu on the desktop / folder background.
    Root,
    Open,
    Performance,
    Mini,
    Island,
    /// On a file or folder.
    Locks,
}

const SUBMENU: &[Kind] = &[Kind::Open, Kind::Performance, Kind::Mini, Kind::Island];

impl Kind {
    fn title(self) -> &'static str {
        match self {
            Kind::Root => "RustTM",
            Kind::Open => "Open RustTM",
            Kind::Performance => "Performance",
            Kind::Mini => "Mini monitor",
            Kind::Island => "Dynamic Island",
            Kind::Locks => "What's locking this? (RustTM)",
        }
    }

    fn tip(self) -> &'static str {
        match self {
            Kind::Root | Kind::Open => "Open RustTM, the fast task manager",
            Kind::Performance => "Open RustTM on the Performance page",
            Kind::Mini => "Show the small CPU / GPU / memory monitor",
            Kind::Island => "Show the Dynamic Island at the top of the screen",
            Kind::Locks => "See which apps keep this file or folder open",
        }
    }

    fn canonical(self) -> GUID {
        GUID::from_u128(0x5b0f_e6a4_7c3d_4e8a_9a61_2f4b_8d1c_7e10 + self as u128)
    }
}

// ---------------- helpers ----------------

/// The folder this DLL was loaded from (RustTM's install folder).
fn module_dir() -> Option<PathBuf> {
    static MODULE: AtomicIsize = AtomicIsize::new(0);
    unsafe {
        let mut h = HMODULE(MODULE.load(Ordering::Relaxed) as *mut c_void);
        if h.is_invalid() {
            let addr = module_dir as *const () as *const u16;
            GetModuleHandleExW(
                GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS | GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT,
                windows::core::PCWSTR(addr),
                &mut h,
            )
            .ok()?;
            MODULE.store(h.0 as isize, Ordering::Relaxed);
        }
        let mut buf = vec![0u16; 1024];
        let n = GetModuleFileNameW(Some(h), &mut buf) as usize;
        if n == 0 || n >= buf.len() {
            return None;
        }
        PathBuf::from(String::from_utf16_lossy(&buf[..n])).parent().map(PathBuf::from)
    }
}

fn rusttm_exe() -> Option<PathBuf> {
    module_dir().map(|d| d.join("rusttm.exe")).filter(|p| p.is_file())
}

/// A CoTaskMem string for the shell (it frees it).
fn co_string(s: &str) -> windows::core::Result<PWSTR> {
    unsafe { SHStrDupW(&HSTRING::from(s)) }
}

fn item_count(items: &Ref<IShellItemArray>) -> u32 {
    items.as_ref().and_then(|a| unsafe { a.GetCount() }.ok()).unwrap_or(0)
}

fn first_path(items: &Ref<IShellItemArray>) -> Option<String> {
    let arr = items.as_ref()?;
    unsafe {
        let item = arr.GetItemAt(0).ok()?;
        let p = item.GetDisplayName(SIGDN_FILESYSPATH).ok()?;
        let s = p.to_string().ok();
        CoTaskMemFree(Some(p.0 as *const c_void));
        s
    }
}

/// Start rusttm.exe with `args`, letting it come to the front.
fn launch(args: &[String]) -> windows::core::Result<()> {
    let exe = rusttm_exe().ok_or_else(|| windows::core::Error::from(E_FAIL))?;
    unsafe {
        let _ = AllowSetForegroundWindow(ASFW_ANY);
    }
    let mut cmd = std::process::Command::new(&exe);
    cmd.args(args);
    if let Some(dir) = exe.parent() {
        cmd.current_dir(dir);
    }
    cmd.spawn().map(|_| ()).map_err(|_| windows::core::Error::from(E_FAIL))
}

// ---------------- IExplorerCommand ----------------

#[implement(IExplorerCommand)]
struct Command {
    kind: Kind,
}

impl Command {
    fn new(kind: Kind) -> Self {
        LIVE.fetch_add(1, Ordering::SeqCst);
        Self { kind }
    }
}

impl Drop for Command {
    fn drop(&mut self) {
        LIVE.fetch_sub(1, Ordering::SeqCst);
    }
}

impl IExplorerCommand_Impl for Command_Impl {
    fn GetTitle(&self, _items: Ref<IShellItemArray>) -> windows::core::Result<PWSTR> {
        co_string(self.kind.title())
    }

    fn GetIcon(&self, _items: Ref<IShellItemArray>) -> windows::core::Result<PWSTR> {
        match self.kind {
            // rusttm.exe's own icon (resource id 1).
            Kind::Root | Kind::Open | Kind::Locks => {
                let exe = rusttm_exe().ok_or_else(|| windows::core::Error::from(E_NOTIMPL))?;
                co_string(&format!("{},-1", exe.display()))
            }
            _ => Err(E_NOTIMPL.into()),
        }
    }

    fn GetToolTip(&self, _items: Ref<IShellItemArray>) -> windows::core::Result<PWSTR> {
        co_string(self.kind.tip())
    }

    fn GetCanonicalName(&self) -> windows::core::Result<GUID> {
        Ok(self.kind.canonical())
    }

    fn GetState(&self, items: Ref<IShellItemArray>, _ok_to_be_slow: BOOL) -> windows::core::Result<u32> {
        if rusttm_exe().is_none() {
            return Ok(ECS_HIDDEN.0 as u32);
        }
        let show = match self.kind {
            // One file or folder at a time (same as the classic entry).
            Kind::Locks => item_count(&items) == 1,
            _ => true,
        };
        Ok(if show { ECS_ENABLED.0 as u32 } else { ECS_HIDDEN.0 as u32 })
    }

    fn Invoke(&self, items: Ref<IShellItemArray>, _bind: Ref<IBindCtx>) -> windows::core::Result<()> {
        let args: Vec<String> = match self.kind {
            Kind::Root | Kind::Open => Vec::new(),
            Kind::Performance => vec!["--page".into(), "performance".into()],
            Kind::Mini => vec!["--mini".into()],
            Kind::Island => vec!["--island".into()],
            Kind::Locks => {
                let path = first_path(&items).ok_or_else(|| windows::core::Error::from(E_INVALIDARG))?;
                vec!["--locks".into(), path]
            }
        };
        launch(&args)
    }

    fn GetFlags(&self) -> windows::core::Result<u32> {
        Ok(if self.kind == Kind::Root { ECF_HASSUBCOMMANDS.0 as u32 } else { ECF_DEFAULT.0 as u32 })
    }

    fn EnumSubCommands(&self) -> windows::core::Result<IEnumExplorerCommand> {
        if self.kind != Kind::Root {
            return Err(E_NOTIMPL.into());
        }
        Ok(SubCommands::new(0).into())
    }
}

// ---------------- IEnumExplorerCommand ----------------

#[implement(IEnumExplorerCommand)]
struct SubCommands {
    pos: AtomicUsize,
}

impl SubCommands {
    fn new(pos: usize) -> Self {
        LIVE.fetch_add(1, Ordering::SeqCst);
        Self { pos: AtomicUsize::new(pos) }
    }
}

impl Drop for SubCommands {
    fn drop(&mut self) {
        LIVE.fetch_sub(1, Ordering::SeqCst);
    }
}

impl IEnumExplorerCommand_Impl for SubCommands_Impl {
    fn Next(&self, celt: u32, out: *mut Option<IExplorerCommand>, fetched: *mut u32) -> HRESULT {
        if out.is_null() {
            return E_POINTER;
        }
        let mut n = 0usize;
        while n < celt as usize {
            let i = self.pos.load(Ordering::SeqCst);
            let Some(&kind) = SUBMENU.get(i) else { break };
            self.pos.store(i + 1, Ordering::SeqCst);
            let cmd: IExplorerCommand = Command::new(kind).into();
            unsafe { out.add(n).write(Some(cmd)) };
            n += 1;
        }
        if !fetched.is_null() {
            unsafe { *fetched = n as u32 };
        }
        if n == celt as usize { S_OK } else { S_FALSE }
    }

    fn Skip(&self, celt: u32) -> windows::core::Result<()> {
        let i = self.pos.load(Ordering::SeqCst) + celt as usize;
        self.pos.store(i.min(SUBMENU.len()), Ordering::SeqCst);
        if i <= SUBMENU.len() { Ok(()) } else { Err(S_FALSE.into()) }
    }

    fn Reset(&self) -> windows::core::Result<()> {
        self.pos.store(0, Ordering::SeqCst);
        Ok(())
    }

    fn Clone(&self) -> windows::core::Result<IEnumExplorerCommand> {
        Ok(SubCommands::new(self.pos.load(Ordering::SeqCst)).into())
    }
}

// ---------------- class factory + DLL exports ----------------

#[implement(IClassFactory)]
struct Factory {
    kind: Kind,
}

impl IClassFactory_Impl for Factory_Impl {
    fn CreateInstance(
        &self,
        outer: Ref<IUnknown>,
        riid: *const GUID,
        ppv: *mut *mut c_void,
    ) -> windows::core::Result<()> {
        if ppv.is_null() || riid.is_null() {
            return Err(E_POINTER.into());
        }
        unsafe { *ppv = std::ptr::null_mut() };
        if !outer.is_null() {
            return Err(CLASS_E_NOAGGREGATION.into());
        }
        let unk: IUnknown = Command::new(self.kind).into();
        unsafe { unk.query(riid, ppv).ok() }
    }

    fn LockServer(&self, lock: BOOL) -> windows::core::Result<()> {
        if lock.as_bool() {
            LIVE.fetch_add(1, Ordering::SeqCst);
        } else {
            LIVE.fetch_sub(1, Ordering::SeqCst);
        }
        Ok(())
    }
}

/// COM entry point: hand out the class factory for one of our two CLSIDs.
///
/// # Safety
/// Called by COM with valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "system" fn DllGetClassObject(rclsid: *const GUID, riid: *const GUID, ppv: *mut *mut c_void) -> HRESULT {
    if rclsid.is_null() || riid.is_null() || ppv.is_null() {
        return E_POINTER;
    }
    unsafe { *ppv = std::ptr::null_mut() };
    let kind = match unsafe { *rclsid } {
        CLSID_RUSTTM_MENU => Kind::Root,
        CLSID_RUSTTM_LOCKS => Kind::Locks,
        _ => return CLASS_E_CLASSNOTAVAILABLE,
    };
    let factory: IClassFactory = Factory { kind }.into();
    unsafe { factory.query(riid, ppv) }
}

/// COM asks whether the DLL may be unloaded.
#[unsafe(no_mangle)]
pub extern "system" fn DllCanUnloadNow() -> HRESULT {
    if LIVE.load(Ordering::SeqCst) == 0 { S_OK } else { S_FALSE }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clsids_match_manifest() {
        let manifest = include_str!("../../packaging/AppxManifest.xml").to_ascii_lowercase();
        for g in [CLSID_RUSTTM_MENU, CLSID_RUSTTM_LOCKS] {
            assert!(manifest.contains(&format!("{g:?}").to_ascii_lowercase()), "{g:?} missing in AppxManifest.xml");
        }
    }
}
