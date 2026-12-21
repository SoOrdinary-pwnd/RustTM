//! "Replace Task Manager": open RustTM from Ctrl+Shift+Esc, the taskbar menu and Ctrl+Alt+Del.
//!
//! Uses the same mechanism as Process Explorer: the `Debugger` value under
//! `HKLM\...\Image File Execution Options\taskmgr.exe`. Windows then starts the debugger
//! (RustTM) with taskmgr's path + arguments appended; RustTM ignores those arguments.
//!
//! Security: the machine-wide hook only ever points at `C:\Program Files\RustTM\rusttm.exe`,
//! which only administrators can write, never at a user-writable build folder.
//! Writing HKLM / Program Files needs admin, so a non-elevated RustTM relaunches itself
//! elevated with `--taskmgr-hook <install|uninstall|update>`; that process does only that
//! and exits with a status code.

use std::os::windows::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use winreg::RegKey;
use winreg::enums::{HKEY_LOCAL_MACHINE, KEY_ALL_ACCESS, KEY_READ, KEY_WOW64_64KEY};

const IFEO_PARENT: &str = r"SOFTWARE\Microsoft\Windows NT\CurrentVersion\Image File Execution Options";
const IFEO: &str = r"SOFTWARE\Microsoft\Windows NT\CurrentVersion\Image File Execution Options\taskmgr.exe";
pub const CLI_FLAG: &str = "--taskmgr-hook";

const EXIT_OK: i32 = 0;
const EXIT_COPY: i32 = 10;
const EXIT_REGISTRY: i32 = 11;
const EXIT_NOT_OURS: i32 = 12;
const EXIT_BAD_ARGS: i32 = 13;
const EXIT_NOT_INSTALLED: i32 = 14;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    Install,
    /// Install even though another tool (e.g. Process Explorer) owns the hook.
    InstallForce,
    Uninstall,
    Update,
}

impl Action {
    fn arg(self) -> &'static str {
        match self {
            Action::Install => "install",
            Action::InstallForce => "install-force",
            Action::Uninstall => "uninstall",
            Action::Update => "update",
        }
    }
    fn parse(s: &str) -> Option<Self> {
        Some(match s {
            "install" => Action::Install,
            "install-force" => Action::InstallForce,
            "uninstall" => Action::Uninstall,
            "update" => Action::Update,
            _ => return None,
        })
    }
}

pub fn install_dir() -> PathBuf {
    let pf = std::env::var("ProgramW6432")
        .or_else(|_| std::env::var("ProgramFiles"))
        .unwrap_or_else(|_| r"C:\Program Files".into());
    PathBuf::from(pf).join("RustTM")
}

