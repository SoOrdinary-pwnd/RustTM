//! Making RustTM feel built in: desktop right-click entry, Explorer "What's locking this?",
//! the classic context menu switch, Explorer restart, Start menu shortcut, taskbar jump list,
//! the file/folder picker and "move to Recycle Bin".
//!
//! Everything here is per-user (HKCU / %APPDATA%) and reversible; nothing touches explorer.exe's
//! memory. Windows 11 doesn't allow third-party items in the taskbar's own right-click menu, so
//! RustTM uses the official routes: the Task Manager replacement (taskmgr_hook.rs), its own
//! jump list and the Start menu.

use std::ffi::c_void;
use std::os::windows::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use windows::Win32::Foundation::{CloseHandle, HWND, LPARAM, PROPERTYKEY, WAIT_OBJECT_0, WPARAM};
use windows::Win32::System::Com::{
    CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE, CoCreateInstance, CoInitializeEx,
    CoTaskMemFree, CoUninitialize, IPersistFile,
};
use windows::Win32::System::Threading::{
    GetExitCodeProcess, OpenProcess, PROCESS_SYNCHRONIZE, PROCESS_TERMINATE, TerminateProcess, WaitForSingleObject,
};
use windows::Win32::UI::Shell::Common::{IObjectArray, IObjectCollection};
use windows::Win32::UI::Shell::PropertiesSystem::IPropertyStore;
use windows::Win32::UI::Shell::{
    DestinationList, EnumerableObjectCollection, FO_DELETE, FOF_ALLOWUNDO, FOF_NOCONFIRMATION, FOF_NOERRORUI,
    FOF_SILENT, FOF_WANTNUKEWARNING, FOS_FORCEFILESYSTEM, FOS_PICKFOLDERS, FileOpenDialog, ICustomDestinationList,
    IFileOpenDialog, IShellLinkW, SEE_MASK_NOASYNC, SEE_MASK_NOCLOSEPROCESS, SHCNE_ASSOCCHANGED, SHCNF_IDLIST,
    SHChangeNotify, SHELLEXECUTEINFOW, SHFILEOPSTRUCTW, SHFileOperationW, SIGDN_FILESYSPATH,
    SetCurrentProcessExplicitAppUserModelID, ShellExecuteExW, ShellLink,
};
use windows::Win32::UI::WindowsAndMessaging::{FindWindowW, GetWindowThreadProcessId, PostMessageW, SW_HIDE};
use windows::core::{GUID, HRESULT, HSTRING, Interface, PCWSTR, w};
use winreg::RegKey;
use winreg::enums::HKEY_CURRENT_USER;

/// AppUserModelID shared by the window, the jump list and the Start menu shortcut.
pub const APP_ID: &str = "RustTM.App";

const DESKTOP_KEY: &str = r"Software\Classes\DesktopBackground\Shell\RustTM";
const FILE_LOCKS_KEY: &str = r"Software\Classes\*\shell\RustTM.Locks";
const DIR_LOCKS_KEY: &str = r"Software\Classes\Directory\shell\RustTM.Locks";
/// The well-known, reversible "classic context menu" switch for Windows 11.
const CLASSIC_KEY: &str = r"Software\Classes\CLSID\{86ca1aa0-34aa-4e8b-a509-50c905bae2a2}";

const PKEY_TITLE: PROPERTYKEY =
    PROPERTYKEY { fmtid: GUID::from_u128(0xf29f85e0_4ff9_1068_ab91_08002b27b3d9), pid: 2 };
const PKEY_APP_USER_MODEL_ID: PROPERTYKEY =
    PROPERTYKEY { fmtid: GUID::from_u128(0x9f4c2855_9f79_4b39_a8d0_e1d42de1d5f3), pid: 5 };

// ---------------- helpers ----------------

fn wide(s: &std::ffi::OsStr) -> Vec<u16> {
    s.encode_wide().chain(std::iter::once(0)).collect()
}

/// Quote a path as one command-line argument (a trailing backslash would escape the quote).
pub fn quote_arg(p: &Path) -> String {
    let s = p.display().to_string();
    if s.ends_with('\\') { format!("\"{s}\\\"") } else { format!("\"{s}\"") }
}

fn same_path(a: &Path, b: &Path) -> bool {
    a.as_os_str().eq_ignore_ascii_case(b.as_os_str())
}

/// Run `f` on a fresh COM (STA) thread and wait for it. Shell objects want an STA.
pub fn com_thread<T: Send + 'static>(f: impl FnOnce() -> windows::core::Result<T> + Send + 'static) -> Result<T, String> {
    std::thread::spawn(move || unsafe {
        let hr = CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE);
        let r = f();
        if hr.is_ok() {
            CoUninitialize();
        }
        r.map_err(|e| e.message())
    })
    .join()
    .map_err(|_| "Internal error (COM thread).".to_string())?
}

/// `IPropertyStore::SetValue` with a string (VT_LPWSTR). Called through the vtable because the
/// typed wrapper needs a `windows` crate feature this build doesn't enable.
unsafe fn set_string_prop(store: &IPropertyStore, key: &PROPERTYKEY, value: &str) -> windows::core::Result<()> {
    #[repr(C)]
    struct PropVariantStr {
        vt: u16,
        r1: u16,
        r2: u16,
        r3: u16,
        ptr: *const u16,
        pad: usize,
    }
    const VT_LPWSTR: u16 = 31;
    let text: Vec<u16> = value.encode_utf16().chain(std::iter::once(0)).collect();
    let pv = PropVariantStr { vt: VT_LPWSTR, r1: 0, r2: 0, r3: 0, ptr: text.as_ptr(), pad: 0 };
    type SetValueFn = unsafe extern "system" fn(*mut c_void, *const PROPERTYKEY, *const PropVariantStr) -> HRESULT;
    unsafe {
        let raw = store.as_raw();
        let vtbl = *(raw as *const *const usize);
        // IUnknown (3) + GetCount, GetAt, GetValue → SetValue is slot 6.
        let f: SetValueFn = std::mem::transmute(*vtbl.add(6));
        f(raw, key, &pv).ok()
    }
}

