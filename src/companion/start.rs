//! What RustTM's Start menu shows: every installed app, the ones used last, and who is signed
//! in. All of it is read from this PC by a short-lived thread while the menu opens.

use std::sync::{Arc, Mutex};

use windows::Win32::Foundation::{CloseHandle, HANDLE, HLOCAL, LocalFree};
use windows::Win32::Security::Authorization::ConvertSidToStringSidW;
use windows::Win32::Security::{GetTokenInformation, TOKEN_QUERY, TOKEN_USER, TokenUser};
use windows::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};
use windows::core::PWSTR;
use winreg::RegKey;
use winreg::enums::{HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE};

use super::apps::{self, App};

pub type Picture = (usize, usize, Vec<u8>);

#[derive(Default)]
pub struct StartData {
    pub apps: Vec<App>,
    /// Last used first, with how long ago (seconds).
    pub recent: Vec<(App, u64)>,
    pub user: String,
    /// Straight RGBA, square.
    pub picture: Option<Picture>,
    pub ready: bool,
    busy: bool,
}

/// Read everything again, then call `notify`.
pub fn load(data: Arc<Mutex<StartData>>, notify: impl Fn() + Send + 'static) {
    match data.lock() {
        Ok(mut d) if !d.busy => d.busy = true,
        _ => return,
    }
    let _ = std::thread::Builder::new().name("companion-start".into()).spawn(move || {
        // Who it is first: that is instant. (Before COM is set up for the shell below, whose
        // kind of thread must not wait for Windows' account service.)
        let (user, picture) = account();
        if let Ok(mut d) = data.lock() {
            d.user = user;
            d.picture = picture;
        }
        notify();
        let _com = apps::ComGuard::new();
        let list = apps::installed_apps();
        let recent = recent(&list);
        if let Ok(mut d) = data.lock() {
            d.apps = list;
            d.recent = recent;
            d.ready = true;
            d.busy = false;
        }
        notify();
    });
}

fn rot13(s: &str) -> String {
    s.chars()
        .map(|c| match c {
            'a'..='z' => ((c as u8 - b'a' + 13) % 26 + b'a') as char,
            'A'..='Z' => ((c as u8 - b'A' + 13) % 26 + b'A') as char,
            c => c,
        })
        .collect()
}

/// When a UserAssist entry was last started, in seconds since 1970. `None` = never.
fn last_start(data: &[u8]) -> Option<u64> {
    let t = u64::from_le_bytes(data.get(60..68)?.try_into().ok()?);
    // 100 ns steps since 1601.
    (t / 10_000_000).checked_sub(11_644_473_600)
}

/// The apps started last, as Windows itself keeps track of them for its own Start menu.
fn recent(list: &[App]) -> Vec<(App, u64)> {
    const COUNT: &str = r"Software\Microsoft\Windows\CurrentVersion\Explorer\UserAssist\{CEBFF5CD-ACE2-4F4F-9178-9926F41749EA}\Count";
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs());
    let Ok(k) = RegKey::predef(HKEY_CURRENT_USER).open_subkey(COUNT) else { return Vec::new() };
    let mut v: Vec<(u64, &App)> = Vec::new();
    for (name, value) in k.enum_values().flatten() {
        let Some(t) = last_start(&value.bytes) else { continue };
        let id = rot13(&name).to_lowercase();
        // The id is the same one the list of apps uses.
        let app = list.iter().find(|a| a.target.strip_prefix(r"shell:AppsFolder\").is_some_and(|i| i.to_lowercase() == id));
        if let Some(a) = app {
            v.push((t, a));
        }
    }
    v.sort_by_key(|x| std::cmp::Reverse(x.0));
    v.into_iter().take(6).map(|(t, a)| (a.clone(), now.saturating_sub(t))).collect()
}

/// The signed-in user's SID as text.
fn sid() -> Option<String> {
    unsafe {
        let mut token = HANDLE::default();
        OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token).ok()?;
        // Aligned for the structure at its start.
        let mut buf = [0u64; 32];
        let mut n = 0;
        let ok = GetTokenInformation(token, TokenUser, Some(buf.as_mut_ptr().cast()), std::mem::size_of_val(&buf) as u32, &mut n);
        let _ = CloseHandle(token);
        ok.ok()?;
        let user = &*(buf.as_ptr() as *const TOKEN_USER);
        let mut s = PWSTR::null();
        ConvertSidToStringSidW(user.User.Sid, &mut s).ok()?;
        let text = s.to_string().ok();
        let _ = LocalFree(Some(HLOCAL(s.0.cast())));
        text
    }
}

