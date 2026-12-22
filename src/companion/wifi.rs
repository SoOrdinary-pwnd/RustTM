//! Wi-Fi for the island's panel: networks in range, joining and leaving them, saved ones,
//! connection details, QR codes, and the mobile hotspot. One worker thread that sleeps, with
//! nothing open, while the panel is closed.

#![allow(non_upper_case_globals)]

use std::collections::HashMap;
use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};
use std::sync::mpsc::{RecvTimeoutError, Sender, channel};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use windows::Networking::Connectivity::{NetworkConnectivityLevel, NetworkInformation};
use windows::Networking::NetworkOperators::{NetworkOperatorTetheringManager, TetheringOperationStatus, TetheringOperationalState};
use windows::Win32::Foundation::{ERROR_ACCESS_DENIED, ERROR_SUCCESS, HANDLE};
use windows::Win32::NetworkManagement::IpHelper::{GAA_FLAG_INCLUDE_GATEWAYS, GetAdaptersAddresses, IP_ADAPTER_ADDRESSES_LH};
use windows::Win32::NetworkManagement::WiFi::*;
use windows::Win32::Networking::WinSock::{AF_INET, AF_UNSPEC, SOCKADDR_IN, SOCKADDR_IN6, SOCKET_ADDRESS};
use windows::Win32::System::Com::{COINIT_MULTITHREADED, CoInitializeEx};
use windows::core::{GUID, HSTRING, PCWSTR, PWSTR};

use super::hub::*;
use super::wifi_xml as xml;

pub enum WifiCmd {
    Watch(bool),
    Scan,
    /// Join a network; with a password when it isn't saved (or the saved one is wrong).
    Join { id: u64, key: Option<String>, auto: bool },
    JoinHidden { name: String, key: String, auto: bool },
    Drop,
    Forget(u64),
    Auto(u64),
    Share(u64),
    ShareHotspot,
    Unshare,
    Hotspot,
    /// From Windows: (what happened, reason, profile).
    Event(i32, u32, String),
    HotspotDone(Result<bool, String>),
}

/// Has Windows decided whether RustTM may see networks? The first look makes it ask the user, and
/// that call only comes back with the answer: it is made on a thread of its own, and until then
/// nothing else here that would wait for it is called.
static DECIDED: AtomicBool = AtomicBool::new(false);
/// Calls that may wait at the same time: opening the panel again asks again (the question may have
/// been missed, or the answer given in Windows' settings).
const ASKS: u8 = 4;
static WAITING: AtomicU8 = AtomicU8::new(0);

/// Nothing Windows sends: "the question was answered".
const ANSWERED: i32 = -1;

fn ask(tx: Sender<WifiCmd>, guid: GUID) {
    if DECIDED.load(Ordering::Acquire) || WAITING.load(Ordering::Acquire) >= ASKS {
        return;
    }
    WAITING.fetch_add(1, Ordering::AcqRel);
    let t = std::thread::Builder::new().name("companion-wifi-ask".into()).spawn(move || {
        unsafe {
            let (mut h, mut v) = (HANDLE::default(), 0);
            if WlanOpenHandle(2, None, &mut v, &mut h) == 0 {
                let mut p = std::ptr::null_mut();
                WlanGetAvailableNetworkList(h, &guid, 0, None, &mut p);
                drop(Mem(p));
                WlanCloseHandle(h, None);
            }
        }
        WAITING.fetch_sub(1, Ordering::AcqRel);
        DECIDED.store(true, Ordering::Release);
        let _ = tx.send(WifiCmd::Event(ANSWERED, 0, String::new()));
    });
    if t.is_err() {
        WAITING.fetch_sub(1, Ordering::AcqRel);
    }
}

/// How long joining may take.
const PATIENCE: Duration = Duration::from_secs(25);

/// Name of the network Wi-Fi is connected to. (Doesn't need the location permission.)
pub fn connected_name() -> String {
    let find = || -> windows::core::Result<Option<String>> {
        for p in NetworkInformation::GetConnectionProfiles()? {
            if p.IsWlanConnectionProfile()? && p.GetNetworkConnectivityLevel()? != NetworkConnectivityLevel::None {
                return Ok(Some(p.ProfileName()?.to_string_lossy()));
            }
        }
        Ok(None)
    };
    find().ok().flatten().unwrap_or_default()
}

fn id_of(ssid: &[u8]) -> u64 {
    ssid.iter().fold(0xcbf2_9ce4_8422_2325, |h, b| (h ^ *b as u64).wrapping_mul(0x100_0000_01b3))
}

fn text(w: &[u16]) -> String {
    String::from_utf16_lossy(&w[..w.iter().position(|c| *c == 0).unwrap_or(w.len())])
}

fn ssid_of(s: &DOT11_SSID) -> Vec<u8> {
    s.ucSSID[..(s.uSSIDLength as usize).min(32)].to_vec()
}

/// Windows' memory, freed when it goes.
struct Mem<T>(*mut T);

impl<T> Drop for Mem<T> {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe { WlanFreeMemory(self.0 as *const c_void) }
        }
    }
}

