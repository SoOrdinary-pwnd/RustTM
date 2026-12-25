//! Frames per second of a game, counted the way PresentMon does it: Windows itself logs every
//! picture a program hands over (Event Tracing for Windows), and we only listen to that log.
//! Nothing is loaded into the game or drawn by it.
//!
//! Listening needs administrator permission. The main window usually has it (see
//! `admin_task.rs`) and counts by itself. The companion never does: while a game is in front it
//! asks for a small helper (`rusttm.exe --fps`, started by the same task), which reads from the
//! companion's window which program to count, tells it the result every second, and ends when
//! no game has been played for a while.

use std::collections::VecDeque;
use std::ffi::c_void;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime};

use windows::Win32::Foundation::{ERROR_ALREADY_EXISTS, ERROR_SUCCESS, GetLastError, HANDLE, HWND, LPARAM, WPARAM};
use windows::Win32::System::Diagnostics::Etw::*;
use windows::Win32::System::Threading::CreateMutexW;
use windows::Win32::UI::WindowsAndMessaging::{FindWindowW, GetPropW, PostMessageW, RegisterWindowMessageW, RemovePropW, SetPropW};
use windows::core::{GUID, HSTRING, PCWSTR, PWSTR, w};

use super::companion::WINDOW_CLASS;

pub const FLAG: &str = "--fps";
/// On the companion's window: the process to count (its id).
const WANTED: PCWSTR = w!("RustTM.Fps.Process");
/// The helper goes when nothing was asked for that long.
const IDLE: Duration = Duration::from_secs(20);

const DXGI: GUID = GUID::from_u128(0xca11c036_0102_4a2d_a6ad_f03cfed5d3c9);
const D3D9: GUID = GUID::from_u128(0x783aca0a_790e_4d7f_8451_aa850511c6b9);
const KERNEL: GUID = GUID::from_u128(0x802ec45a_1e99_4b83_9920_87c98277ba9d);

/// Windows' clock runs in 100 ns steps.
const SECOND: i64 = 10_000_000;

#[derive(Default)]
struct Seen {
    /// When pictures were handed over, per swap chain (a game can have a second, small one).
    chains: Vec<(u64, VecDeque<i64>)>,
    /// The same as the graphics kernel saw it: for Vulkan and OpenGL games.
    kernel: VecDeque<i64>,
}

fn push(q: &mut VecDeque<i64>, t: i64) {
    q.push_back(t);
    while q.front().is_some_and(|f| t - f > SECOND) {
        q.pop_front();
    }
}

/// Pictures per second, from their times during the last second. `None` = none lately.
fn rate(q: &VecDeque<i64>, now: i64) -> Option<f32> {
    let (first, last) = (*q.front()?, *q.back()?);
    // The log arrives about a second late.
    if now - last > 3 * SECOND || q.len() < 3 || last <= first {
        return None;
    }
    Some((q.len() - 1) as f32 * SECOND as f32 / (last - first) as f32)
}

impl Seen {
    fn rate(&self, now: i64) -> Option<f32> {
        let best = self.chains.iter().filter_map(|c| rate(&c.1, now)).reduce(f32::max);
        best.or_else(|| rate(&self.kernel, now))
    }
}

#[derive(Default)]
struct Shared {
    pid: AtomicU32,
    seen: Mutex<Seen>,
}

pub struct Counter {
    name: HSTRING,
    trace: PROCESSTRACE_HANDLE,
    shared: Arc<Shared>,
    thread: Option<std::thread::JoinHandle<()>>,
}

/// What Windows wants to know about a session, with room for its name behind it.
#[repr(C)]
struct Props {
    p: EVENT_TRACE_PROPERTIES,
    name: [u16; 128],
}

impl Props {
    fn new() -> Self {
        let mut s = Self { p: EVENT_TRACE_PROPERTIES::default(), name: [0; 128] };
        s.p.Wnode.BufferSize = std::mem::size_of::<Self>() as u32;
        s.p.Wnode.Flags = WNODE_FLAG_TRACED_GUID;
        // Exact times.
        s.p.Wnode.ClientContext = 1;
        s.p.BufferSize = 64;
        s.p.MinimumBuffers = 4;
        s.p.MaximumBuffers = 32;
        s.p.LogFileMode = EVENT_TRACE_REAL_TIME_MODE;
        s.p.FlushTimer = 1;
        s.p.LoggerNameOffset = std::mem::offset_of!(Self, name) as u32;
        s
    }
}

fn stop(name: &HSTRING) {
    let mut p = Props::new();
    unsafe {
        let _ = ControlTraceW(CONTROLTRACE_HANDLE::default(), name, (&raw mut p).cast(), EVENT_TRACE_CONTROL_STOP);
    }
}