fn display_name() -> Option<String> {
    use windows::Foundation::IPropertyValue;
    use windows::System::{KnownUserProperties, User, UserAuthenticationStatus};
    use windows::core::Interface;
    let text = |u: &User, key: windows::core::Result<windows::core::HSTRING>| -> Option<String> {
        let v = u.GetPropertyAsync(&key.ok()?).ok()?.join().ok()?.cast::<IPropertyValue>().ok()?.GetString().ok()?.to_string();
        (!v.trim().is_empty()).then(|| v.trim().to_string())
    };
    let users = User::FindAllAsync().ok()?.join().ok()?;
    let me = users.into_iter().find(|u| u.AuthenticationStatus().is_ok_and(|s| s != UserAuthenticationStatus::Unauthenticated))?;
    text(&me, KnownUserProperties::DisplayName()).or_else(|| {
        let first = text(&me, KnownUserProperties::FirstName())?;
        Some(text(&me, KnownUserProperties::LastName()).map_or(first.clone(), |l| format!("{first} {l}")))
    })
}

/// Name and picture of the account, as on the sign-in screen.
fn account() -> (String, Option<Picture>) {
    let lm = RegKey::predef(HKEY_LOCAL_MACHINE);
    let sid = sid().unwrap_or_default();
    let mut name = String::new();
    if let Ok(k) = lm.open_subkey(r"SOFTWARE\Microsoft\Windows\CurrentVersion\Authentication\LogonUI\SessionData") {
        for s in k.enum_keys().flatten() {
            let Ok(s) = k.open_subkey(s) else { continue };
            if s.get_value::<String, _>("LoggedOnUserSID").is_ok_and(|v| v.eq_ignore_ascii_case(&sid)) {
                name = s.get_value("LoggedOnDisplayName").unwrap_or_default();
            }
        }
    }
    // The Microsoft account's name, as Windows' own Start menu shows it.
    if let Some(n) = display_name() {
        name = n;
    }
    if name.trim().is_empty()
        && let Ok(k) = lm.open_subkey(r"SOFTWARE\Microsoft\Windows\CurrentVersion\Authentication\LogonUI")
        && k.get_value::<String, _>("LastLoggedOnUserSID").is_ok_and(|v| v.eq_ignore_ascii_case(&sid))
    {
        name = k.get_value("LastLoggedOnDisplayName").unwrap_or_default();
    }
    if name.trim().is_empty() {
        name = std::env::var("USERNAME").unwrap_or_default();
    }
    let picture = lm.open_subkey(format!(r"SOFTWARE\Microsoft\Windows\CurrentVersion\AccountPicture\Users\{sid}")).ok().and_then(|k| {
        // Large enough for any display scale, without decoding the biggest one.
        ["Image192", "Image208", "Image240", "Image96", "Image448"].iter().find_map(|n| {
            let p: String = k.get_value(n).ok()?;
            let img = image::ImageReader::open(p).ok()?.with_guessed_format().ok()?.decode().ok()?.to_rgba8();
            let (w, h) = (img.width() as usize, img.height() as usize);
            (w == h && (8..=1024).contains(&w)).then(|| (w, h, img.into_raw()))
        })
    });
    (name.trim().to_string(), picture)
}

/// "5 min ago"
pub fn ago(secs: u64) -> String {
    match secs {
        0..60 => "Just now".into(),
        60..3600 => format!("{} min ago", secs / 60),
        3600..86_400 => format!("{} h ago", secs / 3600),
        86_400..172_800 => "Yesterday".into(),
        s => format!("{} days ago", s / 86_400),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recent_entries() {
        assert_eq!(rot13("Zvpebfbsg.JvaqbjfAbgrcnq_8jrxlo3q8oojr!Ncc"), "Microsoft.WindowsNotepad_8wekyb3d8bbwe!App");
        let mut d = vec![0u8; 72];
        assert_eq!(last_start(&d), None);
        d[60..68].copy_from_slice(&((11_644_473_600u64 + 1000) * 10_000_000).to_le_bytes());
        assert_eq!(last_start(&d), Some(1000));
        assert_eq!(last_start(&d[..20]), None);
        assert_eq!((ago(5), ago(125), ago(90_000)), ("Just now".into(), "2 min ago".into(), "Yesterday".into()));
    }

    #[test]
    fn someone_is_signed_in() {
        assert!(sid().is_some_and(|s| s.starts_with("S-1-")));
        assert!(!account().0.is_empty());
    }
}
