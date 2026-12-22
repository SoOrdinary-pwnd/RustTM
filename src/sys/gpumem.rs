//! Graphics memory in use, per card and per process: the same counters Task Manager reads.
//! (What DXGI reports is only what *this* process uses.)

use std::collections::HashMap;

use windows::Win32::Graphics::Dxgi::{CreateDXGIFactory1, IDXGIFactory1};
use windows::Win32::System::Performance::{
    PDH_FMT_COUNTERVALUE_ITEM_W, PDH_FMT_LARGE, PDH_HCOUNTER, PDH_HQUERY, PDH_MORE_DATA, PdhAddEnglishCounterW,
    PdhCloseQuery, PdhCollectQueryData, PdhGetFormattedCounterArrayW, PdhOpenQueryW,
};
use windows::core::{PCWSTR, w};

/// One adapter as Windows numbers it: (name, LUID high, LUID low).
type Adapter = (String, u32, u32);

pub struct GpuMem {
    query: PDH_HQUERY,
    cards: Option<PDH_HCOUNTER>,
    procs: Option<PDH_HCOUNTER>,
    adapters: Vec<Adapter>,
    /// The cards `adapters` was read for.
    known: Vec<String>,
    /// Aligned for the structs Windows writes into it.
    buf: Vec<u64>,
}

impl GpuMem {
    /// `per_process`: also count each process (only the main window shows that).
    pub fn new(per_process: bool) -> Option<Self> {
        unsafe {
            let mut query = PDH_HQUERY::default();
            if PdhOpenQueryW(PCWSTR::null(), 0, &mut query) != 0 {
                return None;
            }
            let add = |path: PCWSTR| {
                let mut c = PDH_HCOUNTER::default();
                (PdhAddEnglishCounterW(query, path, 0, &mut c) == 0).then_some(c)
            };
            let cards = add(w!("\\GPU Adapter Memory(*)\\Dedicated Usage"));
            let procs = if per_process { add(w!("\\GPU Process Memory(*)\\Dedicated Usage")) } else { None };
            Some(Self { query, cards, procs, adapters: Vec::new(), known: Vec::new(), buf: Vec::new() })
        }
    }

    /// Bytes in use on each of `cards` (their names, in Windows' order) and by each process.
    pub fn read(&mut self, cards: &[String]) -> (Vec<Option<u64>>, HashMap<u32, u64>) {
        if self.known != cards {
            self.known = cards.to_vec();
            self.adapters = adapters();
        }
        let mut per_card: HashMap<(u32, u32), u64> = HashMap::new();
        let mut per_pid: HashMap<u32, u64> = HashMap::new();
        if unsafe { PdhCollectQueryData(self.query) } == 0 {
            if let Some(c) = self.cards {
                self.values(c, |name, v| {
                    if let Some(l) = luid(name) {
                        *per_card.entry(l).or_default() += v;
                    }
                });
            }
            if let Some(c) = self.procs {
                self.values(c, |name, v| {
                    if let Some(pid) = name.strip_prefix("pid_").and_then(|n| n.split('_').next()).and_then(|n| n.parse().ok()) {
                        *per_pid.entry(pid).or_default() += v;
                    }
                });
            }
        }
        (assign(cards, &self.adapters, &per_card), per_pid)
    }

    fn values(&mut self, c: PDH_HCOUNTER, mut f: impl FnMut(&str, u64)) {
        // Processes come and go between asking for the size and reading: try again then.
        for _ in 0..3 {
            let (mut bytes, mut n) = ((self.buf.len() * 8) as u32, 0u32);
            let items = self.buf.as_mut_ptr().cast::<PDH_FMT_COUNTERVALUE_ITEM_W>();
            let r = unsafe { PdhGetFormattedCounterArrayW(c, PDH_FMT_LARGE, &mut bytes, &mut n, (bytes > 0).then_some(items)) };
            if r == PDH_MORE_DATA {
                self.buf.resize(bytes as usize / 8 + 512, 0);
                continue;
            }
            if r == 0 && !self.buf.is_empty() {
                for i in 0..n as usize {
                    let it = unsafe { &*items.add(i) };
                    if it.szName.is_null() || it.FmtValue.CStatus > 1 {
                        continue;
                    }
                    let name = unsafe { it.szName.to_string() }.unwrap_or_default().to_ascii_lowercase();
                    f(&name, unsafe { it.FmtValue.Anonymous.largeValue }.max(0) as u64);
                }
            }
            return;
        }
    }
}

impl Drop for GpuMem {
    fn drop(&mut self) {
        unsafe {
            PdhCloseQuery(self.query);
        }
    }
}

/// "…luid_0x00000000_0x0000E3B5_phys_0" → (0, 0xE3B5).
fn luid(name: &str) -> Option<(u32, u32)> {
    let mut p = name.split_once("luid_0x")?.1.split('_');
    let hi = u32::from_str_radix(p.next()?, 16).ok()?;
    let lo = u32::from_str_radix(p.next()?.strip_prefix("0x")?, 16).ok()?;
    Some((hi, lo))
}

fn adapters() -> Vec<Adapter> {
    let mut v = Vec::new();
    unsafe {
        let Ok(f) = CreateDXGIFactory1::<IDXGIFactory1>() else { return v };
        let mut i = 0;
        while let Ok(a) = f.EnumAdapters1(i) {
            i += 1;
            if let Ok(d) = a.GetDesc1() {
                let end = d.Description.iter().position(|&c| c == 0).unwrap_or(d.Description.len());
                v.push((String::from_utf16_lossy(&d.Description[..end]), d.AdapterLuid.HighPart as u32, d.AdapterLuid.LowPart));
            }
        }
    }
    v
}

/// Which counter belongs to which card. Virtual displays can list the same card twice: the one
/// in use counts. Two real cards of one model keep Windows' order.
fn assign(cards: &[String], adapters: &[Adapter], used: &HashMap<(u32, u32), u64>) -> Vec<Option<u64>> {
    cards
        .iter()
        .enumerate()
        .map(|(i, name)| {
            let mut same = adapters.iter().filter(|a| a.0 == *name).map(|a| used.get(&(a.1, a.2)).copied());
            if cards.iter().filter(|c| *c == name).count() == 1 {
                same.flatten().max()
            } else {
                same.nth(cards[..i].iter().filter(|c| *c == name).count()).flatten()
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cards_get_their_own_number() {
        assert_eq!(luid("pid_12_luid_0x00000001_0x0000e3b5_phys_0"), Some((1, 0xe3b5)));
        assert_eq!(luid("_total"), None);
        let s = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        let a = |n: &str, l| (n.to_string(), 0u32, l);
        let used = HashMap::from([((0, 1), 100), ((0, 2), 0), ((0, 3), 7)]);
        // The second "A" is a virtual display's copy.
        assert_eq!(assign(&s(&["A", "B"]), &[a("A", 2), a("B", 3), a("A", 1)], &used), [Some(100), Some(7)]);
        assert_eq!(assign(&s(&["A", "A", "C"]), &[a("A", 1), a("A", 3)], &used), [Some(100), Some(7), None]);
    }
}
