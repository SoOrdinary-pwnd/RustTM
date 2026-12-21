//! Tiny HTTPS helper for the companion (lyrics + weather). Uses Windows' own TLS (schannel)
//! and certificate store, short timeouts, and never panics on network errors.

use std::sync::OnceLock;
use std::time::Duration;

use ureq::Agent;
use ureq::tls::{RootCerts, TlsConfig, TlsProvider};

pub const USER_AGENT: &str = "RustTM/0.3 (https://github.com/)";

fn agent() -> &'static Agent {
    static A: OnceLock<Agent> = OnceLock::new();
    A.get_or_init(|| {
        let tls = TlsConfig::builder().provider(TlsProvider::NativeTls).root_certs(RootCerts::PlatformVerifier).build();
        Agent::config_builder()
            .tls_config(tls)
            .timeout_global(Some(Duration::from_secs(8)))
            .user_agent(USER_AGENT)
            .http_status_as_error(false)
            .build()
            .into()
    })
}

pub enum Got {
    Json(serde_json::Value),
    NotFound,
    Failed,
}

/// GET a JSON document. 404 → `NotFound`; any other problem → `Failed`.
pub fn get_json(url: &str) -> Got {
    let Ok(mut resp) = agent().get(url).call() else { return Got::Failed };
    let status = resp.status().as_u16();
    if status == 404 {
        return Got::NotFound;
    }
    if !(200..300).contains(&status) {
        return Got::Failed;
    }
    match resp.body_mut().with_config().limit(4 * 1024 * 1024).read_json::<serde_json::Value>() {
        Ok(v) => Got::Json(v),
        Err(_) => Got::Failed,
    }
}

/// Percent-encode a query value.
pub fn enc(s: &str) -> String {
    let mut out = String::with_capacity(s.len() * 3);
    for b in s.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => out.push(b as char),
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}