/// Where RustTM-Setup.exe installs RustTM (per user, no admin): `%LOCALAPPDATA%\Programs\RustTM`.
pub fn user_install_dir() -> Option<PathBuf> {
    let local = std::env::var_os("LOCALAPPDATA")?;
    Some(PathBuf::from(local).join("Programs").join("RustTM"))
}

/// `%LOCALAPPDATA%\Programs\RustTM\rusttm.exe`
pub fn user_installed_exe() -> Option<PathBuf> {
    user_install_dir().map(|d| d.join("rusttm.exe"))
}

/// Is this process the copy that RustTM-Setup installed?
pub fn running_installed_copy() -> bool {
    match (std::env::current_exe(), user_installed_exe()) {
        (Ok(me), Some(inst)) => same_path(&me, &inst),
        _ => false,
    }
}

/// The exe that shell entries should start: the copy RustTM-Setup installed (it is kept up to
/// date by the installer), else the copy in Program Files (Task Manager replacement), else the
/// exe that is running now.
pub fn target_exe() -> PathBuf {
    if let Some(inst) = user_installed_exe()
        && inst.is_file()
    {
        return inst;
    }
    let inst = super::taskmgr_hook::installed_exe();
    if inst.is_file() {
        return inst;
    }
    std::env::current_exe().unwrap_or(inst)
}

fn notify_shell() {
    unsafe { SHChangeNotify(SHCNE_ASSOCCHANGED, SHCNF_IDLIST, None, None) };
}

/// First (possibly quoted) token of a command line.
fn command_exe(cmd: &str) -> Option<PathBuf> {
    let cmd = cmd.trim();
    let exe = if let Some(rest) = cmd.strip_prefix('"') {
        rest.split('"').next()?
    } else {
        cmd.split_whitespace().next()?
    };
    (!exe.is_empty()).then(|| PathBuf::from(exe))
}

// ---------------- registry entries ----------------

/// Where a shell entry currently points.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum EntryState {
    Off,
    /// Registered; `stale` = it points at a different / missing exe than `target_exe()`.
    On { exe: PathBuf, stale: bool },
}

impl EntryState {
    pub fn is_on(&self) -> bool {
        matches!(self, EntryState::On { .. })
    }
}

fn entry_state(key: &str) -> EntryState {
    let cmd: Option<String> = RegKey::predef(HKEY_CURRENT_USER)
        .open_subkey(format!(r"{key}\command"))
        .and_then(|k| k.get_value(""))
        .ok();
    match cmd.as_deref().and_then(command_exe) {
        None => EntryState::Off,
        Some(exe) => {
            let stale = !exe.is_file() || !same_path(&exe, &target_exe());
            EntryState::On { exe, stale }
        }
    }
}

fn write_verb(key: &str, title: &str, args: &str, extra: &[(&str, &str)]) -> Result<(), String> {
    let exe = target_exe();
    let hkcu = RegKey::predef(HKEY_CURRENT_USER);
    let (k, _) = hkcu.create_subkey(key).map_err(|e| e.to_string())?;
    k.set_value("MUIVerb", &title).map_err(|e| e.to_string())?;
    k.set_value("Icon", &format!("{},0", exe.display())).map_err(|e| e.to_string())?;
    for (name, value) in extra {
        k.set_value(name, value).map_err(|e| e.to_string())?;
    }
    let (c, _) = hkcu.create_subkey(format!(r"{key}\command")).map_err(|e| e.to_string())?;
    let cmd = if args.is_empty() { quote_arg(&exe) } else { format!("{} {args}", quote_arg(&exe)) };
    c.set_value("", &cmd).map_err(|e| e.to_string())
}

fn delete_key(key: &str) -> Result<(), String> {
    match RegKey::predef(HKEY_CURRENT_USER).delete_subkey_all(key) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e.to_string()),
    }
}

/// "RustTM" in the desktop's right-click menu.
pub fn desktop_menu() -> EntryState {
    entry_state(DESKTOP_KEY)
}

pub fn set_desktop_menu(on: bool) -> Result<(), String> {
    let r = if on { write_verb(DESKTOP_KEY, "RustTM", "", &[("Position", "Bottom")]) } else { delete_key(DESKTOP_KEY) };
    notify_shell();
    r
}

/// "What's locking this? (RustTM)" on files and folders in Explorer.
pub fn locks_menu() -> EntryState {
    match (entry_state(FILE_LOCKS_KEY), entry_state(DIR_LOCKS_KEY)) {
        (EntryState::Off, EntryState::Off) => EntryState::Off,
        (EntryState::On { exe, stale }, EntryState::Off) | (EntryState::Off, EntryState::On { exe, stale }) => {
            // Half registered: report as stale so "Update" repairs it.
            let _ = stale;
            EntryState::On { exe, stale: true }
        }
        (EntryState::On { exe, stale: a }, EntryState::On { stale: b, .. }) => EntryState::On { exe, stale: a || b },
    }
}

