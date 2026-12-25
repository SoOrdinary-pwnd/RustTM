//! Quick controls: volume, output device, microphone, brightness, Wi-Fi, Bluetooth, dark mode
//! and power plan. One worker thread; it reads the state only while the tab is open.

use std::ffi::c_void;
use std::sync::mpsc::{RecvTimeoutError, Sender, channel};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use windows::Devices::Radios::{Radio, RadioKind, RadioState};
use windows::Win32::Devices::Display::{
    DestroyPhysicalMonitors, GetMonitorBrightness, GetNumberOfPhysicalMonitorsFromHMONITOR, GetPhysicalMonitorsFromHMONITOR,
    PHYSICAL_MONITOR, SetMonitorBrightness,
};
use windows::Win32::Devices::FunctionDiscovery::PKEY_Device_FriendlyName;
use windows::Win32::Foundation::{CloseHandle, GENERIC_READ, GENERIC_WRITE, HANDLE, LPARAM, WPARAM};
use windows::Win32::Media::Audio::Endpoints::IAudioEndpointVolume;
use windows::Win32::Media::Audio::{
    DEVICE_STATE_ACTIVE, EDataFlow, ERole, IMMDevice, IMMDeviceEnumerator, MMDeviceEnumerator, eCapture, eCommunications, eConsole,
    eMultimedia, eRender,
};
use windows::Win32::Storage::FileSystem::{CreateFileW, FILE_FLAGS_AND_ATTRIBUTES, FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING};
use windows::Win32::System::Com::{CLSCTX_ALL, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx, CoTaskMemFree, STGM_READ};
use windows::Win32::System::IO::DeviceIoControl;
use windows::Win32::UI::WindowsAndMessaging::{HWND_BROADCAST, SMTO_ABORTIFHUNG, SendMessageTimeoutW, WM_SETTINGCHANGE};
use windows::core::{GUID, HRESULT, IUnknown, Interface, PCWSTR, w};

use super::hub::{Controls, HubAction};
use crate::sys::power;

pub enum CtlCmd {
    Watch(bool),
    /// The volume mixer is on screen.
    Mixer(bool),
    Do(HubAction),
}

pub fn spawn(state: Arc<Mutex<Controls>>, notify: impl Fn() + Send + 'static, note: impl Fn(String) + Send + 'static) -> Sender<CtlCmd> {
    let (tx, rx) = channel::<CtlCmd>();
    let _ = std::thread::Builder::new().name("companion-controls".into()).spawn(move || {
        unsafe {
            let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        }
        let mut open = false;
        let mut mixer = false;
        let mut names = super::mixer::Names::new();
        let mut tick = 0u32;
        loop {
            let first = if open {
                match rx.recv_timeout(Duration::from_millis(1000)) {
                    Ok(c) => Some(c),
                    Err(RecvTimeoutError::Timeout) => None,
                    Err(RecvTimeoutError::Disconnected) => return,
                }
            } else {
                match rx.recv() {
                    Ok(c) => Some(c),
                    Err(_) => return,
                }
            };
            // A dragged slider sends many values: only the last one of a run counts.
            let mut cmds: Vec<CtlCmd> = Vec::new();
            for c in first.into_iter().chain(rx.try_iter()) {
                let same = matches!(
                    (cmds.last(), &c),
                    (Some(CtlCmd::Do(HubAction::Volume(_))), CtlCmd::Do(HubAction::Volume(_)))
                        | (Some(CtlCmd::Do(HubAction::Brightness(_))), CtlCmd::Do(HubAction::Brightness(_)))
                ) || matches!((cmds.last(), &c), (Some(CtlCmd::Do(HubAction::AppVolume(a, _))), CtlCmd::Do(HubAction::AppVolume(b, _))) if a == b);
                if same {
                    cmds.pop();
                }
                cmds.push(c);
            }
            let (mut opened, mut acted, mut radio, mut plan) = (false, false, false, false);
            let mut nudged = false;
            for c in cmds {
                match c {
                    CtlCmd::Watch(on) => {
                        opened |= on && !open;
                        open = on;
                    }
                    CtlCmd::Mixer(on) => {
                        mixer = on;
                        // Drawn with what is there: at once.
                        acted = true;
                    }
                    CtlCmd::Do(a) => {
                        nudged |= matches!(a, HubAction::VolumeBy(_));
                        acted = true;
                        radio |= matches!(a, HubAction::Wifi | HubAction::Bluetooth);
                        plan |= a == HubAction::PowerMode;
                        if let Err(m) = act(a, &state) {
                            note(m);
                        }
                    }
                }
            }
            if nudged {
                notify();
            }
            if !open {
                mixer = false;
                continue;
            }
            tick = if opened { 0 } else { tick.wrapping_add(1) };
            let mut s = state.lock().map(|g| g.clone()).unwrap_or_default();
            let before = s.clone();
            read_audio(&mut s);
            s.apps = if mixer { super::mixer::list(&mut names) } else { Vec::new() };
            s.net = super::link::now();
            s.dark = !crate::sys::winutil::system_prefers_light();
            if opened || radio || (!acted && tick.is_multiple_of(3)) {
                read_radios(&mut s);
            }
            if opened {
                // Show the quick ones first: monitors take a moment to answer.
                publish(&state, &s);
                notify();
                s.brightness = brightness(None);
            }
            if opened || plan {
                s.power_mode = power::current().map(|p| p.name).unwrap_or_default();
            }
            if s != before || acted {
                publish(&state, &s);
                notify();
            }
        }
    });
    tx
}

