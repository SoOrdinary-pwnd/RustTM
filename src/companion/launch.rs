//! Buttons that start other programs: the full RustTM window and Claude.

use std::path::PathBuf;

use windows::Win32::UI::WindowsAndMessaging::AllowSetForegroundWindow;

/// Let whatever we start next take the foreground (we just received the click).
pub fn allow_foreground() {
    const ASFW_ANY: u32 = u32::MAX;
    unsafe {
        let _ = AllowSetForegroundWindow(ASFW_ANY);
    }
}

/// Open (or focus, via its single-instance check) the main RustTM window.
pub fn open_rusttm() {
    allow_foreground();
    if let Ok(exe) = std::env::current_exe() {
        let _ = std::process::Command::new(exe).spawn();
    }
}

fn claude_protocol_registered() -> bool {
    use winreg::RegKey;
    use winreg::enums::{HKEY_CLASSES_ROOT, HKEY_CURRENT_USER};
    RegKey::predef(HKEY_CURRENT_USER).open_subkey(r"Software\Classes\claude").is_ok()
        || RegKey::predef(HKEY_CLASSES_ROOT).open_subkey("claude").is_ok()
}

/// Installed Claude desktop app, if any.
fn claude_exe() -> Option<PathBuf> {
    let local = std::env::var("LOCALAPPDATA").ok().map(PathBuf::from)?;
    let candidates = [
        local.join("AnthropicClaude").join("claude.exe"),
        local.join("Programs").join("claude").join("Claude.exe"),
        local.join("Programs").join("Claude").join("Claude.exe"),
    ];
    candidates.into_iter().find(|p| p.is_file())
}

/// Open Claude: the user's override (path or URL), else the desktop app, else the `claude://`
/// protocol (Microsoft Store install), else claude.ai in the browser.
pub fn open_claude(override_target: &str) {
    allow_foreground();
    let o = override_target.trim().trim_matches('"');
    if !o.is_empty() {
        crate::sys::winutil::open_target(o);
        return;
    }
    if let Some(exe) = claude_exe()
        && std::process::Command::new(&exe).spawn().is_ok()
    {
        return;
    }
    if claude_protocol_registered() {
        crate::sys::winutil::open_target("claude://");
        return;
    }
    crate::sys::winutil::open_url("https://claude.ai");
}