/// What it takes to join a network.
#[derive(Clone)]
struct Raw {
    ssid: Vec<u8>,
    sec: Sec,
    cipher: &'static str,
    profile: Option<String>,
}

/// A saved network.
#[derive(Clone)]
struct Saved {
    ssid: Vec<u8>,
    auto: bool,
    sec: Sec,
}

struct Session {
    h: HANDLE,
    guid: GUID,
    /// The callback's sender; freed after Windows was told to stop calling.
    ctx: *mut Sender<WifiCmd>,
    raw: HashMap<u64, Raw>,
    saved: HashMap<String, Saved>,
}

unsafe extern "system" fn on_event(d: *mut L2_NOTIFICATION_DATA, ctx: *mut c_void) {
    unsafe {
        let (Some(d), Some(tx)) = (d.as_ref(), (ctx as *const Sender<WifiCmd>).as_ref()) else { return };
        if d.NotificationSource != WLAN_NOTIFICATION_SOURCE_ACM {
            return;
        }
        let code = d.NotificationCode as i32;
        let full = d.dwDataSize as usize >= std::mem::offset_of!(WLAN_CONNECTION_NOTIFICATION_DATA, strProfileXml);
        let joins = [wlan_notification_acm_connection_start, wlan_notification_acm_connection_complete, wlan_notification_acm_connection_attempt_fail, wlan_notification_acm_disconnected];
        let (reason, profile) = if joins.iter().any(|j| j.0 == code) && full && !d.pData.is_null() {
            let c = d.pData as *const WLAN_CONNECTION_NOTIFICATION_DATA;
            (std::ptr::addr_of!((*c).wlanReasonCode).read_unaligned(), text(&std::ptr::addr_of!((*c).strProfileName).read_unaligned()))
        } else {
            (0, String::new())
        };
        let _ = tx.send(WifiCmd::Event(code, reason, profile));
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        unsafe {
            // Waits for a callback that is running.
            WlanRegisterNotification(self.h, WLAN_NOTIFICATION_SOURCES(0), false, None, None, None, None);
            WlanCloseHandle(self.h, None);
            drop(Box::from_raw(self.ctx));
        }
    }
}

fn explain(reason: u32) -> String {
    let mut b = vec![0u16; 512];
    // Windows writes into it.
    let s = unsafe { std::slice::from_raw_parts(b.as_mut_ptr() as *const u16, b.len()) };
    unsafe { WlanReasonCodeToString(reason, s, None) };
    let t = text(&b);
    t.trim().trim_end_matches('.').to_string()
}

fn sec_of(on: bool, auth: DOT11_AUTH_ALGORITHM, cipher: DOT11_CIPHER_ALGORITHM) -> (Sec, &'static str) {
    let c = match cipher {
        DOT11_CIPHER_ALGO_TKIP => "TKIP",
        DOT11_CIPHER_ALGO_GCMP_256 => "GCMP256",
        _ => "AES",
    };
    let wep = matches!(cipher, DOT11_CIPHER_ALGO_WEP | DOT11_CIPHER_ALGO_WEP40 | DOT11_CIPHER_ALGO_WEP104);
    let s = match auth {
        DOT11_AUTH_ALGO_WPA_PSK => Sec::Wpa,
        DOT11_AUTH_ALGO_RSNA_PSK => Sec::Wpa2,
        DOT11_AUTH_ALGO_WPA3_SAE => Sec::Wpa3,
        DOT11_AUTH_ALGO_OWE => Sec::Owe,
        DOT11_AUTH_ALGO_80211_OPEN | DOT11_AUTH_ALGO_80211_SHARED_KEY if wep => Sec::Wep,
        DOT11_AUTH_ALGO_80211_OPEN if !on => Sec::Open,
        _ if !on => Sec::Open,
        _ => Sec::Work,
    };
    (s, c)
}

fn sec_of_profile(x: &str) -> Sec {
    if xml::tag(x, "useOneX").is_some_and(|v| v == "true") {
        return Sec::Work;
    }
    match (xml::tag(x, "authentication").unwrap_or_default().as_str(), xml::tag(x, "encryption").unwrap_or_default().as_str()) {
        ("WPA2PSK", _) => Sec::Wpa2,
        ("WPA3SAE", _) => Sec::Wpa3,
        ("WPAPSK", _) => Sec::Wpa,
        ("OWE", _) => Sec::Owe,
        (_, "WEP") => Sec::Wep,
        ("open", _) => Sec::Open,
        _ => Sec::Work,
    }
}

impl Session {
    /// `None`: no Wi-Fi adapter (or its service is off).
    fn open(tx: &Sender<WifiCmd>) -> Option<Self> {
        unsafe {
            let (mut h, mut v) = (HANDLE::default(), 0);
            if WlanOpenHandle(2, None, &mut v, &mut h) != 0 {
                return None;
            }
            let mut p = std::ptr::null_mut();
            let guid = (WlanEnumInterfaces(h, None, &mut p) == 0 && !p.is_null())
                .then(|| {
                    let m = Mem(p);
                    let list = std::slice::from_raw_parts((&raw const (*m.0).InterfaceInfo).cast::<WLAN_INTERFACE_INFO>(), (*m.0).dwNumberOfItems as usize);
                    list.iter().find(|i| i.isState == wlan_interface_state_connected).or(list.first()).map(|i| i.InterfaceGuid)
                })
                .flatten();
            let Some(guid) = guid else {
                WlanCloseHandle(h, None);
                return None;
            };
            let ctx = Box::into_raw(Box::new(tx.clone()));
            WlanRegisterNotification(h, WLAN_NOTIFICATION_SOURCE_ACM, true, Some(on_event), Some(ctx as *const c_void), None, None);
            ask(tx.clone(), guid);
            Some(Self { h, guid, ctx, raw: HashMap::new(), saved: HashMap::new() })
        }
    }