fn publish(state: &Mutex<Controls>, s: &Controls) {
    if let Ok(mut g) = state.lock() {
        *g = s.clone();
    }
}

fn act(a: HubAction, state: &Mutex<Controls>) -> Result<(), String> {
    let err = |what: &'static str| move |e: windows::core::Error| format!("{what}: {}", e.message());
    let null = std::ptr::null();
    match a {
        HubAction::Volume(v) => unsafe {
            let vol = endpoint(eRender, eMultimedia).map_err(err("Volume"))?;
            vol.SetMasterVolumeLevelScalar(v.min(100) as f32 / 100.0, null).map_err(err("Volume"))?;
            if v > 0 {
                let _ = vol.SetMute(false, null);
            }
        },
        HubAction::Mute => unsafe {
            let vol = endpoint(eRender, eMultimedia).map_err(err("Volume"))?;
            let m = vol.GetMute().map_err(err("Volume"))?.as_bool();
            vol.SetMute(!m, null).map_err(err("Volume"))?;
        },
        HubAction::VolumeBy(n) => unsafe {
            let vol = endpoint(eRender, eMultimedia).map_err(err("Volume"))?;
            let now = vol.GetMasterVolumeLevelScalar().map_err(err("Volume"))?;
            let to = ((now * 100.0).round() + f32::from(n)).clamp(0.0, 100.0) / 100.0;
            vol.SetMasterVolumeLevelScalar(to, null).map_err(err("Volume"))?;
            if n > 0 {
                let _ = vol.SetMute(false, null);
            }
            if let Ok(mut s) = state.lock() {
                (s.volume, s.muted) = (Some(to), vol.GetMute().is_ok_and(|m| m.as_bool()));
            }
        },
        HubAction::AppVolume(id, v) => super::mixer::set_volume(id, f32::from(v.min(100)) / 100.0).map_err(err("Volume"))?,
        HubAction::AppMute(id) => super::mixer::toggle_mute(id).map_err(err("Volume"))?,
        HubAction::MicMute => unsafe {
            let mic = endpoint(eCapture, eCommunications).map_err(err("Microphone"))?;
            let m = mic.GetMute().map_err(err("Microphone"))?.as_bool();
            mic.SetMute(!m, null).map_err(err("Microphone"))?;
            // A headset can be the calls device while games use another one: mute both.
            if let Ok(other) = endpoint(eCapture, eConsole) {
                let _ = other.SetMute(!m, null);
            }
        },
        HubAction::NextOutput => next_output().map_err(err("Couldn't switch the output"))?,
        HubAction::Brightness(v) => {
            let v = v.min(100) as f32 / 100.0;
            if let Some(b) = brightness(Some(v))
                && let Ok(mut s) = state.lock()
            {
                s.brightness = Some(b);
            }
        }
        HubAction::Wifi => toggle_radio(RadioKind::WiFi)?,
        HubAction::Bluetooth => toggle_radio(RadioKind::Bluetooth)?,
        HubAction::DarkMode => toggle_dark()?,
        HubAction::PowerMode => {
            let plans = power::list();
            let i = plans.iter().position(|p| p.active).ok_or("Couldn't read the power plans")?;
            if plans.len() < 2 {
                return Err("This PC has only one power plan".into());
            }
            power::set_active(&plans[(i + 1) % plans.len()].guid)?;
        }
        _ => {}
    }
    Ok(())
}

// ---------------- sound ----------------

fn devices() -> windows::core::Result<IMMDeviceEnumerator> {
    unsafe { CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL) }
}

