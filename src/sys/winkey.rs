//! A tap of the Windows key, on its own, opens RustTM's Start menu instead of Windows' one.
//! Win + another key keeps working as always.
//!
//! A low-level keyboard hook on a thread of its own (so it never holds up typing). It only looks
//! at the Windows keys: nothing that is typed is kept or passed on.

use std::cell::RefCell;
use std::sync::mpsc::channel;
use std::time::{Duration, Instant};

use windows::Win32::Foundation::{CloseHandle, HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::System::Threading::{
    GetCurrentThread, GetCurrentThreadId, OpenProcess, OpenProcessToken, PROCESS_QUERY_LIMITED_INFORMATION, SetThreadPriority, THREAD_PRIORITY_HIGHEST,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    INPUT, INPUT_0, INPUT_KEYBOARD, KEYBD_EVENT_FLAGS, KEYBDINPUT, KEYEVENTF_EXTENDEDKEY, KEYEVENTF_KEYUP, SendInput, VIRTUAL_KEY,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CallNextHookEx, FindWindowW, GetForegroundWindow, GetMessageW, GetPropW, GetWindowThreadProcessId, KBDLLHOOKSTRUCT, MSG, PM_NOREMOVE, PeekMessageW,
    PostThreadMessageW, RemovePropW, SetPropW, SetWindowsHookExW, UnhookWindowsHookEx, WH_KEYBOARD_LL, WM_KEYDOWN, WM_QUIT, WM_SYSKEYDOWN,
};
use windows::core::{PCWSTR, w};

/// Marks the key presses RustTM sends itself: these are none of our business.
pub const OURS: usize = 0x5275_7374;
/// A key that no keyboard has. Pressed before Win is let go, it keeps Windows' Start menu shut.
const NOTHING: u16 = 0xE8;
/// On the companion's window while a tap is ours to take.
const PROP: PCWSTR = w!("RustTM.WinKey");

#[derive(Debug, Default)]
struct Watch {
    /// When Win went down (or repeated) last, if it is down.
    down: Option<Instant>,
    alone: bool,
    ours: bool,
}

#[derive(Debug, PartialEq, Eq)]
enum Do {
    Nothing,
    Tap,
}

impl Watch {
    fn key(&mut self, vk: u32, down: bool, now: Instant, ours: impl FnOnce() -> bool) -> Do {
        if !matches!(vk, 0x5B | 0x5C) {
            if down {
                self.alone = false;
            }
            return Do::Nothing;
        }
        if down {
            // Holding a key repeats it. (Its release can get lost, e.g. on the lock screen.)
            let again = self.down.is_some_and(|t| now.duration_since(t) < Duration::from_millis(1200));
            self.down = Some(now);
            if again {
                return Do::Nothing;
            }
            self.alone = true;
            self.ours = ours();
            return Do::Nothing;
        }
        if self.down.take().is_some() && self.alone && self.ours { Do::Tap } else { Do::Nothing }
    }
}

struct State {
    watch: Watch,
    ours: Box<dyn Fn() -> bool>,
    tap: Box<dyn Fn()>,
}

thread_local! {
    static STATE: RefCell<Option<State>> = const { RefCell::new(None) };
}

/// Listens until dropped.
pub struct WinKey(u32);

impl WinKey {
    /// `ours`: is it our turn (asked when Win goes down)? `tap`: it was pressed on its own.
    /// Both run on the hook's thread and must be quick.
    pub fn start(ours: impl Fn() -> bool + Send + 'static, tap: impl Fn() + Send + 'static) -> Option<Self> {
        let (tx, rx) = channel();
        std::thread::Builder::new()
            .name("win-key".into())
            .spawn(move || unsafe {
                let mut m = MSG::default();
                // From here on it can be told to stop.
                let _ = PeekMessageW(&mut m, None, 0, 0, PM_NOREMOVE);
                let _ = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_HIGHEST);
                STATE.with(|s| *s.borrow_mut() = Some(State { watch: Watch::default(), ours: Box::new(ours), tap: Box::new(tap) }));
                let inst = windows::Win32::System::LibraryLoader::GetModuleHandleW(None).ok().map(Into::into);
                let Ok(hook) = SetWindowsHookExW(WH_KEYBOARD_LL, Some(on_key), inst, 0) else { return };
                let _ = tx.send(GetCurrentThreadId());
                while GetMessageW(&mut m, None, 0, 0).0 > 0 {}
                let _ = UnhookWindowsHookEx(hook);
            })
            .ok()?;
        rx.recv().ok().map(Self)
    }
}

impl Drop for WinKey {
    fn drop(&mut self) {
        unsafe {
            let _ = PostThreadMessageW(self.0, WM_QUIT, WPARAM(0), LPARAM(0));
        }
    }
}

