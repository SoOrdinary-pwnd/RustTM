//! Text side of Wi-Fi: Windows' network profiles (XML) and QR codes. No Windows calls.

use super::hub::Sec;

pub fn escape(s: &str) -> String {
    let mut o = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '&' => o.push_str("&amp;"),
            '<' => o.push_str("&lt;"),
            '>' => o.push_str("&gt;"),
            '"' => o.push_str("&quot;"),
            '\'' => o.push_str("&apos;"),
            // Not allowed in XML at all.
            c if c.is_control() => {}
            c => o.push(c),
        }
    }
    o
}

fn unescape(s: &str) -> String {
    s.replace("&lt;", "<").replace("&gt;", ">").replace("&quot;", "\"").replace("&apos;", "'").replace("&amp;", "&")
}

/// Text of the first `<tag>`.
pub fn tag(xml: &str, tag: &str) -> Option<String> {
    let from = xml.find(&format!("<{tag}>"))? + tag.len() + 2;
    let len = xml[from..].find(&format!("</{tag}>"))?;
    Some(unescape(&xml[from..from + len]))
}

/// Names (raw bytes) of the networks a profile is for.
pub fn ssids(xml: &str) -> Vec<Vec<u8>> {
    let mut v = Vec::new();
    let mut rest = xml;
    while let Some(i) = rest.find("<SSID>") {
        let end = rest[i..].find("</SSID>").map_or(rest.len(), |e| i + e);
        let one = &rest[i..end];
        let hex = tag(one, "hex").filter(|h| h.len() % 2 == 0 && h.is_ascii()).and_then(|h| {
            (0..h.len()).step_by(2).map(|i| u8::from_str_radix(&h[i..i + 2], 16).ok()).collect::<Option<Vec<u8>>>()
        });
        if let Some(s) = hex.or_else(|| tag(one, "name").map(String::into_bytes)) {
            v.push(s);
        }
        rest = &rest[end..];
    }
    v
}

pub fn is_auto(xml: &str) -> bool {
    // Windows' own default is "auto".
    tag(xml, "connectionMode").is_none_or(|m| m != "manual")
}

pub fn with_auto(xml: &str, auto: bool) -> String {
    let mode = if auto { "auto" } else { "manual" };
    match (xml.find("<connectionMode>"), xml.find("</connectionMode>")) {
        (Some(a), Some(b)) if a < b => format!("{}<connectionMode>{mode}{}", &xml[..a], &xml[b..]),
        // Its place is right after the connection type.
        _ => xml.replacen("</connectionType>", &format!("</connectionType><connectionMode>{mode}</connectionMode>"), 1),
    }
}

/// The password in a profile, when it is readable.
pub fn key(xml: &str) -> Option<String> {
    if tag(xml, "protected").is_some_and(|p| p == "true") {
        return None;
    }
    tag(xml, "keyMaterial")
}

pub struct New<'a> {
    pub name: &'a str,
    pub ssid: &'a [u8],
    pub sec: Sec,
    /// How the data is encrypted: "AES", "TKIP" or "GCMP256".
    pub cipher: &'a str,
    pub key: &'a str,
    pub auto: bool,
    pub hidden: bool,
}

/// A profile Windows can join the network with. `None` for account sign-ins.
pub fn profile(n: &New) -> Option<String> {
    let hex: String = n.ssid.iter().map(|b| format!("{b:02X}")).collect();
    let is_hex = n.key.bytes().all(|b| b.is_ascii_hexdigit());
    let (auth, enc, kind) = match n.sec {
        Sec::Open => ("open", "none", ""),
        Sec::Owe => ("OWE", "AES", ""),
        Sec::Wep => ("open", "WEP", "networkKey"),
        Sec::Wpa => ("WPAPSK", n.cipher, if n.key.len() == 64 && is_hex { "networkKey" } else { "passPhrase" }),
        Sec::Wpa2 => ("WPA2PSK", n.cipher, if n.key.len() == 64 && is_hex { "networkKey" } else { "passPhrase" }),
        Sec::Wpa3 => ("WPA3SAE", n.cipher, "passPhrase"),
        Sec::Work => return None,
    };
    let shared = if kind.is_empty() {
        String::new()
    } else {
        format!("<sharedKey><keyType>{kind}</keyType><protected>false</protected><keyMaterial>{}</keyMaterial></sharedKey>", escape(n.key))
    };
    Some(format!(
        "<?xml version=\"1.0\"?><WLANProfile xmlns=\"http://www.microsoft.com/networking/WLAN/profile/v1\"><name>{name}</name>\
         <SSIDConfig><SSID><hex>{hex}</hex><name>{name}</name></SSID><nonBroadcast>{hidden}</nonBroadcast></SSIDConfig>\
         <connectionType>ESS</connectionType><connectionMode>{mode}</connectionMode>\
         <MSM><security><authEncryption><authentication>{auth}</authentication><encryption>{enc}</encryption><useOneX>false</useOneX></authEncryption>{shared}</security></MSM></WLANProfile>",
        name = escape(n.name),
        hidden = n.hidden,
        mode = if n.auto { "auto" } else { "manual" },
    ))
}