    fn query<T: Copy>(&self, op: WLAN_INTF_OPCODE) -> Option<T> {
        unsafe {
            let (mut n, mut p) = (0u32, std::ptr::null_mut::<c_void>());
            if WlanQueryInterface(self.h, &self.guid, op, None, &mut n, &mut p, None) != 0 || p.is_null() {
                return None;
            }
            let m = Mem(p);
            (n as usize >= std::mem::size_of::<T>()).then(|| m.0.cast::<T>().read_unaligned())
        }
    }

    fn radio_on(&self) -> bool {
        let Some(r) = self.query::<WLAN_RADIO_STATE>(wlan_intf_opcode_radio_state) else { return false };
        r.PhyRadioState[..(r.dwNumberOfPhys as usize).min(64)]
            .iter()
            .any(|p| p.dot11SoftwareRadioState == dot11_radio_state_on && p.dot11HardwareRadioState != dot11_radio_state_off)
    }

    fn scan(&self) -> bool {
        unsafe { WlanScan(self.h, &self.guid, None, None, None) == 0 }
    }

    /// The profile's XML. `plain` also asks for the readable password.
    fn xml(&self, name: &str, plain: bool) -> Result<(String, u32), u32> {
        unsafe {
            let mut p = PWSTR::null();
            let mut flags = if plain { WLAN_PROFILE_GET_PLAINTEXT_KEY } else { 0 };
            let r = WlanGetProfile(self.h, &self.guid, &HSTRING::from(name), None, &mut p, Some(&mut flags), None);
            if r != 0 || p.is_null() {
                return Err(r);
            }
            let m = Mem(p.0);
            Ok((PCWSTR(m.0).to_string().unwrap_or_default(), flags & !WLAN_PROFILE_GET_PLAINTEXT_KEY))
        }
    }

    /// Saved networks; a profile is only read again when Windows says that something changed.
    fn read_saved(&mut self, fresh: bool) {
        if fresh {
            self.saved.clear();
        }
        let names: Vec<String> = unsafe {
            let mut p = std::ptr::null_mut();
            if WlanGetProfileList(self.h, &self.guid, None, &mut p) != 0 || p.is_null() {
                return;
            }
            let m = Mem(p);
            let list = std::slice::from_raw_parts((&raw const (*m.0).ProfileInfo).cast::<WLAN_PROFILE_INFO>(), (*m.0).dwNumberOfItems as usize);
            list.iter().map(|i| text(&i.strProfileName)).collect()
        };
        self.saved.retain(|n, _| names.contains(n));
        for n in names {
            if self.saved.contains_key(&n) {
                continue;
            }
            let Ok((x, _)) = self.xml(&n, false) else { continue };
            let ssid = xml::ssids(&x).into_iter().next().unwrap_or_else(|| n.clone().into_bytes());
            self.saved.insert(n, Saved { ssid, auto: xml::is_auto(&x), sec: sec_of_profile(&x) });
        }
    }

    /// Bands and channels: name → (bands, best signal, its band and channel), and each router's
    /// frequency by its address.
    fn stations(&self) -> (HashMap<Vec<u8>, u8>, HashMap<[u8; 6], u32>) {
        let (mut bands, mut freq) = (HashMap::new(), HashMap::new());
        unsafe {
            let mut p = std::ptr::null_mut();
            if WlanGetNetworkBssList(self.h, &self.guid, None, dot11_BSS_type_any, false, None, &mut p) != 0 || p.is_null() {
                return (bands, freq);
            }
            let m = Mem(p);
            let first = (&raw const (*m.0).wlanBssEntries).cast::<WLAN_BSS_ENTRY>();
            for i in 0..(*m.0).dwNumberOfItems as usize {
                let e = first.add(i);
                let khz = (&raw const (*e).ulChCenterFrequency).read_unaligned();
                let ssid = ssid_of(&(&raw const (*e).dot11Ssid).read_unaligned());
                *bands.entry(ssid).or_insert(0) |= xml::channel(khz).0;
                freq.insert((&raw const (*e).dot11Bssid).read_unaligned(), khz);
            }
        }
        (bands, freq)
    }

