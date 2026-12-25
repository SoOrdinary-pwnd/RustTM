//! The keyboard language of the window in front, for the dock.

use windows::Win32::Globalization::GetLocaleInfoW;
use windows::Win32::UI::Input::KeyboardAndMouse::{GetKeyboardLayout, GetKeyboardLayoutList};
use windows::Win32::UI::WindowsAndMessaging::{GUITHREADINFO, GetForegroundWindow, GetGUIThreadInfo, GetWindowThreadProcessId};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Lang {
    /// "ENG", "ع"
    pub short: String,
    /// "English (United States)"
    pub name: String,
}

const LOCALE_SLOCALIZEDDISPLAYNAME: u32 = 0x02;
const LOCALE_SISO639LANGNAME2: u32 = 0x67;

fn info(lang: u16, what: u32) -> String {
    let mut b = [0u16; 96];
    let n = unsafe { GetLocaleInfoW(u32::from(lang), what, Some(&mut b)) }.max(1) as usize;
    String::from_utf16_lossy(&b[..n - 1])
}

/// What Windows' own taskbar writes for languages that don't use Latin letters.
fn short(lang: u16, iso: &str) -> String {
    match lang & 0x3FF {
        0x01 => "ع".into(),
        0x29 => "فا".into(),
        0x20 => "ار".into(),
        0x0D => "עב".into(),
        0x08 => "ΕΛ".into(),
        0x19 => "РУС".into(),
        0x22 => "УКР".into(),
        0x02 => "БГ".into(),
        _ => iso.to_uppercase(),
    }
}

/// `None` with a single language: there is nothing to tell apart. `last` stays when the window
/// in front doesn't say.
pub fn now(last: Option<&Lang>) -> Option<Lang> {
    if unsafe { GetKeyboardLayoutList(None) } < 2 {
        return None;
    }
    let id = unsafe {
        let front = GetForegroundWindow();
        let t = GetWindowThreadProcessId(front, None);
        // Store apps: the part that takes the keys lives in another process than the frame.
        let mut g = GUITHREADINFO { cbSize: std::mem::size_of::<GUITHREADINFO>() as u32, ..Default::default() };
        let focus = (GetGUIThreadInfo(t, &mut g).is_ok() && !g.hwndFocus.is_invalid()).then(|| GetWindowThreadProcessId(g.hwndFocus, None)).filter(|f| *f != 0);
        GetKeyboardLayout(focus.unwrap_or(t)).0 as usize as u16
    };
    if id == 0 {
        return last.cloned();
    }
    Some(Lang { short: short(id, &info(id, LOCALE_SISO639LANGNAME2)), name: info(id, LOCALE_SLOCALIZEDDISPLAYNAME) })
}

#[cfg(test)]
pub fn selftest() {
    println!("keyboard: {:?} of {}", now(None), unsafe { GetKeyboardLayoutList(None) });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn short_names() {
        assert_eq!(short(0x0409, "eng"), "ENG");
        // Saudi Arabia, and the Emirates.
        assert_eq!(short(0x0401, "ara"), "ع");
        assert_eq!(short(0x3801, "ara"), "ع");
    }

    #[test]
    fn windows_knows_the_names() {
        assert_eq!(info(0x0409, LOCALE_SISO639LANGNAME2), "eng");
        assert!(!info(0x0409, LOCALE_SLOCALIZEDDISPLAYNAME).is_empty());
    }
}