pub fn set_locks_menu(on: bool) -> Result<(), String> {
    let r = if on {
        let extra = [("MultiSelectModel", "Single")];
        let args = format!("{} \"%1\"", super::launch_args::LOCKS_FLAG);
        write_verb(FILE_LOCKS_KEY, "What's locking this? (RustTM)", &args, &extra)
            .and_then(|_| write_verb(DIR_LOCKS_KEY, "What's locking this? (RustTM)", &args, &extra))
    } else {
        delete_key(FILE_LOCKS_KEY).and(delete_key(DIR_LOCKS_KEY))
    };
    notify_shell();
    r
}

/// Windows 11 "Show more options" switched off (full classic menu).
pub fn classic_menu() -> bool {
    RegKey::predef(HKEY_CURRENT_USER).open_subkey(format!(r"{CLASSIC_KEY}\InprocServer32")).is_ok()
}

pub fn set_classic_menu(on: bool) -> Result<(), String> {
    if on {
        let (k, _) = RegKey::predef(HKEY_CURRENT_USER)
            .create_subkey(format!(r"{CLASSIC_KEY}\InprocServer32"))
            .map_err(|e| e.to_string())?;
        k.set_value("", &"").map_err(|e| e.to_string())
    } else {
        delete_key(CLASSIC_KEY)
    }
}

// ---------------- Explorer restart ----------------

fn shell_pid() -> Option<u32> {
    unsafe {
        let tray = FindWindowW(w!("Shell_TrayWnd"), PCWSTR::null()).ok()?;
        let mut pid = 0u32;
        GetWindowThreadProcessId(tray, Some(&mut pid));
        (pid != 0).then_some(pid)
    }
}

fn wait_until(timeout: Duration, mut done: impl FnMut() -> bool) -> bool {
    let start = Instant::now();
    while start.elapsed() < timeout {
        if done() {
            return true;
        }
        std::thread::sleep(Duration::from_millis(150));
    }
    done()
}

/// Restart the Windows shell (taskbar, desktop, File Explorer windows). Blocking.
///
/// Normal user: ask Explorer to exit cleanly (the same message "Exit Explorer" uses), then start
/// it again. Elevated: end it so Windows restarts it itself as the signed-in user — starting it
/// from an elevated process would give an elevated shell.
pub fn restart_explorer() -> Result<String, String> {
    let pid = shell_pid().ok_or("Explorer (the taskbar) isn't running.")?;
    let admin = super::winutil::is_admin();
    unsafe {
        let h = OpenProcess(PROCESS_SYNCHRONIZE | PROCESS_TERMINATE, false, pid).map_err(|e| e.message())?;
        let mut exited = false;
        if !admin && let Ok(tray) = FindWindowW(w!("Shell_TrayWnd"), PCWSTR::null()) {
            // WM_USER + 436: Explorer's own clean-exit request.
            let _ = PostMessageW(Some(tray), 0x0400 + 436, WPARAM(0), LPARAM(0));
            exited = WaitForSingleObject(h, 8000) == WAIT_OBJECT_0;
        }
        if !exited {
            let _ = TerminateProcess(h, 1);
            let _ = WaitForSingleObject(h, 5000);
        }
        let _ = CloseHandle(h);
    }
    // Windows usually restarts a shell that was ended; give it a moment.
    if wait_until(Duration::from_millis(if admin { 5000 } else { 1500 }), || shell_pid().is_some()) {
        return Ok("Explorer restarted.".into());
    }
    let windir = std::env::var("windir").unwrap_or_else(|_| r"C:\Windows".into());
    let explorer = Path::new(&windir).join("explorer.exe");
    let started = if admin {
        // Basic-user token, so the new shell isn't elevated.
        std::process::Command::new(Path::new(&windir).join(r"System32\runas.exe"))
            .args(["/trustlevel:0x20000", &explorer.display().to_string()])
            .spawn()
    } else {
        std::process::Command::new(&explorer).spawn()
    };
    started.map_err(|e| format!("Couldn't start Explorer again: {e}. Press Ctrl+Shift+Esc → Run new task → explorer.exe"))?;
    if wait_until(Duration::from_secs(8), || shell_pid().is_some()) {
        Ok("Explorer restarted.".into())
    } else {
        Ok("Explorer is starting…".into())
    }
}

// ---------------- AppUserModelID, jump list, Start menu ----------------

/// Give this process RustTM's AppUserModelID. Must run before the window is created so the
/// taskbar button, the pinned icon and the jump list belong together.
pub fn set_process_app_id() {
    unsafe {
        let _ = SetCurrentProcessExplicitAppUserModelID(&HSTRING::from(APP_ID));
    }
}

/// Jump list tasks: (title, arguments, tooltip).
pub const JUMP_TASKS: &[(&str, &str, &str)] = &[
    ("Processes", "--page processes", "Open RustTM on the Processes page"),
    ("Performance", "--page performance", "Open RustTM on the Performance page"),
    ("Mini monitor", "--mini", "Show the small CPU / GPU / memory monitor"),
    ("Dynamic Island", "--island", "Show the Dynamic Island at the top of the screen"),
    ("Find what's locking a file…", "--page tools", "Open the file & folder unlocker"),
];

unsafe fn make_link(exe: &Path, args: &str, title: &str, tip: &str) -> windows::core::Result<IShellLinkW> {
    unsafe {
        let link: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER)?;
        link.SetPath(&HSTRING::from(exe.as_os_str()))?;
        if !args.is_empty() {
            link.SetArguments(&HSTRING::from(args))?;
        }
        if let Some(dir) = exe.parent() {
            link.SetWorkingDirectory(&HSTRING::from(dir.as_os_str()))?;
        }
        link.SetIconLocation(&HSTRING::from(exe.as_os_str()), 0)?;
        link.SetDescription(&HSTRING::from(tip))?;
        let store: IPropertyStore = link.cast()?;
        set_string_prop(&store, &PKEY_TITLE, title)?;
        set_string_prop(&store, &PKEY_APP_USER_MODEL_ID, APP_ID)?;
        store.Commit()?;
        Ok(link)
    }
}