    /// Everything the panel shows.
    fn read(&mut self, w: &mut Wifi) {
        w.ready = true;
        w.adapter = true;
        w.on = self.radio_on();
        let old = std::mem::take(&mut w.nets);
        self.raw.clear();
        self.read_saved(false);
        let mut nets: Vec<WifiNet> = Vec::new();
        let mut denied = false;
        w.asking = !DECIDED.load(Ordering::Acquire);
        if w.on && w.asking {
            w.link = None;
        } else if w.on {
            let (bands, freq) = self.stations();
            unsafe {
                let mut p = std::ptr::null_mut();
                let r = WlanGetAvailableNetworkList(self.h, &self.guid, 0, None, &mut p);
                denied = r == ERROR_ACCESS_DENIED.0;
                if r == 0 && !p.is_null() {
                    let m = Mem(p);
                    let list = std::slice::from_raw_parts((&raw const (*m.0).Network).cast::<WLAN_AVAILABLE_NETWORK>(), (*m.0).dwNumberOfItems as usize);
                    for a in list {
                        let ssid = ssid_of(&a.dot11Ssid);
                        if ssid.is_empty() {
                            continue; // a hidden one that isn't saved
                        }
                        let id = id_of(&ssid);
                        let (sec, cipher) = sec_of(a.bSecurityEnabled.as_bool(), a.dot11DefaultAuthAlgorithm, a.dot11DefaultCipherAlgorithm);
                        let prof = Some(text(&a.strProfileName)).filter(|p| !p.is_empty() && a.dwFlags & WLAN_AVAILABLE_NETWORK_HAS_PROFILE != 0);
                        let connected = a.dwFlags & WLAN_AVAILABLE_NETWORK_CONNECTED != 0;
                        let auto = prof.as_ref().and_then(|p| self.saved.get(p)).is_some_and(|s| s.auto);
                        // Windows lists a network twice when it is saved.
                        if let Some(n) = nets.iter_mut().find(|n| n.id == id) {
                            n.signal = n.signal.max(a.wlanSignalQuality.min(100) as u8);
                            n.connected |= connected;
                            if let (Some(p), Some(r)) = (prof, self.raw.get_mut(&id)) {
                                (n.saved, n.auto) = (true, auto);
                                r.profile = Some(p);
                            }
                            continue;
                        }
                        nets.push(WifiNet {
                            id,
                            name: String::from_utf8_lossy(&ssid).chars().filter(|c| !c.is_control()).collect(),
                            signal: a.wlanSignalQuality.min(100) as u8,
                            sec,
                            saved: prof.is_some(),
                            auto,
                            connected,
                            in_range: true,
                            bands: bands.get(&ssid).copied().unwrap_or(0),
                            error: String::new(),
                        });
                        self.raw.insert(id, Raw { ssid, sec, cipher, profile: prof });
                    }
                }
            }
            w.link = self.link(&freq);
        } else {
            w.link = None;
        }
        // The connected one may be missing from the list (or the list from us).
        let cur = connected_name();
        for (name, s) in &self.saved {
            let id = id_of(&s.ssid);
            if let Some(n) = nets.iter_mut().find(|n| n.id == id) {
                n.saved = true;
                n.auto |= s.auto;
                if let Some(r) = self.raw.get_mut(&id) {
                    r.profile.get_or_insert_with(|| name.clone());
                }
                continue;
            }
            let connected = w.on && w.link.is_some() && *name == cur;
            nets.push(WifiNet {
                id,
                name: String::from_utf8_lossy(&s.ssid).chars().filter(|c| !c.is_control()).collect(),
                sec: s.sec,
                saved: true,
                auto: s.auto,
                connected,
                in_range: connected,
                ..Default::default()
            });
            self.raw.insert(id, Raw { ssid: s.ssid.clone(), sec: s.sec, cipher: "AES", profile: Some(name.clone()) });
        }
        for n in &mut nets {
            if let Some(o) = old.iter().find(|o| o.id == n.id)
                && !n.connected
            {
                n.error = o.error.clone();
            }
        }
        // Steady order: small changes in signal don't move anything.
        nets.sort_by(|a, b| {
            let k = |n: &WifiNet| (!n.connected, !n.in_range, 4 - bars(n.signal), !n.saved);
            k(a).cmp(&k(b)).then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase())).then(a.id.cmp(&b.id))
        });
        w.nets = nets;
        w.denied = denied;
        w.hotspot = hotspot(w.hotspot.as_ref().is_some_and(|h| h.busy));
    }

    fn link(&self, freq: &HashMap<[u8; 6], u32>) -> Option<WifiLink> {
        let mut l = addresses(&self.guid).unwrap_or_default();
        match self.query::<WLAN_CONNECTION_ATTRIBUTES>(wlan_intf_opcode_current_connection) {
            Some(c) if c.isState == wlan_interface_state_connected => {
                let a = c.wlanAssociationAttributes;
                (l.down, l.up) = (a.ulRxRate / 1000, a.ulTxRate / 1000);
                (l.band, l.channel) = freq.get(&a.dot11Bssid).map_or((0, 0), |f| xml::channel(*f));
                l.standard = match a.dot11PhyType {
                    dot11_phy_type_ht => "Wi-Fi 4",
                    dot11_phy_type_vht => "Wi-Fi 5",
                    dot11_phy_type_he if l.band == GHZ_6 => "Wi-Fi 6E",
                    dot11_phy_type_he => "Wi-Fi 6",
                    dot11_phy_type_eht => "Wi-Fi 7",
                    _ => "",
                }
                .into();
                Some(l)
            }
            // Without the location permission only the addresses are known.
            _ => (!connected_name().is_empty() && !l.ip.is_empty()).then_some(l),
        }
    }

    fn connect(&self, profile: &str, hidden: bool) -> u32 {
        let name = HSTRING::from(profile);
        let p = WLAN_CONNECTION_PARAMETERS {
            wlanConnectionMode: wlan_connection_mode_profile,
            strProfile: PCWSTR(name.as_ptr()),
            pDot11Ssid: std::ptr::null_mut(),
            pDesiredBssidList: std::ptr::null_mut(),
            dot11BssType: dot11_BSS_type_infrastructure,
            dwFlags: if hidden { WLAN_CONNECTION_HIDDEN_NETWORK } else { 0 },
        };
        unsafe { WlanConnect(self.h, &self.guid, &p, None) }
    }

    /// Save a profile: for everybody on this PC, or for this user when that isn't allowed.
    fn store(&self, x: &str, flags: Option<u32>) -> Result<(), String> {
        let x = HSTRING::from(x);
        let mut why = 0;
        let mut set = |f: u32| unsafe { WlanSetProfile(self.h, &self.guid, f, &x, PCWSTR::null(), true, None, &mut why) };
        let mut r = set(flags.unwrap_or(0));
        if r == ERROR_ACCESS_DENIED.0 && flags.is_none() {
            r = set(WLAN_PROFILE_USER);
        }
        match r {
            0 => Ok(()),
            5 => Err("Only an administrator can change this network".into()),
            _ if why != 0 => Err(explain(why)),
            _ => Err(format!("Windows couldn't save the network (error {r})")),
        }
    }

    fn forget(&self, profile: &str) -> u32 {
        unsafe { WlanDeleteProfile(self.h, &self.guid, &HSTRING::from(profile), None) }
    }
}

