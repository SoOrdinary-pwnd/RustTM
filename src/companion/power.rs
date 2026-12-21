//! The island's power menu: lock, sleep, restart, shut down. Only ever run from an explicit
//! click (restart / shut down after an "are you sure?" step in the island itself).
//! Restart and shut down are the normal, polite kind: apps get asked to close and can stop it
//! if there is unsaved work (no force flag).

use windows::Win32::Foundation::{CloseHandle, HANDLE, LUID};
use windows::Win32::Security::{
    AdjustTokenPrivileges, LUID_AND_ATTRIBUTES, LookupPrivilegeValueW, SE_PRIVILEGE_ENABLED, SE_SHUTDOWN_NAME,
    TOKEN_ADJUST_PRIVILEGES, TOKEN_PRIVILEGES, TOKEN_QUERY,
};
use windows::Win32::System::Power::SetSuspendState;
use windows::Win32::System::Shutdown::{
    EWX_HYBRID_SHUTDOWN, EWX_POWEROFF, EWX_REBOOT, EWX_SHUTDOWN, ExitWindowsEx, LockWorkStation, SHTDN_REASON_FLAG_PLANNED,
    SHTDN_REASON_MAJOR_OTHER, SHTDN_REASON_MINOR_OTHER,
};
use windows::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};
use windows::core::PCWSTR;

use super::island::PowerAction;

/// Restart / shut down need SeShutdownPrivilege enabled in our token.
fn enable_shutdown_privilege() -> bool {
    unsafe {
        let mut token = HANDLE::default();
        if OpenProcessToken(GetCurrentProcess(), TOKEN_ADJUST_PRIVILEGES | TOKEN_QUERY, &mut token).is_err() {
            return false;
        }
        let mut luid = LUID::default();
        let ok = LookupPrivilegeValueW(PCWSTR::null(), SE_SHUTDOWN_NAME, &mut luid).is_ok() && {
            let tp = TOKEN_PRIVILEGES {
                PrivilegeCount: 1,
                Privileges: [LUID_AND_ATTRIBUTES { Luid: luid, Attributes: SE_PRIVILEGE_ENABLED }],
            };
            AdjustTokenPrivileges(token, false, Some(&tp), 0, None, None).is_ok()
        };
        let _ = CloseHandle(token);
        ok
    }
}

pub fn run(a: PowerAction) {
    let reason = SHTDN_REASON_MAJOR_OTHER | SHTDN_REASON_MINOR_OTHER | SHTDN_REASON_FLAG_PLANNED;
    unsafe {
        match a {
            PowerAction::Lock => {
                let _ = LockWorkStation();
            }
            PowerAction::Sleep => {
                // Off the UI thread: the call returns only after the PC wakes up again.
                let _ = std::thread::Builder::new().name("companion-sleep".into()).spawn(|| {
                    let _ = SetSuspendState(false, false, false);
                });
            }
            PowerAction::Restart => {
                enable_shutdown_privilege();
                let _ = ExitWindowsEx(EWX_REBOOT, reason);
            }
            PowerAction::ShutDown => {
                enable_shutdown_privilege();
                // Like Start → Shut down (uses Fast Startup when it's on).
                if ExitWindowsEx(EWX_SHUTDOWN | EWX_POWEROFF | EWX_HYBRID_SHUTDOWN, reason).is_err() {
                    let _ = ExitWindowsEx(EWX_SHUTDOWN | EWX_POWEROFF, reason);
                }
            }
        }
    }
}