/// (Re)build the jump list shown when right-clicking RustTM's taskbar button. Blocking.
pub fn refresh_jump_list() -> Result<(), String> {
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    com_thread(move || unsafe {
        let list: ICustomDestinationList = CoCreateInstance(&DestinationList, None, CLSCTX_INPROC_SERVER)?;
        list.SetAppID(&HSTRING::from(APP_ID))?;
        let mut slots = 0u32;
        let _removed: IObjectArray = list.BeginList(&mut slots)?;
        let tasks: IObjectCollection = CoCreateInstance(&EnumerableObjectCollection, None, CLSCTX_INPROC_SERVER)?;
        for (title, args, tip) in JUMP_TASKS {
            tasks.AddObject(&make_link(&exe, args, title, tip)?)?;
        }
        list.AddUserTasks(&tasks.cast::<IObjectArray>()?)?;
        list.CommitList()
    })
}

/// The jump list is stored by Windows, so it only needs rebuilding when the exe moved (or a
/// new version added tasks). Remembered in `%APPDATA%\RustTM\jumplist.txt`.
pub fn refresh_jump_list_if_needed() {
    let Ok(exe) = std::env::current_exe() else { return };
    let stamp = format!("v2|{}", exe.display());
    let marker = crate::settings::dir().map(|d| d.join("jumplist.txt"));
    if let Some(m) = &marker
        && std::fs::read_to_string(m).is_ok_and(|s| s == stamp)
    {
        return;
    }
    // The exe moved: a Start menu shortcut pointing at the old place would give the taskbar
    // button a blank icon, so refresh it too.
    if shortcut_exists() {
        let _ = create_shortcut();
    }
    if refresh_jump_list().is_ok()
        && let Some(m) = marker
    {
        if let Some(d) = m.parent() {
            let _ = std::fs::create_dir_all(d);
        }
        let _ = std::fs::write(m, stamp);
    }
}

/// `%APPDATA%\Microsoft\Windows\Start Menu\Programs\RustTM.lnk`
pub fn shortcut_path() -> Option<PathBuf> {
    let appdata = std::env::var_os("APPDATA")?;
    Some(PathBuf::from(appdata).join(r"Microsoft\Windows\Start Menu\Programs\RustTM.lnk"))
}

pub fn shortcut_exists() -> bool {
    shortcut_path().is_some_and(|p| p.is_file())
}

/// Create / refresh the Start menu shortcut (with the AppUserModelID, so a pin made from it
/// shows RustTM's jump list). Blocking.
pub fn create_shortcut() -> Result<PathBuf, String> {
    let path = shortcut_path().ok_or("%APPDATA% isn't set.")?;
    let exe = target_exe();
    let p = path.clone();
    com_thread(move || unsafe {
        let link = make_link(&exe, "", "RustTM", "RustTM — fast task manager")?;
        let file: IPersistFile = link.cast()?;
        file.Save(&HSTRING::from(p.as_os_str()), true)
    })?;
    Ok(path)
}

pub fn remove_shortcut() -> Result<(), String> {
    match shortcut_path() {
        Some(p) if p.exists() => std::fs::remove_file(p).map_err(|e| e.to_string()),
        _ => Ok(()),
    }
}

/// `RustTM.lnk` on the desktop (follows a desktop moved to OneDrive).
pub fn desktop_shortcut_path() -> Option<PathBuf> {
    use windows::Win32::UI::Shell::{FOLDERID_Desktop, KF_FLAG_DEFAULT, SHGetKnownFolderPath};
    unsafe {
        let p = SHGetKnownFolderPath(&FOLDERID_Desktop, KF_FLAG_DEFAULT, None).ok()?;
        let s = p.to_string().ok();
        CoTaskMemFree(Some(p.0 as *const c_void));
        Some(PathBuf::from(s?).join("RustTM.lnk"))
    }
}

pub fn desktop_shortcut_exists() -> bool {
    desktop_shortcut_path().is_some_and(|p| p.is_file())
}

/// Create / refresh the desktop shortcut. Blocking.
pub fn create_desktop_shortcut() -> Result<PathBuf, String> {
    let path = desktop_shortcut_path().ok_or("Couldn't find the desktop folder.")?;
    let exe = target_exe();
    let p = path.clone();
    com_thread(move || unsafe {
        let link = make_link(&exe, "", "RustTM", "RustTM — fast task manager")?;
        let file: IPersistFile = link.cast()?;
        file.Save(&HSTRING::from(p.as_os_str()), true)
    })?;
    Ok(path)
}

pub fn remove_desktop_shortcut() -> Result<(), String> {
    match desktop_shortcut_path() {
        Some(p) if p.exists() => std::fs::remove_file(p).map_err(|e| e.to_string()),
        _ => Ok(()),
    }
}

/// Remove RustTM's jump list (uninstall). Blocking.
pub fn delete_jump_list() -> Result<(), String> {
    com_thread(|| unsafe {
        let list: ICustomDestinationList = CoCreateInstance(&DestinationList, None, CLSCTX_INPROC_SERVER)?;
        list.DeleteList(&HSTRING::from(APP_ID))
    })
}

// ---------------- start with Windows ----------------