/// Signal as 0..=4.
pub fn bars(signal: u8) -> u8 {
    match signal {
        0..=9 => 0,
        10..=34 => 1,
        35..=54 => 2,
        55..=77 => 3,
        _ => 4,
    }
}

fn ip(a: &SOCKET_ADDRESS) -> Option<String> {
    unsafe {
        let s = a.lpSockaddr.as_ref()?;
        if s.sa_family == AF_INET {
            let v = (a.lpSockaddr as *const SOCKADDR_IN).read_unaligned();
            Some(std::net::Ipv4Addr::from(u32::from_be(v.sin_addr.S_un.S_addr)).to_string())
        } else {
            let v = (a.lpSockaddr as *const SOCKADDR_IN6).read_unaligned();
            Some(std::net::Ipv6Addr::from(v.sin6_addr.u.Byte).to_string())
        }
    }
}

/// The adapter's addresses.
fn addresses(guid: &GUID) -> Option<WifiLink> {
    let name = format!("{{{guid:?}}}");
    let mut buf = vec![0u64; 4096];
    for _ in 0..3 {
        let mut n = (buf.len() * 8) as u32;
        let r = unsafe { GetAdaptersAddresses(AF_UNSPEC.0 as u32, GAA_FLAG_INCLUDE_GATEWAYS, None, Some(buf.as_mut_ptr().cast()), &mut n) };
        if r == ERROR_SUCCESS.0 {
            break;
        }
        if r != 111 {
            return None;
        }
        buf.resize(n as usize / 8 + 256, 0);
    }
    unsafe {
        let mut p = buf.as_ptr().cast::<IP_ADAPTER_ADDRESSES_LH>();
        while let Some(a) = p.as_ref() {
            if a.AdapterName.to_string().is_ok_and(|n| n.eq_ignore_ascii_case(&name)) {
                let v4 = |s: &String| !s.contains(':');
                let mut l = WifiLink {
                    mac: a.PhysicalAddress[..(a.PhysicalAddressLength as usize).min(8)].iter().map(|b| format!("{b:02X}")).collect::<Vec<_>>().join(":"),
                    ..Default::default()
                };
                let mut u = a.FirstUnicastAddress;
                while let Some(x) = u.as_ref() {
                    if let Some(s) = ip(&x.Address).filter(|s| v4(s) || l.ip.is_empty()) {
                        l.ip = s;
                    }
                    u = x.Next;
                }
                let mut g = a.FirstGatewayAddress;
                while let Some(x) = g.as_ref() {
                    if let Some(s) = ip(&x.Address).filter(|s| v4(s) || l.gateway.is_empty()) {
                        l.gateway = s;
                    }
                    g = x.Next;
                }
                let mut dns = Vec::new();
                let mut d = a.FirstDnsServerAddress;
                while let Some(x) = d.as_ref() {
                    dns.extend(ip(&x.Address));
                    d = x.Next;
                }
                dns.sort_by_key(|s| !v4(s));
                dns.truncate(2);
                l.dns = dns.join(", ");
                return Some(l);
            }
            p = a.Next;
        }
    }
    None
}

// ---------------- mobile hotspot ----------------

fn tether() -> windows::core::Result<NetworkOperatorTetheringManager> {
    NetworkOperatorTetheringManager::CreateFromConnectionProfile(&NetworkInformation::GetInternetConnectionProfile()?)
}