fn endpoint(flow: EDataFlow, role: ERole) -> windows::core::Result<IAudioEndpointVolume> {
    unsafe { devices()?.GetDefaultAudioEndpoint(flow, role)?.Activate(CLSCTX_ALL, None) }
}

fn device_id(d: &IMMDevice) -> Option<String> {
    unsafe {
        let p = d.GetId().ok()?;
        let s = p.to_string().ok();
        CoTaskMemFree(Some(p.0 as *const c_void));
        s
    }
}

fn read_audio(s: &mut Controls) {
    unsafe {
        let vol = endpoint(eRender, eMultimedia).ok();
        s.volume = vol.as_ref().and_then(|v| v.GetMasterVolumeLevelScalar().ok());
        s.muted = vol.as_ref().and_then(|v| v.GetMute().ok()).is_some_and(|m| m.as_bool());
        s.mic_muted = endpoint(eCapture, eCommunications).ok().and_then(|m| m.GetMute().ok()).map(|m| m.as_bool());
        s.output.clear();
        s.outputs = 0;
        let Ok(en) = devices() else { return };
        if let Ok(d) = en.GetDefaultAudioEndpoint(eRender, eMultimedia)
            && let Ok(store) = d.OpenPropertyStore(STGM_READ)
            && let Ok(v) = store.GetValue(&PKEY_Device_FriendlyName)
        {
            s.output = v.to_string();
        }
        if let Ok(all) = en.EnumAudioEndpoints(eRender, DEVICE_STATE_ACTIVE) {
            s.outputs = all.GetCount().unwrap_or(0) as usize;
        }
    }
}

/// Windows has no public call to change the default output; this is the interface its own
/// sound settings use (unchanged since Windows 7).
const POLICY_CONFIG: GUID = GUID::from_u128(0x870af99c_171d_4f9e_af0d_e63df40c2bc9);

const IID_POLICY_CONFIG: GUID = GUID::from_u128(0xf8679f50_850a_41cf_9c72_430f290290c8);
/// `SetDefaultEndpoint(this, device id, role)`: entry 13 of the interface's table.
type SetDefaultEndpoint = unsafe extern "system" fn(*mut c_void, PCWSTR, ERole) -> HRESULT;
const SET_DEFAULT_ENDPOINT: usize = 13;

fn next_output() -> windows::core::Result<()> {
    unsafe {
        let en = devices()?;
        let cur = en.GetDefaultAudioEndpoint(eRender, eMultimedia).ok().and_then(|d| device_id(&d));
        let all = en.EnumAudioEndpoints(eRender, DEVICE_STATE_ACTIVE)?;
        let ids: Vec<String> = (0..all.GetCount()?).filter_map(|i| all.Item(i).ok()).filter_map(|d| device_id(&d)).collect();
        if ids.len() < 2 {
            return Ok(());
        }
        let i = ids.iter().position(|x| Some(x) == cur.as_ref()).map_or(0, |i| (i + 1) % ids.len());
        let id = windows::core::HSTRING::from(&ids[i]);
        let unknown: IUnknown = CoCreateInstance(&POLICY_CONFIG, None, CLSCTX_ALL)?;
        let mut raw = std::ptr::null_mut();
        unknown.query(&IID_POLICY_CONFIG, &mut raw).ok()?;
        // Owns the reference `query` returned.
        let policy = IUnknown::from_raw(raw);
        let table = *(policy.as_raw() as *const *const usize);
        let set: SetDefaultEndpoint = std::mem::transmute(*table.add(SET_DEFAULT_ENDPOINT));
        for role in [eConsole, eMultimedia, eCommunications] {
            set(policy.as_raw(), PCWSTR(id.as_ptr()), role).ok()?;
        }
        Ok(())
    }
}

// ---------------- brightness ----------------

/// Read (`None`) or set the brightness, 0..1. Laptop panel first, then monitors that support
/// it (DDC/CI). Returns the brightness, or `None` when nothing here can be dimmed.
fn brightness(set: Option<f32>) -> Option<f32> {
    let panel = laptop_brightness(set);
    let mut found = panel;
    for m in super::host::all_monitors() {
        unsafe {
            let mut n = 0;
            if GetNumberOfPhysicalMonitorsFromHMONITOR(m, &mut n).is_err() || n == 0 {
                continue;
            }
            let mut list = vec![PHYSICAL_MONITOR::default(); n as usize];
            if GetPhysicalMonitorsFromHMONITOR(m, &mut list).is_err() {
                continue;
            }
            for p in &list {
                let h = std::ptr::addr_of!(p.hPhysicalMonitor).read_unaligned();
                let (mut lo, mut cur, mut hi) = (0, 0, 0);
                if GetMonitorBrightness(h, &mut lo, &mut cur, &mut hi) == 0 || hi <= lo {
                    continue;
                }
                let v = match set {
                    Some(v) => {
                        SetMonitorBrightness(h, lo + ((hi - lo) as f32 * v).round() as u32);
                        v
                    }
                    None => cur.saturating_sub(lo) as f32 / (hi - lo) as f32,
                };
                found.get_or_insert(v);
            }
            let _ = DestroyPhysicalMonitors(&list);
        }
    }
    found
}

