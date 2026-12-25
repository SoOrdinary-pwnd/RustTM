//! How fast data moves over the network, and how long an answer from the internet takes.
//! Measured only while something shows it: the thread ends a few seconds after the last look.

use std::ffi::c_void;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use windows::Win32::NetworkManagement::IpHelper::{ICMP_ECHO_REPLY, IcmpCloseHandle, IcmpCreateFile, IcmpSendEcho};

/// Cloudflare's public address: close to nearly everyone, and it answers pings.
const PING: [u8; 4] = [1, 1, 1, 1];

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Traffic {
    /// Bytes per second.
    pub down: f64,
    pub up: f64,
    /// Milliseconds; `None` = no answer.
    pub ping: Option<u32>,
}

struct State {
    now: Traffic,
    looked: Option<Instant>,
    running: bool,
}

static STATE: Mutex<State> = Mutex::new(State { now: Traffic { down: 0.0, up: 0.0, ping: None }, looked: None, running: false });

/// The latest numbers; keeps the measuring going.
pub fn look() -> Traffic {
    let Ok(mut s) = STATE.lock() else { return Traffic::default() };
    s.looked = Some(Instant::now());
    if !s.running {
        s.running = std::thread::Builder::new().name("rusttm-traffic".into()).spawn(run).is_ok();
    }
    s.now
}

fn run() {
    let icmp = unsafe { IcmpCreateFile() }.ok();
    let mut last = (super::link::totals(), Instant::now());
    let mut ping = None;
    let mut n = 0u32;
    loop {
        if n.is_multiple_of(2) {
            ping = icmp.and_then(echo);
        }
        n += 1;
        std::thread::sleep(Duration::from_secs(1).saturating_sub(last.1.elapsed()));
        let new = (super::link::totals(), Instant::now());
        let dt = (new.1 - last.1).as_secs_f64().max(0.05);
        // An adapter that goes takes its count with it.
        let per = |a: u64, b: u64| b.saturating_sub(a) as f64 / dt;
        let (down, up) = (per(last.0.0, new.0.0), per(last.0.1, new.0.1));
        last = new;
        let Ok(mut s) = STATE.lock() else { break };
        s.now = Traffic { down, up, ping };
        if s.looked.is_none_or(|t| t.elapsed() > Duration::from_secs(5)) {
            (s.running, s.now) = (false, Traffic::default());
            break;
        }
    }
    if let Some(h) = icmp {
        unsafe {
            let _ = IcmpCloseHandle(h);
        }
    }
}

fn echo(h: windows::Win32::Foundation::HANDLE) -> Option<u32> {
    let ask = [0u8; 32];
    let mut reply = [0u64; 32];
    let n = unsafe { IcmpSendEcho(h, u32::from_ne_bytes(PING), ask.as_ptr() as *const c_void, ask.len() as u16, None, reply.as_mut_ptr().cast(), 256, 900) };
    let r = unsafe { &*(reply.as_ptr() as *const ICMP_ECHO_REPLY) };
    // 0 = the answer came from where it should.
    (n > 0 && r.Status == 0).then_some(r.RoundTripTime.max(1))
}

/// "940 Kb/s", "12.4 Mb/s", "1.2 Gb/s" (bits, like internet plans and speed tests).
pub fn speed(bytes: f64) -> String {
    let k = bytes * 8.0 / 1000.0;
    match k {
        k if k < 999.5 => format!("{k:.0} Kb/s"),
        k if k < 99_950.0 => format!("{:.1} Mb/s", k / 1000.0),
        k if k < 999_500.0 => format!("{:.0} Mb/s", k / 1000.0),
        k => format!("{:.1} Gb/s", k / 1_000_000.0),
    }
}

#[cfg(test)]
pub fn selftest() {
    look();
    std::thread::sleep(Duration::from_millis(3500));
    println!("traffic: {:?}", look());
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn speeds_read_well() {
        for (b, t) in [(0.0, "0 Kb/s"), (117_500.0, "940 Kb/s"), (124_990.0, "1.0 Mb/s"), (1_550_000.0, "12.4 Mb/s"), (31_250_000.0, "250 Mb/s"), (150_000_000.0, "1.2 Gb/s")] {
            assert_eq!(speed(b), t);
        }
    }
}