/// `None`: no internet to share, or this PC can't.
fn hotspot(busy: bool) -> Option<Hotspot> {
    let t = tether().ok()?;
    let s = t.TetheringOperationalState().ok()?;
    let name = t.GetCurrentAccessPointConfiguration().and_then(|c| c.Ssid()).map(|s| s.to_string_lossy()).unwrap_or_default();
    Some(Hotspot {
        on: s == TetheringOperationalState::On,
        busy: busy || s == TetheringOperationalState::InTransition,
        name,
        clients: t.ClientCount().unwrap_or(0),
    })
}

/// Turn it on or off; takes a few seconds.
fn switch_hotspot() -> Result<bool, String> {
    let e = |e: windows::core::Error| format!("Hotspot: {}", e.message());
    let t = tether().map_err(|_| "The hotspot needs an internet connection to share".to_string())?;
    let on = t.TetheringOperationalState().map_err(e)? == TetheringOperationalState::On;
    let r = if on { t.StopTetheringAsync() } else { t.StartTetheringAsync() }.and_then(|o| o.join()).map_err(e)?;
    match r.Status().map_err(e)? {
        TetheringOperationStatus::Success => Ok(!on),
        TetheringOperationStatus::WiFiDeviceOff => Err("Turn on Wi-Fi first, the hotspot uses it".into()),
        s => {
            let m = r.AdditionalErrorMessage().map(|m| m.to_string_lossy()).unwrap_or_default();
            Err(if m.trim().is_empty() { format!("Windows couldn't change the hotspot (code {})", s.0) } else { m })
        }
    }
}

fn share(name: String, key: Option<String>, sec: Sec) -> Share {
    let open = !sec.needs_key();
    let qr = (open || key.is_some()).then(|| xml::qr_text(&name, key.as_deref(), sec == Sec::Wep, false)).and_then(|t| {
        let q = qrcodegen::QrCode::encode_text(&t, qrcodegen::QrCodeEcc::Medium).ok()?;
        let n = q.size();
        Some((n as usize, (0..n * n).map(|i| q.get_module(i % n, i / n)).collect()))
    });
    Share { name, key, open, qr }
}

// ---------------- worker ----------------

/// A network being joined.
struct Joining {
    id: u64,
    profile: String,
    name: String,
    since: Instant,
    reason: u32,
    /// The profile was written for this: undo that when it doesn't work (`Some(old)` = put back).
    undo: Option<Option<(String, u32)>>,
}

