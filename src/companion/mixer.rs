//! The volume of each app that plays sound: Windows' own volume mixer, for the island.

use std::collections::HashMap;

use windows::Win32::Media::Audio::{
    AudioSessionStateExpired, DEVICE_STATE_ACTIVE, IAudioSessionControl2, IAudioSessionManager2, IMMDeviceEnumerator, ISimpleAudioVolume, MMDeviceEnumerator, eRender,
};
use windows::Win32::System::Com::{CLSCTX_ALL, CoCreateInstance};
use windows::core::Interface;

use super::hub::AppSound;
use super::state::track_key;

/// Names already looked up, by program.
pub type Names = HashMap<String, String>;

/// Every sound session of every output: an app can play on more than the default one (a headset
/// for calls), and can have several.
fn each(mut f: impl FnMut(u64, &str, &ISimpleAudioVolume)) -> windows::core::Result<()> {
    unsafe {
        let en: IMMDeviceEnumerator = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
        let all = en.EnumAudioEndpoints(eRender, DEVICE_STATE_ACTIVE)?;
        for d in 0..all.GetCount()? {
            let Ok(m) = all.Item(d).and_then(|d| d.Activate::<IAudioSessionManager2>(CLSCTX_ALL, None)) else { continue };
            let Ok(list) = m.GetSessionEnumerator() else { continue };
            for i in 0..list.GetCount().unwrap_or(0) {
                let Ok(s) = list.GetSession(i) else { continue };
                if s.GetState() == Ok(AudioSessionStateExpired) {
                    continue;
                }
                let (Ok(c), Ok(v)) = (s.cast::<IAudioSessionControl2>(), s.cast::<ISimpleAudioVolume>()) else { continue };
                // S_OK = yes, S_FALSE = no.
                let exe = if c.IsSystemSoundsSession().0 == 0 { String::new() } else { c.GetProcessId().ok().and_then(super::wins::exe_of).unwrap_or_default() };
                if exe.is_empty() && c.IsSystemSoundsSession().0 != 0 {
                    continue;
                }
                f(track_key("sound", &exe.to_lowercase(), ""), &exe, &v);
            }
        }
    }
    Ok(())
}

pub fn list(names: &mut Names) -> Vec<AppSound> {
    let mut out: Vec<AppSound> = Vec::new();
    let _ = each(|id, exe, v| unsafe {
        let (volume, muted) = (v.GetMasterVolume().unwrap_or(1.0), v.GetMute().is_ok_and(|m| m.as_bool()));
        match out.iter_mut().find(|a| a.id == id) {
            Some(a) => {
                a.volume = a.volume.max(volume);
                a.muted &= muted;
            }
            None => {
                let name = if exe.is_empty() {
                    "System sounds".to_string()
                } else {
                    names
                        .entry(exe.to_string())
                        .or_insert_with(|| {
                            let n = super::apps::program_name(exe);
                            n.strip_suffix(".exe").unwrap_or(&n).to_string()
                        })
                        .clone()
                };
                out.push(AppSound { id, name, volume, muted });
            }
        }
    });
    // In one order, so rows don't jump about; Windows' own sounds last.
    out.sort_by_key(|a| (a.name == "System sounds", a.name.to_lowercase(), a.id));
    out
}

pub fn set_volume(id: u64, to: f32) -> windows::core::Result<()> {
    each(|i, _, v| unsafe {
        if i == id {
            let _ = v.SetMasterVolume(to.clamp(0.0, 1.0), std::ptr::null());
            if to > 0.0 {
                let _ = v.SetMute(false, std::ptr::null());
            }
        }
    })
}

pub fn toggle_mute(id: u64) -> windows::core::Result<()> {
    let mut on = None;
    each(|i, _, v| unsafe {
        if i == id {
            // All of an app's sessions go the way of the first.
            let to = *on.get_or_insert_with(|| !v.GetMute().is_ok_and(|m| m.as_bool()));
            let _ = v.SetMute(to, std::ptr::null());
        }
    })
}

#[cfg(test)]
pub fn selftest() {
    println!("sounds: {:?}", list(&mut Names::new()));
}