const RUN_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
/// Value name under HKCU\...\Run (also used by the installer and older RustTM versions).
pub const RUN_VALUE: &str = "RustTM";

/// What Windows runs at sign-in: RustTM's window, minimized and without taking the focus.
pub fn run_at_login_command() -> String {
    format!("{} {}", quote_arg(&target_exe()), super::launch_args::MINIMIZED_FLAG)
}

pub fn run_at_login() -> bool {
    RegKey::predef(HKEY_CURRENT_USER)
        .open_subkey(RUN_KEY)
        .and_then(|k| k.get_value::<String, _>(RUN_VALUE))
        .is_ok()
}

/// Windows remembers "disabled in Startup apps" separately (StartupApproved\Run); turning
/// startup on again has to clear that, or the Run entry is silently ignored.
pub fn clear_startup_disabled(value: &str) {
    use winreg::enums::KEY_ALL_ACCESS;
    const APPROVED: &str = r"Software\Microsoft\Windows\CurrentVersion\Explorer\StartupApproved\Run";
    if let Ok(k) = RegKey::predef(HKEY_CURRENT_USER).open_subkey_with_flags(APPROVED, KEY_ALL_ACCESS) {
        let _ = k.delete_value(value);
    }
}

pub fn set_run_at_login(on: bool) -> Result<(), String> {
    use winreg::enums::KEY_ALL_ACCESS;
    let hkcu = RegKey::predef(HKEY_CURRENT_USER);
    if on {
        let (k, _) = hkcu.create_subkey(RUN_KEY).map_err(|e| e.to_string())?;
        k.set_value(RUN_VALUE, &run_at_login_command()).map_err(|e| e.to_string())?;
        clear_startup_disabled(RUN_VALUE);
        Ok(())
    } else {
        match hkcu.open_subkey_with_flags(RUN_KEY, KEY_ALL_ACCESS) {
            Ok(k) => match k.delete_value(RUN_VALUE) {
                Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e.to_string()),
                _ => Ok(()),
            },
            Err(_) => Ok(()),
        }
    }
}

// ---------------- Windows 11 context menu (sparse package) ----------------
//
// Windows 11's first-level right-click menu only shows extensions that come from a *packaged*
// app (IExplorerCommand registered through an MSIX manifest). RustTM ships a tiny "sparse"
// package (RustTM.ContextMenu.msix: just a manifest + logos) whose files live in RustTM's
// install folder (`-ExternalLocation`): rusttm_shellext.dll implements the menu and starts
// rusttm.exe. Windows only accepts signed packages from a trusted publisher, so the package's
// self-made certificate (RustTM.cer, CN=RustTM) is added to the machine's "Trusted People"
// store once (needs admin). The package is registered per user, without admin.

/// Package identity name in packaging/AppxManifest.xml.
pub const PACKAGE_NAME: &str = "RustTM.ContextMenu";
pub const PACKAGE_FILE: &str = "RustTM.ContextMenu.msix";
pub const SHELLEXT_DLL: &str = "rusttm_shellext.dll";
pub const CERT_FILE: &str = "RustTM.cer";

/// The files the Windows 11 menu needs, next to an installed rusttm.exe.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ModernFiles {
    pub dir: PathBuf,
    pub msix: PathBuf,
    pub cert: PathBuf,
}

/// The package files next to `exe`, if they are all there.
pub fn modern_files_for(exe: &Path) -> Option<ModernFiles> {
    let dir = exe.parent()?.to_path_buf();
    let f = ModernFiles { msix: dir.join(PACKAGE_FILE), cert: dir.join(CERT_FILE), dir: dir.clone() };
    (f.msix.is_file() && f.cert.is_file() && dir.join(SHELLEXT_DLL).is_file() && dir.join("rusttm.exe").is_file())
        .then_some(f)
}

/// The package files next to the exe that shell entries use (normally the installed copy).
pub fn modern_files() -> Option<ModernFiles> {
    modern_files_for(&target_exe())
}