pub fn spawn(state: Arc<Mutex<Wifi>>, notify: impl Fn() + Send + 'static, note: impl Fn(String) + Send + 'static) -> Sender<WifiCmd> {
    let (tx, rx) = channel::<WifiCmd>();
    let me = tx.clone();
    let _ = std::thread::Builder::new().name("companion-wifi".into()).spawn(move || {
        unsafe {
            let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        }
        let mut open = false;
        let mut s: Option<Session> = None;
        let mut joining: Option<Joining> = None;
        let mut w = Wifi::default();
        let mut scanned: Option<Instant> = None;
        let mut read_at = Instant::now();
        loop {
            let first = if open || joining.is_some() {
                match rx.recv_timeout(Duration::from_millis(1000)) {
                    Ok(c) => Some(c),
                    Err(RecvTimeoutError::Timeout) => None,
                    Err(RecvTimeoutError::Disconnected) => return,
                }
            } else {
                // Closed: let go of everything.
                s = None;
                w = Wifi::default();
                scanned = None;
                if let Ok(mut g) = state.lock() {
                    *g = Wifi::default();
                }
                match rx.recv() {
                    Ok(c) => Some(c),
                    Err(_) => return,
                }
            };
            let was_on = w.on;
            let mut again = false;
            let mut end: Option<Result<(), String>> = None;
            for c in first.into_iter().chain(rx.try_iter().take(50)) {
                match c {
                    WifiCmd::Watch(on) => {
                        open = on;
                        again = on;
                    }
                    WifiCmd::Scan => scanned = None,
                    WifiCmd::Join { id, key, auto } => {
                        let Some(se) = s.as_ref().filter(|_| joining.is_none()) else { continue };
                        let Some(raw) = se.raw.get(&id).cloned() else { continue };
                        let name = String::from_utf8_lossy(&raw.ssid).into_owned();
                        joining = start(se, id, name, &raw, key, auto, false, &mut w, &note);
                        again = true;
                    }
                    WifiCmd::JoinHidden { name, key, auto } => {
                        let Some(se) = s.as_ref().filter(|_| joining.is_none()) else { continue };
                        let ssid = name.clone().into_bytes();
                        let sec = if key.is_empty() { Sec::Open } else { Sec::Wpa2 };
                        let raw = Raw { ssid: ssid.clone(), sec, cipher: "AES", profile: None };
                        joining = start(se, id_of(&ssid), name, &raw, Some(key), auto, true, &mut w, &note);
                        again = true;
                    }
                    WifiCmd::Drop => {
                        if let Some(se) = &s {
                            let r = unsafe { WlanDisconnect(se.h, &se.guid, None) };
                            note(if r == 0 { "Disconnected".into() } else { format!("Couldn't disconnect (error {r})") });
                            again = true;
                        }
                    }
                    WifiCmd::Forget(id) => {
                        if let Some(se) = &mut s
                            && let Some(p) = se.raw.get(&id).and_then(|r| r.profile.clone())
                        {
                            note(match se.forget(&p) {
                                0 => format!("Forgot {p}"),
                                5 => "Only an administrator can forget this network".into(),
                                r => format!("Couldn't forget it (error {r})"),
                            });
                            se.read_saved(true);
                            again = true;
                        }
                    }
                    WifiCmd::Auto(id) => {
                        if let Some(se) = &mut s
                            && let Some(p) = se.raw.get(&id).and_then(|r| r.profile.clone())
                        {
                            let r = se.xml(&p, false).map_err(|e| format!("Couldn't read the network (error {e})")).and_then(|(x, f)| {
                                let to = !xml::is_auto(&x);
                                se.store(&xml::with_auto(&x, to), Some(f)).map(|_| to)
                            });
                            note(match r {
                                Ok(true) => format!("Joins {p} by itself when it is in range"),
                                Ok(false) => format!("Won't join {p} by itself"),
                                Err(e) => e,
                            });
                            se.read_saved(true);
                            again = true;
                        }
                    }
                    WifiCmd::Share(id) => {
                        if let Some(se) = &s
                            && let Some(r) = se.raw.get(&id)
                        {
                            let key = r.profile.as_ref().and_then(|p| se.xml(p, true).ok()).and_then(|(x, _)| xml::key(&x));
                            w.share = Some(share(String::from_utf8_lossy(&r.ssid).into_owned(), key, r.sec));
                            again = true;
                        }
                    }
                    WifiCmd::ShareHotspot => {
                        if let Ok(c) = tether().and_then(|t| t.GetCurrentAccessPointConfiguration())
                            && let (Ok(n), Ok(k)) = (c.Ssid(), c.Passphrase())
                        {
                            w.share = Some(share(n.to_string_lossy(), Some(k.to_string_lossy()), Sec::Wpa2));
                            again = true;
                        }
                    }
                    WifiCmd::Unshare => {
                        w.share = None;
                        again = true;
                    }
                    WifiCmd::Hotspot => {
                        if let Some(h) = w.hotspot.as_mut().filter(|h| !h.busy) {
                            h.busy = true;
                            again = true;
                            let back = me.clone();
                            let _ = std::thread::Builder::new().name("companion-hotspot".into()).spawn(move || {
                                let _ = back.send(WifiCmd::HotspotDone(switch_hotspot()));
                            });
                        }
                    }
                    WifiCmd::HotspotDone(r) => {
                        if let Some(h) = &mut w.hotspot {
                            h.busy = false;
                        }
                        note(match r {
                            Ok(true) => "The hotspot is on".into(),
                            Ok(false) => "The hotspot is off".into(),
                            Err(e) => e,
                        });
                        again = true;
                    }
                    WifiCmd::Event(code, reason, profile) => {
                        again = true;
                        let ours = joining.as_mut().filter(|j| j.profile == profile);
                        match WLAN_NOTIFICATION_ACM(code) {
                            WLAN_NOTIFICATION_ACM(ANSWERED) => scanned = None,
                            wlan_notification_acm_scan_complete | wlan_notification_acm_scan_fail | wlan_notification_acm_scan_list_refresh => w.scanning = false,
                            wlan_notification_acm_profile_change | wlan_notification_acm_profile_name_change => {
                                if let Some(se) = &mut s {
                                    se.read_saved(true);
                                }
                            }
                            wlan_notification_acm_connection_attempt_fail => {
                                if let Some(j) = ours {
                                    j.reason = reason;
                                    // The router said no: more tries won't help.
                                    if secret(reason) {
                                        end = Some(Err(explain(reason)));
                                    }
                                }
                            }
                            wlan_notification_acm_connection_complete => {
                                if let Some(j) = ours {
                                    let r = if reason != 0 { reason } else { j.reason };
                                    end = Some(if reason == 0 { Ok(()) } else { Err(explain(r)) });
                                    j.reason = r;
                                }
                            }
                            _ => {}
                        }
                    }
                }
            }
            if let Some(j) = &joining
                && end.is_none()
                && j.since.elapsed() > PATIENCE
            {
                end = Some(Err(if j.reason != 0 { explain(j.reason) } else { "it didn't answer".into() }));
            }
            if let Some(r) = end
                && let Some(j) = joining.take()
            {
                w.busy = None;
                match r {
                    Ok(()) => note(format!("Connected to {}", j.name)),
                    Err(why) => {
                        let wrong = j.undo.is_some() && secret(j.reason);
                        if let Some(se) = &mut s {
                            match &j.undo {
                                Some(Some((old, flags))) => {
                                    let _ = se.store(old, Some(*flags));
                                }
                                Some(None) => {
                                    se.forget(&j.profile);
                                }
                                None => {}
                            }
                            se.read_saved(true);
                        }
                        let t = if wrong || secret(j.reason) { "Wrong password?".to_string() } else { format!("Couldn't connect: {why}") };
                        note(format!("{}: {}", j.name, t.trim_start_matches("Couldn't connect: ")));
                        if let Some(n) = w.nets.iter_mut().find(|n| n.id == j.id) {
                            n.error = t;
                        }
                    }
                }
                again = true;
            }
            if !open {
                continue;
            }
            if s.is_none() {
                s = Session::open(&me);
            }
            if !again && read_at.elapsed() < Duration::from_millis(2800) {
                continue;
            }
            read_at = Instant::now();
            match &mut s {
                Some(se) => {
                    se.read(&mut w);
                    // Look again when opened, when switched on, and every half minute.
                    let due = scanned.is_none_or(|t| t.elapsed() > Duration::from_secs(30));
                    if w.on && !w.asking && (due || !was_on) && joining.is_none() {
                        scanned = Some(Instant::now());
                        w.scanning = se.scan();
                    }
                    if scanned.is_some_and(|t| t.elapsed() > Duration::from_secs(6)) {
                        w.scanning = false;
                    }
                }
                None => w = Wifi { ready: true, hotspot: hotspot(false), share: w.share.take(), ..Default::default() },
            }
            w.busy = joining.as_ref().map(|j| j.id);
            let changed = state.lock().is_ok_and(|mut g| {
                let c = *g != w;
                if c {
                    *g = w.clone();
                }
                c
            });
            if changed {
                notify();
            }
        }
    });
    tx
}