pub fn installed_exe() -> PathBuf {
    install_dir().join("rusttm.exe")
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Hook {
    NotSet,
    /// Points at RustTM (path as written in the registry).
    Ours(String),
    /// Points at something else, e.g. Process Explorer.
    Other(String),
}

pub fn debugger_value() -> Option<String> {
    RegKey::predef(HKEY_LOCAL_MACHINE)
        .open_subkey_with_flags(IFEO, KEY_READ | KEY_WOW64_64KEY)
        .and_then(|k| k.get_value::<String, _>("Debugger"))
        .ok()
        .filter(|s| !s.trim().is_empty())
}

pub fn hook() -> Hook {
    match debugger_value() {
        None => Hook::NotSet,
        Some(v) if v.to_ascii_lowercase().contains("rusttm") => Hook::Ours(v),
        Some(v) => Hook::Other(v),
    }
}

#[derive(Clone, Debug)]
pub struct Status {
    pub hook: Hook,
    pub installed: bool,
    /// The installed copy differs from the exe that is running now.
    pub outdated: bool,
    /// This process *is* the installed copy.
    pub running_installed: bool,
}

fn same_path(a: &Path, b: &Path) -> bool {
    match (a.canonicalize(), b.canonicalize()) {
        (Ok(a), Ok(b)) => a.as_os_str().eq_ignore_ascii_case(b.as_os_str()),
        _ => false,
    }
}

fn stamp(p: &Path) -> Option<(u64, SystemTime)> {
    let m = std::fs::metadata(p).ok()?;
    Some((m.len(), m.modified().ok()?))
}

pub fn status() -> Status {
    let inst = installed_exe();
    let installed = inst.is_file();
    let me = std::env::current_exe().ok();
    let running_installed = installed && me.as_deref().is_some_and(|m| same_path(m, &inst));
    let outdated = installed && !running_installed && me.as_deref().and_then(stamp) != stamp(&inst);
    Status { hook: hook(), installed, outdated, running_installed }
}

// ---------------- elevated work ----------------

/// Copy the running exe into Program Files. Works even if the installed copy is running:
/// a running exe can be renamed, so the old one is moved aside first.
pub(crate) fn copy_self() -> Result<(), String> {
    let src = std::env::current_exe().map_err(|e| e.to_string())?;
    let dest = installed_exe();
    if same_path(&src, &dest) {
        return Ok(());
    }
    let dir = install_dir();
    std::fs::create_dir_all(&dir).map_err(|e| format!("Can't create {}: {e}", dir.display()))?;
    // Clean up copies moved aside earlier (ignore ones still running).
    if let Ok(rd) = std::fs::read_dir(&dir) {
        for e in rd.flatten() {
            let n = e.file_name().to_string_lossy().to_ascii_lowercase();
            if n.starts_with("rusttm.old") && n.ends_with(".exe") {
                let _ = std::fs::remove_file(e.path());
            }
        }
    }
    if std::fs::copy(&src, &dest).is_ok() {
        return Ok(());
    }
    let stamp = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
    let aside = dir.join(format!("rusttm.old-{stamp}.exe"));
    std::fs::rename(&dest, &aside).map_err(|e| format!("The installed copy is locked: {e}"))?;
    std::fs::copy(&src, &dest).map(|_| ()).map_err(|e| {
        let _ = std::fs::rename(&aside, &dest);
        format!("Copy failed: {e}")
    })
}

fn write_hook() -> Result<(), String> {
    let (k, _) = RegKey::predef(HKEY_LOCAL_MACHINE)
        .create_subkey_with_flags(IFEO, KEY_ALL_ACCESS | KEY_WOW64_64KEY)
        .map_err(|e| e.to_string())?;
    k.set_value("Debugger", &format!("\"{}\"", installed_exe().display())).map_err(|e| e.to_string())
}

fn remove_hook(force: bool) -> Result<(), i32> {
    let hklm = RegKey::predef(HKEY_LOCAL_MACHINE);
    let Ok(k) = hklm.open_subkey_with_flags(IFEO, KEY_ALL_ACCESS | KEY_WOW64_64KEY) else {
        return Ok(()); // nothing to remove
    };
    match k.get_value::<String, _>("Debugger") {
        Ok(v) if !force && !v.to_ascii_lowercase().contains("rusttm") => return Err(EXIT_NOT_OURS),
        Ok(_) => k.delete_value("Debugger").map_err(|_| EXIT_REGISTRY)?,
        Err(_) => {}
    }
    // Remove the taskmgr.exe key if we left it empty.
    if let Ok(info) = k.query_info()
        && info.values == 0
        && info.sub_keys == 0
    {
        drop(k);
        if let Ok(parent) = hklm.open_subkey_with_flags(IFEO_PARENT, KEY_ALL_ACCESS | KEY_WOW64_64KEY) {
            let _ = parent.delete_subkey("taskmgr.exe");
        }
    }
    Ok(())
}

fn perform(action: Action) -> i32 {
    match action {
        Action::Install | Action::InstallForce => {
            if action == Action::Install && matches!(hook(), Hook::Other(_)) {
                return EXIT_NOT_OURS;
            }
            if copy_self().is_err() {
                return EXIT_COPY;
            }
            if write_hook().is_err() {
                return EXIT_REGISTRY;
            }
            EXIT_OK
        }
        Action::Update => {
            if !installed_exe().is_file() && hook() == Hook::NotSet {
                return EXIT_NOT_INSTALLED;
            }
            if copy_self().is_err() { EXIT_COPY } else { EXIT_OK }
        }
        Action::Uninstall => {
            if let Err(code) = remove_hook(false) {
                return code;
            }
            // Remove the installed copy unless it is the one running right now, or the
            // "always run as administrator" task still uses it.
            if !super::admin_task::exists() {
                let _ = std::fs::remove_file(installed_exe());
                let _ = std::fs::remove_dir(install_dir());
            }
            EXIT_OK
        }
    }
}

/// Called first thing in `main`. If RustTM was started as the elevated helper, do the job and
/// return the process exit code.
pub fn run_cli() -> Option<i32> {
    let args: Vec<String> = std::env::args().collect();
    let i = args.iter().position(|a| a == CLI_FLAG)?;
    Some(match args.get(i + 1).and_then(|a| Action::parse(a)) {
        Some(a) => perform(a),
        None => EXIT_BAD_ARGS,
    })
}

fn describe(action: Action, code: i32) -> Result<String, String> {
    match code {
        EXIT_OK => Ok(match action {
            Action::Install | Action::InstallForce => {
                "Done: Ctrl+Shift+Esc, the taskbar menu and Ctrl+Alt+Del now open RustTM.".into()
            }
            Action::Update => "Installed copy updated.".into(),
            Action::Uninstall => "Windows Task Manager restored.".into(),
        }),
        EXIT_COPY => Err(format!("Couldn't copy RustTM to {}. Close the installed copy and try again.", install_dir().display())),
        EXIT_REGISTRY => Err("Couldn't write the registry (Image File Execution Options).".into()),
        EXIT_NOT_OURS => Err("Another program is set to replace Task Manager; nothing was changed.".into()),
        EXIT_NOT_INSTALLED => Err("RustTM isn't installed as the Task Manager replacement yet.".into()),
        c => Err(format!("The helper failed (exit code {c}).")),
    }
}

/// Run `action` (blocking — call from a background thread). Elevates through UAC when needed.
pub fn request(action: Action) -> Result<String, String> {
    if super::winutil::is_admin() {
        return describe(action, perform(action));
    }
    let code = run_elevated_helper(action)?;
    describe(action, code)
}

fn wide(s: &std::ffi::OsStr) -> Vec<u16> {
    s.encode_wide().chain(std::iter::once(0)).collect()
}

fn run_elevated_helper(action: Action) -> Result<i32, String> {
    use windows::Win32::Foundation::{CloseHandle, WAIT_OBJECT_0};
    use windows::Win32::System::Threading::{GetExitCodeProcess, WaitForSingleObject};
    use windows::Win32::UI::Shell::{SEE_MASK_NOASYNC, SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW, ShellExecuteExW};
    use windows::Win32::UI::WindowsAndMessaging::SW_HIDE;
    use windows::core::{PCWSTR, w};

    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    let file = wide(exe.as_os_str());
    let params = wide(std::ffi::OsStr::new(&format!("{CLI_FLAG} {}", action.arg())));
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
        let waited = WaitForSingleObject(info.hProcess, 60_000);
        let mut code = 1u32;
        let ok = GetExitCodeProcess(info.hProcess, &mut code).is_ok();
        let _ = CloseHandle(info.hProcess);
        if waited != WAIT_OBJECT_0 || !ok {
            return Err("The helper didn't finish in time.".into());
        }
        Ok(code as i32)
    }
}