/// Have the session log these events of one provider.
fn enable(session: CONTROLTRACE_HANDLE, provider: &GUID, keywords: u64, ids: &[u16]) -> bool {
    // EVENT_FILTER_EVENT_ID: "only these", a spare byte, how many, and the numbers.
    let mut only: Vec<u16> = vec![1, ids.len() as u16];
    only.extend(ids);
    let mut filter = EVENT_FILTER_DESCRIPTOR { Ptr: only.as_ptr() as u64, Size: (only.len() * 2) as u32, Type: EVENT_FILTER_TYPE_EVENT_ID };
    let params = ENABLE_TRACE_PARAMETERS { Version: ENABLE_TRACE_PARAMETERS_VERSION_2, EnableFilterDesc: &mut filter, FilterDescCount: 1, ..Default::default() };
    let on = EVENT_CONTROL_CODE_ENABLE_PROVIDER.0;
    unsafe { EnableTraceEx2(session, provider, on, TRACE_LEVEL_INFORMATION as u8, keywords, 0, 0, Some(&params)) == ERROR_SUCCESS }
}

impl Counter {
    /// `None` without administrator permission. `name` tells our sessions apart.
    pub fn start(name: &str) -> Option<Self> {
        let name = HSTRING::from(name);
        let mut session = CONTROLTRACE_HANDLE::default();
        let mut begin = || {
            let mut p = Props::new();
            unsafe { StartTraceW(&mut session, &name, (&raw mut p).cast()) }
        };
        let mut r = begin();
        if r == ERROR_ALREADY_EXISTS {
            // Left behind by a RustTM that was ended.
            stop(&name);
            r = begin();
        }
        if r != ERROR_SUCCESS {
            return None;
        }
        let a = enable(session, &DXGI, 0x8000_0000_0000_0002, &[42, 55]);
        let b = enable(session, &D3D9, 0x8000_0000_0000_0002, &[1]);
        let c = enable(session, &KERNEL, 0x800_0001, &[184]);
        let shared = Arc::new(Shared::default());
        let mut log = EVENT_TRACE_LOGFILEW { LoggerName: PWSTR(name.as_ptr() as *mut u16), Context: Arc::as_ptr(&shared) as *mut c_void, ..Default::default() };
        log.Anonymous1.ProcessTraceMode = PROCESS_TRACE_MODE_REAL_TIME | PROCESS_TRACE_MODE_EVENT_RECORD;
        log.Anonymous2.EventRecordCallback = Some(on_event);
        let trace = unsafe { OpenTraceW(&mut log) };
        if !(a || b || c) || trace.Value == u64::MAX {
            stop(&name);
            return None;
        }
        let v = trace.Value;
        // Its own hold on what the events are written to.
        let hold = shared.clone();
        let thread = std::thread::Builder::new()
            .name("rusttm-fps".into())
            .spawn(move || {
                unsafe {
                    let _ = ProcessTrace(&[PROCESSTRACE_HANDLE { Value: v }], None, None);
                }
                drop(hold);
            })
            .ok();
        Some(Self { name, trace, shared, thread })
    }

    /// Count the pictures of this process (0 = nobody's).
    pub fn watch(&self, pid: u32) {
        if self.shared.pid.swap(pid, Ordering::AcqRel) != pid
            && let Ok(mut s) = self.shared.seen.lock()
        {
            *s = Seen::default();
        }
    }

    pub fn read(&self) -> Option<f32> {
        // From 1601, like the times in the log.
        let now = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).ok()?.as_nanos() as i64 / 100 + 116_444_736_000_000_000;
        self.shared.seen.lock().ok()?.rate(now)
    }
}