/// Is the package registered for this user? (Registry view of the AppX repository; instant.)
pub fn modern_menu_registered() -> bool {
    const REPO: &str = r"Software\Classes\Local Settings\Software\Microsoft\Windows\CurrentVersion\AppModel\Repository\Packages";
    let prefix = format!("{}_", PACKAGE_NAME.to_ascii_lowercase());
    RegKey::predef(HKEY_CURRENT_USER)
        .open_subkey(REPO)
        .map(|k| k.enum_keys().flatten().any(|n| n.to_ascii_lowercase().starts_with(&prefix)))
        .unwrap_or(false)
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ModernStatus {
    pub registered: bool,
    /// Package files next to the installed exe (None: not installed with RustTM-Setup).
    pub files: Option<ModernFiles>,
    /// The package certificate is in LocalMachine\TrustedPeople.
    pub trusted: bool,
}

pub fn modern_status() -> ModernStatus {
    let files = modern_files();
    let trusted = files.as_ref().is_some_and(|f| cert_trusted(&f.cert));
    ModernStatus { registered: modern_menu_registered(), files, trusted }
}

fn open_trusted_people(write: bool) -> Option<windows::Win32::Security::Cryptography::HCERTSTORE> {
    use windows::Win32::Security::Cryptography::{
        CERT_OPEN_STORE_FLAGS, CERT_QUERY_ENCODING_TYPE, CERT_STORE_OPEN_EXISTING_FLAG, CERT_STORE_PROV_SYSTEM_W,
        CERT_STORE_READONLY_FLAG, CERT_SYSTEM_STORE_LOCAL_MACHINE, CertOpenStore,
    };
    let name: Vec<u16> = "TrustedPeople".encode_utf16().chain(std::iter::once(0)).collect();
    let mut flags = CERT_OPEN_STORE_FLAGS(CERT_SYSTEM_STORE_LOCAL_MACHINE);
    if !write {
        flags |= CERT_STORE_READONLY_FLAG | CERT_STORE_OPEN_EXISTING_FLAG;
    }
    unsafe {
        CertOpenStore(CERT_STORE_PROV_SYSTEM_W, CERT_QUERY_ENCODING_TYPE(0), None, flags, Some(name.as_ptr() as *const c_void))
            .ok()
    }
}

/// Run `f` with the certificate in `cer` (DER or Base64 .cer) found in Trusted People.
/// With `write`, `f` must consume the context (delete it).
fn with_trusted_cert<R>(cer: &Path, write: bool, f: impl FnOnce(*const windows::Win32::Security::Cryptography::CERT_CONTEXT) -> R) -> Option<R> {
    use windows::Win32::Security::Cryptography::{
        CERT_FIND_EXISTING, CertCloseStore, CertCreateCertificateContext, CertFindCertificateInStore,
        CertFreeCertificateContext, PKCS_7_ASN_ENCODING, X509_ASN_ENCODING,
    };
    let der = cert_der(cer)?;
    let store = open_trusted_people(write)?;
    unsafe {
        let enc = X509_ASN_ENCODING | PKCS_7_ASN_ENCODING;
        let mine = CertCreateCertificateContext(enc, &der);
        let mut out = None;
        if !mine.is_null() {
            let found = CertFindCertificateInStore(store, enc, 0, CERT_FIND_EXISTING, Some(mine as *const c_void), None);
            if !found.is_null() {
                out = Some(f(found));
                // `write` = the caller deletes it (CertDeleteCertificateFromStore frees it).
                if !write {
                    let _ = CertFreeCertificateContext(Some(found));
                }
            }
            let _ = CertFreeCertificateContext(Some(mine));
        }
        let _ = CertCloseStore(Some(store), 0);
        out
    }
}

/// A .cer file's DER bytes (accepts Base64 "-----BEGIN CERTIFICATE-----" files too).
fn cert_der(cer: &Path) -> Option<Vec<u8>> {
    let bytes = std::fs::read(cer).ok()?;
    if !bytes.starts_with(b"-----BEGIN") {
        return Some(bytes);
    }
    let text = String::from_utf8_lossy(&bytes);
    let b64: String = text.lines().filter(|l| !l.starts_with("-----")).collect::<String>();
    base64_decode(b64.trim())
}

fn base64_decode(s: &str) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity(s.len() * 3 / 4);
    let (mut acc, mut bits) = (0u32, 0u32);
    for c in s.bytes() {
        let v = match c {
            b'A'..=b'Z' => c - b'A',
            b'a'..=b'z' => c - b'a' + 26,
            b'0'..=b'9' => c - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            b'=' | b'\r' | b'\n' | b' ' => continue,
            _ => return None,
        } as u32;
        acc = (acc << 6) | v;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((acc >> bits) as u8);
        }
    }
    Some(out)
}

/// Is the package certificate in LocalMachine\TrustedPeople? (No admin needed to read.)
pub fn cert_trusted(cer: &Path) -> bool {
    with_trusted_cert(cer, false, |_| ()).is_some()
}

/// Add the package certificate to LocalMachine\TrustedPeople. Needs admin.
pub fn trust_cert(cer: &Path) -> Result<(), String> {
    use windows::Win32::Security::Cryptography::{
        CERT_STORE_ADD_REPLACE_EXISTING, CertAddEncodedCertificateToStore, CertCloseStore, PKCS_7_ASN_ENCODING,
        X509_ASN_ENCODING,
    };
    let der = cert_der(cer).ok_or_else(|| format!("Can't read {}", cer.display()))?;
    let store = open_trusted_people(true).ok_or("Can't open the Trusted People certificate store (needs administrator).")?;
    unsafe {
        let r = CertAddEncodedCertificateToStore(
            Some(store),
            X509_ASN_ENCODING | PKCS_7_ASN_ENCODING,
            &der,
            CERT_STORE_ADD_REPLACE_EXISTING,
            None,
        );
        let _ = CertCloseStore(Some(store), 0);
        r.map_err(|e| format!("Couldn't add the certificate: {}", e.message()))
    }
}

/// Remove the package certificate from LocalMachine\TrustedPeople. Needs admin.
pub fn untrust_cert(cer: &Path) -> Result<(), String> {
    use windows::Win32::Security::Cryptography::CertDeleteCertificateFromStore;
    // CertDeleteCertificateFromStore frees the context it is given.
    match with_trusted_cert(cer, true, |c| unsafe { CertDeleteCertificateFromStore(c) }) {
        None => Ok(()), // not there
        Some(r) => r.map_err(|e| format!("Couldn't remove the certificate: {}", e.message())),
    }
}

/// `'text'` for PowerShell.
fn ps_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', "''"))
}

/// Run a Windows PowerShell 5.1 script hidden; Err = its error message.
fn powershell(script: &str) -> Result<(), String> {
    use std::os::windows::process::CommandExt;
    let windir = std::env::var("SystemRoot").unwrap_or_else(|_| r"C:\Windows".into());
    let ps = Path::new(&windir).join(r"System32\WindowsPowerShell\v1.0\powershell.exe");
    let wrapped = format!(
        "$ErrorActionPreference='Stop'; $ProgressPreference='SilentlyContinue'; \
         try {{ {script} }} catch {{ [Console]::Error.WriteLine($_.Exception.Message); exit 1 }}"
    );
    let out = std::process::Command::new(ps)
        .args(["-NoProfile", "-NonInteractive", "-ExecutionPolicy", "Bypass", "-Command", &wrapped])
        .creation_flags(super::winutil::CREATE_NO_WINDOW)
        .output()
        .map_err(|e| format!("Couldn't start PowerShell: {e}"))?;
    if out.status.success() {
        return Ok(());
    }
    let err = String::from_utf8_lossy(&out.stderr).trim().to_string();
    Err(if err.is_empty() { "PowerShell reported an error.".into() } else { err })
}

