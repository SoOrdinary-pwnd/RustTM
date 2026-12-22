//! Clears Windows' DNS cache. Newer versions of Windows 11 only let an administrator do that, and
//! the island (which has the button) runs as a normal user on purpose: so it is tried the plain
//! way first, then through the "always as administrator" task (no question), then with Windows'
//! permission prompt.

use std::path::Path;
use std::time::Duration;

use windows::Win32::Foundation::{CloseHandle, WAIT_OBJECT_0};
use windows::Win32::System::Threading::{CreateEventW, EVENT_MODIFY_STATE, OpenEventW, ResetEvent, SetEvent, WaitForSingleObject};
use windows::core::{PCWSTR, w};

/// One-shot launch: clear the cache and exit.
pub const FLUSH_FLAG: &str = "--flush-dns";
/// How the copy started by the task says "done"; it has no other way to answer.
const DONE: PCWSTR = w!("Local\\RustTM.DnsFlushed");

fn flush() -> Result<(), String> {
    let windir = std::env::var("SystemRoot").unwrap_or_else(|_| r"C:\Windows".into());
    let exe = Path::new(&windir).join(r"System32\ipconfig.exe");
    super::winutil::run_hidden(&exe.to_string_lossy(), &["/flushdns"]).map(|_| ()).map_err(|e| e.to_string())
}

/// `--flush-dns`, usually elevated. Exit code 0 = cleared.
pub fn run_cli() -> i32 {
    if flush().is_err() {
        return 1;
    }
    unsafe {
        if let Ok(h) = OpenEventW(EVENT_MODIFY_STATE, false, DONE) {
            let _ = SetEvent(h);
            let _ = CloseHandle(h);
        }
    }
    0
}

/// Through the scheduled task. False when it isn't set up or nothing came back.
fn by_task() -> bool {
    // An older copy in Program Files doesn't know the flag and would just open its window.
    let current = !super::taskmgr_hook::status().outdated;
    if !crate::settings::Settings::load().always_admin || !current || !super::admin_task::exists() {
        return false;
    }
    unsafe {
        let Ok(done) = CreateEventW(None, false, false, DONE) else { return false };
        let _ = ResetEvent(done);
        let ok = super::admin_task::launch(&[FLUSH_FLAG.to_string()]) && WaitForSingleObject(done, 10_000) == WAIT_OBJECT_0;
        let _ = CloseHandle(done);
        ok
    }
}

/// Clear the cache; asks for permission only if there is no other way. Blocking. The answer is
/// for the user, and short: the island is narrow.
pub fn request_flush() -> Result<String, String> {
    let done = || Ok("DNS cache cleared".to_string());
    let first = flush();
    if first.is_ok() || !super::winutil::is_admin() && by_task() {
        return done();
    }
    if super::winutil::is_admin() {
        return Err(first.err().filter(|e| !e.is_empty()).unwrap_or_else(|| "Windows couldn't clear it".into()));
    }
    match super::shell_integration::run_elevated_and_wait(FLUSH_FLAG, Duration::from_secs(60)) {
        Ok(0) => done(),
        Ok(_) => Err("Windows couldn't clear the DNS cache".into()),
        Err(_) => Err("Not cleared: permission wasn't given".into()),
    }
}

/// What Windows says to a normal user, for the self-test.
#[cfg(test)]
pub fn selftest() {
    println!("administrator: {}, plain flush: {:?}", super::winutil::is_admin(), flush());
    println!("task: {}, outdated copy: {}", super::admin_task::exists(), super::taskmgr_hook::status().outdated);
}