/// Does this failure point to the password?
fn secret(reason: u32) -> bool {
    matches!(
        reason,
        WLAN_REASON_CODE_MSMSEC_PSK_MISMATCH_SUSPECTED | WLAN_REASON_CODE_MSMSEC_KEY_START_TIMEOUT | WLAN_REASON_CODE_MSMSEC_KEY_SUCCESS_TIMEOUT | WLAN_REASON_CODE_MSMSEC_KEY_FORMAT
    )
}

#[allow(clippy::too_many_arguments)]
fn start(se: &Session, id: u64, name: String, raw: &Raw, key: Option<String>, auto: bool, hidden: bool, w: &mut Wifi, note: &impl Fn(String)) -> Option<Joining> {
    if let Some(n) = w.nets.iter_mut().find(|n| n.id == id) {
        n.error.clear();
    }
    let mut undo = None;
    let profile = match (&raw.profile, key) {
        // Saved, and the password is fine as far as we know.
        (Some(p), None) => p.clone(),
        (p, key) => {
            let shown: String = name.chars().filter(|c| !c.is_control()).collect();
            let prof = p.clone().unwrap_or(shown);
            let new = xml::New { name: &prof, ssid: &raw.ssid, sec: raw.sec, cipher: raw.cipher, key: key.as_deref().unwrap_or(""), auto, hidden };
            let Some(x) = xml::profile(&new) else { return None };
            let old = se.xml(&prof, false).ok();
            if let Err(e) = se.store(&x, None) {
                note(e);
                return None;
            }
            undo = Some(old);
            prof
        }
    };
    let r = se.connect(&profile, hidden);
    if r != 0 {
        if let Some(None) = undo {
            se.forget(&profile);
        }
        note(format!("Windows couldn't start joining {name} (error {r})"));
        return None;
    }
    Some(Joining { id, profile, name, since: Instant::now(), reason: 0, undo })
}

/// Real reads on this PC, for the self-test.
#[cfg(test)]
pub fn selftest() {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
    }
    let (tx, rx) = channel();
    println!("connected to: {:?}", !connected_name().is_empty());
    println!("hotspot: {:?}", hotspot(false).map(|h| (h.on, h.clients)));
    let Some(mut s) = Session::open(&tx) else {
        println!("no Wi-Fi adapter");
        return;
    };
    let mut w = Wifi::default();
    // Meanwhile everything else must answer.
    s.read(&mut w);
    println!("adapter {} on {} asking {}", w.adapter, w.on, w.asking);
    let t = Instant::now();
    while !DECIDED.load(Ordering::Acquire) {
        if t.elapsed() > Duration::from_secs(10) {
            println!("Windows is waiting for the location permission: networks not tested");
            return;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    s.read(&mut w);
    assert!(!w.asking);
    println!("on {} denied {} networks {} saved {} link {}", w.on, w.denied, w.nets.iter().filter(|n| n.in_range).count(), w.nets.iter().filter(|n| n.saved).count(), w.link.is_some());
    if w.on {
        println!("scan started: {}", s.scan());
        let t = Instant::now();
        while t.elapsed() < Duration::from_secs(6) {
            if let Ok(WifiCmd::Event(c, ..)) = rx.recv_timeout(Duration::from_secs(1))
                && c == wlan_notification_acm_scan_complete.0
            {
                break;
            }
        }
        s.read(&mut w);
        for n in w.nets.iter().filter(|n| n.in_range) {
            println!("  a network: {}% {} {:?} saved {} connected {}", n.signal, bands_text(n.bands), n.sec, n.saved, n.connected);
        }
        assert!(w.denied || !w.nets.is_empty() || w.link.is_none());
    }
    let q = share("Test".into(), Some("password1".into()), Sec::Wpa2);
    assert!(q.qr.is_some_and(|(n, m)| n >= 21 && m.len() == n * n && m[0] && m[6]));
}