/// Register the Windows 11 menu for this user (Add-AppxPackage -ExternalLocation). Needs the
/// certificate to be trusted first; with `allow_elevate` this asks for admin (UAC) to trust it.
/// Blocking (a few seconds).
pub fn register_modern_menu(allow_elevate: bool) -> Result<String, String> {
    let f = modern_files().ok_or(
        "The Windows 11 menu files aren't installed. Install RustTM with RustTM-Setup.exe (build.bat makes it in dist\\).",
    )?;
    if !cert_trusted(&f.cert) {
        if !allow_elevate {
            return Err("RustTM's certificate isn't trusted on this PC (administrator permission wasn't given).".into());
        }
        let exe = f.dir.join("rusttm.exe");
        let code = run_elevated_exe_and_wait(&exe, "--setup-admin trust-cert", Duration::from_secs(120))?;
        if code != 0 || !cert_trusted(&f.cert) {
            return Err("Couldn't add RustTM's certificate to Trusted People.".into());
        }
    }
    // Remove + add: works for upgrades and re-registering the same version.
    let script = format!(
        "Get-AppxPackage -Name {name} | Remove-AppxPackage; \
         Add-AppxPackage -Path {msix} -ExternalLocation {dir}",
        name = ps_quote(PACKAGE_NAME),
        msix = ps_quote(&f.msix.display().to_string()),
        dir = ps_quote(&f.dir.display().to_string()),
    );
    powershell(&script).map_err(|e| format!("Windows didn't accept the menu package: {e}"))?;
    notify_shell();
    Ok("RustTM is now in the Windows 11 right-click menu.".into())
}

/// Unregister the Windows 11 menu for this user. Blocking.
pub fn unregister_modern_menu() -> Result<String, String> {
    powershell(&format!("Get-AppxPackage -Name {} | Remove-AppxPackage", ps_quote(PACKAGE_NAME)))?;
    notify_shell();
    Ok("Removed RustTM from the Windows 11 right-click menu.".into())
}

// ---------------- the main window's icon and taskbar identity ----------------

/// Give the main window RustTM's icon at the exact sizes Windows wants (taskbar, Alt+Tab,
/// title bar), from the exe's own icon resource, and tie its taskbar button to RustTM's
/// AppUserModelID with a relaunch command + icon (what the taskbar shows for a pinned or
/// grouped button). Call on the window's thread.
pub fn apply_window_identity(hwnd: isize) {
    use windows::Win32::Foundation::LPARAM as LP;
    use windows::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows::Win32::UI::HiDpi::{GetDpiForWindow, GetSystemMetricsForDpi};
    use windows::Win32::UI::Shell::PropertiesSystem::SHGetPropertyStoreForWindow;
    use windows::Win32::UI::WindowsAndMessaging::{
        GCLP_HICON, GCLP_HICONSM, ICON_BIG, ICON_SMALL, IMAGE_ICON, LR_DEFAULTCOLOR, LoadImageW, SM_CXICON,
        SM_CXSMICON, SendMessageW, SetClassLongPtrW, WM_SETICON,
    };
    let h = HWND(hwnd as *mut c_void);
    unsafe {
        if let Ok(module) = GetModuleHandleW(None) {
            let dpi = GetDpiForWindow(h).max(96);
            for (which, metric, class_slot) in [(ICON_BIG, SM_CXICON, GCLP_HICON), (ICON_SMALL, SM_CXSMICON, GCLP_HICONSM)] {
                let size = GetSystemMetricsForDpi(metric, dpi).max(16);
                // Resource id 1 = the icon build.rs embeds.
                if let Ok(icon) = LoadImageW(Some(module.into()), PCWSTR(std::ptr::without_provenance(1)), IMAGE_ICON, size, size, LR_DEFAULTCOLOR)
                    && !icon.is_invalid()
                {
                    SendMessageW(h, WM_SETICON, Some(WPARAM(which as usize)), Some(LP(icon.0 as isize)));
                    SetClassLongPtrW(h, class_slot, icon.0 as isize);
                }
            }
        }
        let Ok(exe) = std::env::current_exe() else { return };
        if let Ok(store) = SHGetPropertyStoreForWindow::<IPropertyStore>(h) {
            const PKEY_RELAUNCH_COMMAND: PROPERTYKEY = PROPERTYKEY { fmtid: PKEY_APP_USER_MODEL_ID.fmtid, pid: 2 };
            const PKEY_RELAUNCH_ICON: PROPERTYKEY = PROPERTYKEY { fmtid: PKEY_APP_USER_MODEL_ID.fmtid, pid: 3 };
            const PKEY_RELAUNCH_NAME: PROPERTYKEY = PROPERTYKEY { fmtid: PKEY_APP_USER_MODEL_ID.fmtid, pid: 4 };
            let target = target_exe();
            let _ = set_string_prop(&store, &PKEY_APP_USER_MODEL_ID, APP_ID);
            let _ = set_string_prop(&store, &PKEY_RELAUNCH_COMMAND, &quote_arg(&target));
            let _ = set_string_prop(&store, &PKEY_RELAUNCH_NAME, "RustTM");
            let _ = set_string_prop(&store, &PKEY_RELAUNCH_ICON, &format!("{},-1", exe.display()));
        }
    }
}