/// What phones read from a Wi-Fi QR code.
pub fn qr_text(ssid: &str, key: Option<&str>, wep: bool, hidden: bool) -> String {
    let esc = |s: &str| {
        let mut o = String::new();
        for c in s.chars() {
            if matches!(c, '\\' | ';' | ',' | '"' | ':') {
                o.push('\\');
            }
            o.push(c);
        }
        o
    };
    let hid = if hidden { "H:true;" } else { "" };
    match key {
        Some(k) => format!("WIFI:T:{};S:{};P:{};{hid};", if wep { "WEP" } else { "WPA" }, esc(ssid), esc(k)),
        None => format!("WIFI:T:nopass;S:{};{hid};", esc(ssid)),
    }
}

/// 2.4, 5 or 6 GHz, and the channel, from the frequency in kHz.
pub fn channel(khz: u32) -> (u8, u32) {
    use super::hub::{GHZ_2, GHZ_5, GHZ_6};
    let m = khz / 1000;
    match m {
        2484 => (GHZ_2, 14),
        2401..=2483 => (GHZ_2, (m - 2407) / 5),
        5925..=7125 => (GHZ_6, (m - 5950) / 5),
        4900..=5924 => (GHZ_5, (m - 5000) / 5),
        _ => (0, 0),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn profiles_survive_odd_names() {
        let name = "Café <5G> & \"Co\"";
        let n = New { name, ssid: name.as_bytes(), sec: Sec::Wpa2, cipher: "AES", key: "a<b>&'\"12", auto: true, hidden: false };
        let x = profile(&n).unwrap();
        assert_eq!(tag(&x, "name").unwrap(), name);
        assert_eq!(ssids(&x), [name.as_bytes()]);
        assert_eq!(key(&x).unwrap(), "a<b>&'\"12");
        assert!(is_auto(&x) && !is_auto(&with_auto(&x, false)) && is_auto(&with_auto(&with_auto(&x, false), true)));
        assert_eq!(key(&x.replace("<protected>false", "<protected>true")), None);
        assert!(profile(&New { sec: Sec::Work, ..n }).is_none());
        let open = profile(&New { name: "a", ssid: b"\xff\x01", sec: Sec::Open, cipher: "AES", key: "", auto: false, hidden: true }).unwrap();
        assert!(!open.contains("sharedKey") && open.contains("<nonBroadcast>true") && !is_auto(&open));
        assert_eq!(ssids(&open), [b"\xff\x01"]);
    }

    #[test]
    fn qr_and_channels() {
        assert_eq!(qr_text("My;Net", Some("p:a\\ss"), false, false), "WIFI:T:WPA;S:My\\;Net;P:p\\:a\\\\ss;;");
        assert_eq!(qr_text("Cafe", None, false, false), "WIFI:T:nopass;S:Cafe;;");
        assert_eq!(channel(2_412_000), (1, 1));
        assert_eq!(channel(2_484_000), (1, 14));
        assert_eq!(channel(5_180_000), (2, 36));
        assert_eq!(channel(5_885_000), (2, 177));
        assert_eq!(channel(5_955_000), (4, 1));
        assert_eq!(channel(0), (0, 0));
    }

    #[test]
    fn passwords() {
        assert!(Sec::Wpa2.key_ok("12345678") && !Sec::Wpa2.key_ok("1234567") && !Sec::Wpa2.key_ok("пароль12"));
        assert!(Sec::Wpa2.key_ok(&"a".repeat(64)) && !Sec::Wpa2.key_ok(&"z".repeat(64)));
        assert!(Sec::Wep.key_ok("abcde") && Sec::Wep.key_ok("0123456789") && !Sec::Wep.key_ok("abcdef"));
    }
}