impl Drop for Counter {
    fn drop(&mut self) {
        stop(&self.name);
        unsafe {
            let _ = CloseTrace(self.trace);
        }
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

unsafe extern "system" fn on_event(e: *mut EVENT_RECORD) {
    let Some(e) = (unsafe { e.as_ref() }) else { return };
    let Some(s) = (unsafe { (e.UserContext as *const Shared).as_ref() }) else { return };
    let h = &e.EventHeader;
    if h.ProcessId == 0 || h.ProcessId != s.pid.load(Ordering::Acquire) {
        return;
    }
    let Ok(mut seen) = s.seen.lock() else { return };
    let id = h.EventDescriptor.Id;
    if h.ProviderId == KERNEL {
        if id == 184 {
            push(&mut seen.kernel, h.TimeStamp);
        }
        return;
    }
    if !(h.ProviderId == DXGI && matches!(id, 42 | 55) || h.ProviderId == D3D9 && id == 1) || e.UserData.is_null() || e.UserDataLength < 12 {
        return;
    }
    // Both begin with the swap chain and the flags.
    let (chain, flags) = unsafe { ((e.UserData as *const u64).read_unaligned(), (e.UserData as *const u8).add(8).cast::<u32>().read_unaligned()) };
    // DXGI_PRESENT_TEST: only asks whether the window can be seen.
    if h.ProviderId == DXGI && flags & 1 != 0 {
        return;
    }
    match seen.chains.iter_mut().find(|c| c.0 == chain) {
        Some(c) => push(&mut c.1, h.TimeStamp),
        None => {
            if seen.chains.len() >= 8 {
                seen.chains.remove(0);
            }
            seen.chains.push((chain, VecDeque::from([h.TimeStamp])));
        }
    }
}

// ---------------- the helper and the companion ----------------

/// The helper's message to the companion: frames per second × 10 (0 = none), and whose.
pub fn message_id() -> u32 {
    unsafe { RegisterWindowMessageW(w!("RustTM.Companion.Fps")) }
}

/// Companion: which process the helper should count. 0 = none.
pub fn want(host: HWND, pid: u32) {
    unsafe {
        if pid == 0 {
            let _ = RemovePropW(host, WANTED);
        } else {
            let _ = SetPropW(host, WANTED, Some(HANDLE(pid as usize as *mut c_void)));
        }
    }
}

/// `--fps`: count for the companion until nothing is asked for any more.
pub fn run_cli() -> i32 {
    unsafe {
        // Only one at a time.
        let m = CreateMutexW(None, false, w!("Local\\RustTM.Fps"));
        if m.is_err() || GetLastError() == ERROR_ALREADY_EXISTS {
            return 0;
        }
    }
    let Some(c) = Counter::start("RustTM FPS helper") else { return 1 };
    let msg = message_id();
    let mut last = Instant::now();
    loop {
        std::thread::sleep(Duration::from_secs(1));
        let Ok(host) = (unsafe { FindWindowW(WINDOW_CLASS, PCWSTR::null()) }) else { return 0 };
        let pid = unsafe { GetPropW(host, WANTED) }.0 as usize as u32;
        c.watch(pid);
        if pid != 0 {
            last = Instant::now();
        } else if last.elapsed() > IDLE {
            return 0;
        }
        let f = c.read().map_or(0, |f| (f * 10.0).round() as usize);
        unsafe {
            let _ = PostMessageW(Some(host), msg, WPARAM(f), LPARAM(pid as isize));
        }
    }
}

/// The companion's side: starts the helper when it is needed and keeps its last answer.
pub struct Remote {
    pid: u32,
    answer: Option<(f32, Instant)>,
    /// When the helper last said anything.
    heard: Option<Instant>,
    asked: Option<Instant>,
    tries: u8,
}

impl Remote {
    pub fn new() -> Self {
        Self { pid: 0, answer: None, heard: None, asked: None, tries: 0 }
    }

    /// Every second: the game being played, if any.
    pub fn follow(&mut self, host: HWND, game: Option<u32>) {
        let pid = game.unwrap_or(0);
        if pid != self.pid {
            self.pid = pid;
            self.answer = None;
            want(host, pid);
        }
        if pid == 0 {
            return;
        }
        if self.heard.is_some_and(|t| t.elapsed() < Duration::from_secs(5)) {
            self.tries = 0;
        } else if self.tries < 3 && self.asked.is_none_or(|t| t.elapsed() > Duration::from_secs(30)) {
            // Without the task (administrator permission turned off) there is no number: not
            // worth a question in the middle of a game.
            self.asked = Some(Instant::now());
            self.tries += 1;
            let _ = std::thread::Builder::new().name("companion-fps".into()).spawn(|| super::admin_task::launch_quietly(&[FLAG.to_string()]));
        }
    }

    pub fn told(&mut self, tenths: usize, pid: u32) {
        self.heard = Some(Instant::now());
        if pid == self.pid && pid != 0 {
            self.answer = (tenths > 0).then(|| (tenths.min(100_000) as f32 / 10.0, Instant::now()));
        }
    }

    pub fn fps(&self) -> Option<f32> {
        self.answer.filter(|a| a.1.elapsed() < Duration::from_secs(4)).map(|a| a.0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn frames(from: i64, every: i64, n: i64) -> VecDeque<i64> {
        let mut q = VecDeque::new();
        (0..n).for_each(|i| push(&mut q, from + i * every));
        q
    }

    #[test]
    fn counts_frames() {
        let t = 1000 * SECOND;
        // 144 per second, for three seconds: only the last one counts.
        let q = frames(t, SECOND / 144, 432);
        assert!(q.len() <= 146);
        let now = *q.back().unwrap();
        assert!((rate(&q, now + SECOND).unwrap() - 144.0).abs() < 0.5);
        // Nothing for a while: no number instead of an old one.
        assert_eq!(rate(&q, now + 4 * SECOND), None);
        assert_eq!(rate(&frames(t, SECOND, 1), t), None);
    }

    #[test]
    fn the_games_own_picture_counts() {
        let t = 1000 * SECOND;
        let s = Seen { chains: vec![(1, frames(t, SECOND / 60, 60)), (2, frames(t, SECOND / 240, 240))], kernel: frames(t, SECOND / 500, 500) };
        assert!((s.rate(t + SECOND).unwrap() - 240.0).abs() < 1.0);
        let s = Seen { chains: vec![], kernel: frames(t, SECOND / 90, 90) };
        assert!((s.rate(t + SECOND).unwrap() - 90.0).abs() < 1.0);
    }
}