// ---------------- pickers, recycle bin, elevation ----------------

/// The native "Open" dialog for a file or a folder. Blocking (run it on a worker thread).
/// `owner` is the HWND (as isize) the dialog should be modal to.
pub fn pick_path(folder: bool, owner: Option<isize>) -> Option<PathBuf> {
    com_thread(move || unsafe {
        let dlg: IFileOpenDialog = CoCreateInstance(&FileOpenDialog, None, CLSCTX_INPROC_SERVER)?;
        let mut opts = dlg.GetOptions()? | FOS_FORCEFILESYSTEM;
        if folder {
            opts |= FOS_PICKFOLDERS;
        }
        dlg.SetOptions(opts)?;
        dlg.SetTitle(&HSTRING::from(if folder {
            "Pick a folder to check what's using it"
        } else {
            "Pick a file to check what's using it"
        }))?;
        dlg.Show(owner.map(|h| HWND(h as *mut c_void)))?;
        let item = dlg.GetResult()?;
        let name = item.GetDisplayName(SIGDN_FILESYSPATH)?;
        let path = name.to_string().map_err(|_| windows::core::Error::empty());
        CoTaskMemFree(Some(name.0 as *const c_void));
        Ok(PathBuf::from(path?))
    })
    .ok()
}

/// Move a file or folder to the Recycle Bin (Windows asks first if it can't be recycled).
pub fn recycle(path: &Path) -> Result<(), String> {
    let mut from: Vec<u16> = path.as_os_str().encode_wide().collect();
    from.extend([0, 0]);
    com_thread(move || unsafe {
        let mut op = SHFILEOPSTRUCTW {
            wFunc: FO_DELETE,
            pFrom: PCWSTR(from.as_ptr()),
            fFlags: (FOF_ALLOWUNDO.0 | FOF_NOCONFIRMATION.0 | FOF_SILENT.0 | FOF_NOERRORUI.0 | FOF_WANTNUKEWARNING.0)
                as u16,
            ..Default::default()
        };
        let r = SHFileOperationW(&mut op);
        if r != 0 {
            return Err(windows::core::Error::new(HRESULT::from_win32(r as u32), "Windows couldn't delete it"));
        }
        if op.fAnyOperationsAborted.as_bool() {
            return Err(windows::core::Error::new(HRESULT(0x8007_04C7_u32 as i32), "Cancelled"));
        }
        Ok(())
    })
    .map_err(|e| format!("Couldn't delete it: {e}"))
}

/// Start this exe elevated (UAC) with `args`, hidden, and wait for its exit code.
pub fn run_elevated_and_wait(args: &str, timeout: Duration) -> Result<i32, String> {
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    run_elevated_exe_and_wait(&exe, args, timeout)
}

/// Start `exe` elevated (UAC) with `args`, hidden, and wait for its exit code.
pub fn run_elevated_exe_and_wait(exe: &Path, args: &str, timeout: Duration) -> Result<i32, String> {
    let file = wide(exe.as_os_str());
    let params = wide(std::ffi::OsStr::new(args));
    let mut info = SHELLEXECUTEINFOW {
        cbSize: std::mem::size_of::<SHELLEXECUTEINFOW>() as u32,
        fMask: SEE_MASK_NOCLOSEPROCESS | SEE_MASK_NOASYNC,
        lpVerb: w!("runas"),
        lpFile: PCWSTR(file.as_ptr()),
        lpParameters: PCWSTR(params.as_ptr()),
        nShow: SW_HIDE.0,
        ..Default::default()
    };
    unsafe { ShellExecuteExW(&mut info) }.map_err(|_| "Administrator permission was not given.".to_string())?;
    if info.hProcess.is_invalid() {
        return Err("The helper didn't start.".into());
    }
    unsafe {
        let waited = WaitForSingleObject(info.hProcess, timeout.as_millis().min(u32::MAX as u128) as u32);
        let mut code = 1u32;
        let ok = GetExitCodeProcess(info.hProcess, &mut code).is_ok();
        let _ = CloseHandle(info.hProcess);
        if waited != WAIT_OBJECT_0 || !ok {
            return Err("The helper didn't finish in time.".into());
        }
        Ok(code as i32)
    }
}

/// Relaunch RustTM elevated with `args` (normal window). True if UAC was accepted.
pub fn relaunch_elevated(args: &str) -> bool {
    let Ok(exe) = std::env::current_exe() else { return false };
    let file = wide(exe.as_os_str());
    let params = wide(std::ffi::OsStr::new(args));
    let mut info = SHELLEXECUTEINFOW {
        cbSize: std::mem::size_of::<SHELLEXECUTEINFOW>() as u32,
        lpVerb: w!("runas"),
        lpFile: PCWSTR(file.as_ptr()),
        lpParameters: PCWSTR(params.as_ptr()),
        nShow: windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL.0,
        ..Default::default()
    };
    unsafe { ShellExecuteExW(&mut info) }.is_ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exe_from_command() {
        assert_eq!(command_exe(r#""C:\Program Files\RustTM\rusttm.exe" --locks "%1""#), Some(PathBuf::from(r"C:\Program Files\RustTM\rusttm.exe")));
        assert_eq!(command_exe(r"C:\x\r.exe --a"), Some(PathBuf::from(r"C:\x\r.exe")));
        assert_eq!(quote_arg(Path::new(r"C:\")), "\"C:\\\\\"");
    }
}