fn laptop_brightness(set: Option<f32>) -> Option<f32> {
    const QUERY: u32 = 0x0023_0498;
    const SET: u32 = 0x0023_049C;
    unsafe {
        let h: HANDLE = CreateFileW(
            w!(r"\\.\LCD"),
            GENERIC_READ.0 | GENERIC_WRITE.0,
            FILE_SHARE_READ | FILE_SHARE_WRITE,
            None,
            OPEN_EXISTING,
            FILE_FLAGS_AND_ATTRIBUTES(0),
            None,
        )
        .ok()?;
        // DISPLAY_BRIGHTNESS: policy (1 = plugged in, 2 = battery, 3 = both), then both levels.
        let mut b = [0u8; 3];
        let mut n = 0;
        let r = match set {
            Some(v) => {
                let l = (v * 100.0).round() as u8;
                b = [3, l, l];
                DeviceIoControl(h, SET, Some(b.as_ptr().cast()), 3, None, 0, Some(&mut n), None).ok().map(|_| v)
            }
            None => DeviceIoControl(h, QUERY, None, 0, Some(b.as_mut_ptr().cast()), 3, Some(&mut n), None)
                .ok()
                .map(|_| (if b[0] == 2 { b[2] } else { b[1] }) as f32 / 100.0),
        };
        let _ = CloseHandle(h);
        r
    }
}

// ---------------- Wi-Fi, Bluetooth ----------------

fn radios() -> Vec<Radio> {
    Radio::GetRadiosAsync().and_then(|op| op.join()).map(|v| v.into_iter().collect()).unwrap_or_default()
}

fn read_radios(s: &mut Controls) {
    (s.wifi, s.bluetooth) = (None, None);
    for r in radios() {
        let (Ok(kind), Ok(state)) = (r.Kind(), r.State()) else { continue };
        if state == RadioState::Disabled || state == RadioState::Unknown {
            continue;
        }
        let on = Some(state == RadioState::On);
        match kind {
            RadioKind::WiFi => s.wifi = s.wifi.max(on),
            RadioKind::Bluetooth => s.bluetooth = s.bluetooth.max(on),
            _ => {}
        }
    }
    s.wifi_name = if s.wifi == Some(true) { super::wifi::connected_name() } else { String::new() };
}

fn toggle_radio(kind: RadioKind) -> Result<(), String> {
    let _ = Radio::RequestAccessAsync().and_then(|op| op.join());
    let list: Vec<Radio> = radios().into_iter().filter(|r| r.Kind() == Ok(kind)).collect();
    let on = list.iter().any(|r| r.State() == Ok(RadioState::On));
    let to = if on { RadioState::Off } else { RadioState::On };
    for r in &list {
        match r.SetStateAsync(to).and_then(|op| op.join()) {
            Ok(windows::Devices::Radios::RadioAccessStatus::Allowed) => {}
            _ => return Err("Windows didn't allow that (Settings → Privacy → Radios)".into()),
        }
    }
    Ok(())
}

// ---------------- dark mode ----------------

fn toggle_dark() -> Result<(), String> {
    use winreg::RegKey;
    use winreg::enums::HKEY_CURRENT_USER;
    let light = u32::from(!crate::sys::winutil::system_prefers_light());
    let (k, _) = RegKey::predef(HKEY_CURRENT_USER)
        .create_subkey(r"Software\Microsoft\Windows\CurrentVersion\Themes\Personalize")
        .map_err(|e| e.to_string())?;
    k.set_value("AppsUseLightTheme", &light).map_err(|e| e.to_string())?;
    k.set_value("SystemUsesLightTheme", &light).map_err(|e| e.to_string())?;
    unsafe {
        let what = w!("ImmersiveColorSet");
        SendMessageTimeoutW(HWND_BROADCAST, WM_SETTINGCHANGE, WPARAM(0), LPARAM(what.0 as isize), SMTO_ABORTIFHUNG, 200, None);
    }
    Ok(())
}
