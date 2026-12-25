//! What this PC is connected with: a cable, Wi-Fi, something else, or nothing. For the dock's
//! network icon and the quick controls. One thread that sleeps until Windows reports a change.

use std::ffi::c_void;
use std::sync::mpsc::{RecvTimeoutError, Sender, channel};
use std::sync::{Mutex, OnceLock};
use std::time::Duration;

use windows::Networking::Connectivity::{ConnectionProfile, NetworkConnectivityLevel, NetworkInformation, NetworkStatusChangedEventHandler};
use windows::Win32::Foundation::{ERROR_SUCCESS, HANDLE};
use windows::Win32::NetworkManagement::IpHelper::{
    FreeMibTable, GetIfTable2, IF_TYPE_ETHERNET_CSMACD, MIB_IF_ROW2, MIB_IPINTERFACE_ROW, MIB_NOTIFICATION_TYPE, NotifyIpInterfaceChange,
};
use windows::Win32::NetworkManagement::Ndis::{IfOperStatusUp, MediaConnectStateConnected, NdisPhysicalMediumBluetooth};
use windows::Win32::Networking::WinSock::AF_UNSPEC;
use windows::Win32::System::Com::{COINIT_MULTITHREADED, CoInitializeEx};

use super::hub::{Link, Net};

static NOW: Mutex<Net> = Mutex::new(Net { link: Link::Unknown, online: false });
static CHANGED: OnceLock<Sender<()>> = OnceLock::new();

/// The connection right now. Cheap: the first call starts the thread that keeps it up to date.
pub fn now() -> Net {
    CHANGED.get_or_init(|| {
        let (tx, rx) = channel::<()>();
        let _ = std::thread::Builder::new().name("companion-link".into()).spawn(move || {
            unsafe {
                let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
                // Both stay registered for as long as RustTM runs. Cables and adapters:
                let mut h = HANDLE::default();
                let _ = NotifyIpInterfaceChange(AF_UNSPEC, Some(on_adapter), None, false, &mut h);
            }
            // ... and whether the internet can be reached.
            let _ = NetworkInformation::NetworkStatusChanged(&NetworkStatusChangedEventHandler::new(|_| {
                changed();
                Ok(())
            }));
            let mut settle = false;
            loop {
                let n = read();
                if let Ok(mut g) = NOW.lock() {
                    *g = n;
                }
                // Wi-Fi's strength changes without a word from Windows. The long wait is only a
                // safety net; after a change, look again once things have settled.
                let wait = match n.link {
                    _ if settle => 3,
                    Link::Wifi(_) => 15,
                    _ => 60,
                };
                settle = match rx.recv_timeout(Duration::from_secs(wait)) {
                    Ok(()) => {
                        // They come in bursts.
                        std::thread::sleep(Duration::from_millis(300));
                        while rx.try_recv().is_ok() {}
                        true
                    }
                    Err(RecvTimeoutError::Timeout) => false,
                    Err(RecvTimeoutError::Disconnected) => return,
                };
            }
        });
        tx
    });
    NOW.lock().map(|g| *g).unwrap_or_default()
}

fn changed() {
    if let Some(tx) = CHANGED.get() {
        let _ = tx.send(());
    }
}

unsafe extern "system" fn on_adapter(_: *const c_void, _: *const MIB_IPINTERFACE_ROW, _: MIB_NOTIFICATION_TYPE) {
    changed();
}

fn read() -> Net {
    let internet = NetworkInformation::GetInternetConnectionProfile().ok();
    let level = |p: &ConnectionProfile| p.GetNetworkConnectivityLevel().unwrap_or(NetworkConnectivityLevel::None);
    let wlan = |p: &ConnectionProfile| p.IsWlanConnectionProfile().unwrap_or(false);
    let online = internet.as_ref().is_some_and(|p| level(p) == NetworkConnectivityLevel::InternetAccess);
    // The profile in use may be a VPN's: the adapters tell what is underneath.
    let wifi = internet.clone().filter(wlan).or_else(|| {
        let all = NetworkInformation::GetConnectionProfiles().ok()?;
        all.into_iter().find(|p| wlan(p) && level(p) != NetworkConnectivityLevel::None)
    });
    let bars = wifi.and_then(|p| p.GetSignalBars().ok()).and_then(|b| b.Value().ok());
    let over_wifi = internet.as_ref().is_some_and(wlan);
    Net { link: choose(over_wifi, cable(), bars, internet.is_some()), online }
}

/// With both a cable and Wi-Fi, the one Windows uses counts.
fn choose(over_wifi: bool, cable: bool, bars: Option<u8>, internet: bool) -> Link {
    // Windows counts to 5, the icon has 4 parts; connected is never shown as nothing.
    let wifi = |b: u8| Link::Wifi((b.min(5) * 4).div_ceil(5).max(1));
    match bars {
        _ if over_wifi => wifi(bars.unwrap_or(5)),
        _ if cable => Link::Cable,
        Some(b) => wifi(b),
        None if internet => Link::Other,
        None => Link::Nothing,
    }
}

/// Go through the network adapters that are really there. (Not those made by a VPN or a virtual
/// machine, nor the layers Windows lists on top of each.)
fn adapters(mut f: impl FnMut(&MIB_IF_ROW2)) {
    unsafe {
        let mut t = std::ptr::null_mut();
        if GetIfTable2(&mut t) != ERROR_SUCCESS || t.is_null() {
            return;
        }
        let rows = std::slice::from_raw_parts((&raw const (*t).Table).cast::<MIB_IF_ROW2>(), (*t).NumEntries as usize);
        // First bit: HardwareInterface, second: FilterInterface.
        rows.iter().filter(|r| r.InterfaceAndOperStatusFlags._bitfield & 3 == 1 && r.OperStatus == IfOperStatusUp).for_each(&mut f);
        FreeMibTable(t as *const c_void);
    }
}

/// Is a network cable plugged in?
fn cable() -> bool {
    let mut found = false;
    adapters(|r| found |= r.Type == IF_TYPE_ETHERNET_CSMACD && r.PhysicalMediumType != NdisPhysicalMediumBluetooth && r.MediaConnectState == MediaConnectStateConnected);
    found
}

/// Bytes received and sent since the PC started.
pub fn totals() -> (u64, u64) {
    let mut n = (0, 0);
    adapters(|r| n = (n.0 + r.InOctets, n.1 + r.OutOctets));
    n
}

/// Reads the real connection of this PC.
#[cfg(test)]
pub fn selftest() {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
    }
    println!("network: {:?}, cable plugged in: {}", read(), cable());
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_connection_in_use_is_shown() {
        assert_eq!(choose(false, true, None, true), Link::Cable);
        // Both: whichever Windows uses.
        assert_eq!(choose(false, true, Some(4), true), Link::Cable);
        assert_eq!(choose(true, true, Some(5), true), Link::Wifi(4));
        // A cable without internet is still a cable.
        assert_eq!(choose(false, true, None, false), Link::Cable);
        assert_eq!(choose(false, false, Some(0), true), Link::Wifi(1));
        assert_eq!(choose(false, false, None, true), Link::Other);
        assert_eq!(choose(false, false, None, false), Link::Nothing);
    }
}