unsafe extern "system" fn on_key(code: i32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    if code == 0 {
        let k = unsafe { &*(lp.0 as *const KBDLLHOOKSTRUCT) };
        if k.dwExtraInfo != OURS {
            let down = matches!(wp.0 as u32, WM_KEYDOWN | WM_SYSKEYDOWN);
            let held = STATE.with(|s| {
                let Ok(mut s) = s.try_borrow_mut() else { return false };
                let Some(s) = s.as_mut() else { return false };
                if s.watch.key(k.vkCode, down, Instant::now(), &s.ours) != Do::Tap {
                    return false;
                }
                let held = let_go_quietly(k.vkCode as u16);
                (s.tap)();
                held
            });
            if held {
                return LRESULT(1);
            }
        }
    }
    unsafe { CallNextHookEx(None, code, wp, lp) }
}

/// Win is being let go: hold that back and send it again right after another key, so Windows
/// sees "Win + something" and keeps its menu shut. False = couldn't (it goes on as it was).
fn let_go_quietly(win: u16) -> bool {
    let key = |vk: u16, flags: KEYBD_EVENT_FLAGS| INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 { ki: KEYBDINPUT { wVk: VIRTUAL_KEY(vk), dwFlags: flags, dwExtraInfo: OURS, ..Default::default() } },
    };
    let v = [key(NOTHING, KEYBD_EVENT_FLAGS(0)), key(NOTHING, KEYEVENTF_KEYUP), key(win, KEYEVENTF_KEYUP | KEYEVENTF_EXTENDEDKEY)];
    unsafe { SendInput(&v, std::mem::size_of::<INPUT>() as i32) == v.len() as u32 }
}

/// The companion says whether a tap is its to take (for [`for_admin_windows`]).
pub fn announce(host: HWND, on: bool) {
    unsafe {
        if on {
            let _ = SetPropW(host, PROP, Some(windows::Win32::Foundation::HANDLE(1 as *mut _)));
        } else {
            let _ = RemovePropW(host, PROP);
        }
    }
}

fn elevated(w: HWND) -> bool {
    use windows::Win32::Security::{GetTokenInformation, TOKEN_ELEVATION, TOKEN_QUERY, TokenElevation};
    let mut pid = 0;
    unsafe {
        GetWindowThreadProcessId(w, Some(&mut pid));
        let Ok(p) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) else { return false };
        let mut t = Default::default();
        let ok = OpenProcessToken(p, TOKEN_QUERY, &mut t).is_ok();
        let mut e = TOKEN_ELEVATION::default();
        let mut n = 0;
        let ok = ok && GetTokenInformation(t, TokenElevation, Some((&raw mut e).cast()), std::mem::size_of_val(&e) as u32, &mut n).is_ok();
        let _ = CloseHandle(t);
        let _ = CloseHandle(p);
        ok && e.TokenIsElevated != 0
    }
}

/// While an administrator's window is in front (like RustTM's own), Windows keeps the keyboard
/// from the companion. RustTM's window, when it runs as administrator, listens for it then.
pub fn for_admin_windows() -> Option<WinKey> {
    use super::companion::{Cmd, WINDOW_CLASS, notify};
    WinKey::start(
        || unsafe {
            let Ok(h) = FindWindowW(WINDOW_CLASS, PCWSTR::null()) else { return false };
            !GetPropW(h, PROP).is_invalid() && elevated(GetForegroundWindow())
        },
        || {
            unsafe {
                let _ = windows::Win32::UI::WindowsAndMessaging::AllowSetForegroundWindow(u32::MAX);
            }
            notify(Cmd::Start);
        },
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_tap_on_its_own_counts() {
        let t = Instant::now();
        let at = |ms: u64| t + Duration::from_millis(ms);
        let mut w = Watch::default();
        assert_eq!(w.key(0x5B, true, at(0), || true), Do::Nothing);
        // Held for a while: repeats.
        assert_eq!(w.key(0x5B, true, at(500), || true), Do::Nothing);
        assert_eq!(w.key(0x5B, false, at(600), || true), Do::Tap);
        // Win+D is Windows' own.
        w.key(0x5B, true, at(700), || true);
        assert_eq!(w.key(0x44, true, at(750), || true), Do::Nothing);
        w.key(0x44, false, at(760), || true);
        assert_eq!(w.key(0x5B, false, at(800), || true), Do::Nothing);
        // Not our turn (a game is in front).
        assert_eq!(w.key(0x5C, true, at(900), || false), Do::Nothing);
        assert_eq!(w.key(0x5C, false, at(950), || true), Do::Nothing);
        // Win+L: the release never arrives. The next press counts again.
        w.key(0x5B, true, at(1000), || true);
        w.key(0x4C, true, at(1050), || true);
        assert_eq!(w.key(0x5B, true, at(9000), || true), Do::Nothing);
        assert_eq!(w.key(0x5B, false, at(9050), || true), Do::Tap);
        // A key pressed before Win doesn't matter, a release on its own neither.
        assert_eq!(w.key(0x5B, false, at(9100), || true), Do::Nothing);
    }
}
