//! Frame pacing for the island and mini monitor.
//!
//! Frames are only drawn while something moves (and once a second for the clock / stats).
//! While animating, frames follow the display's real refresh rate: we read the vblank phase
//! and period from DWM (`DwmGetCompositionTimingInfo`), fall back to the island monitor's
//! mode (`EnumDisplaySettingsW`), and wake up just after each vblank with a high-resolution
//! waitable timer (`CREATE_WAITABLE_TIMER_HIGH_RESOLUTION`, ≈0.5 ms accuracy — the old
//! `SetTimer` only had 15.6 ms steps, i.e. ~64 Hz). Each frame is drawn for the time it will
//! be on screen (the next vblank), so motion is evenly spaced.

use std::time::{Duration, Instant};

use windows::Win32::Foundation::{CloseHandle, HANDLE};
use windows::Win32::Graphics::Dwm::{DWM_TIMING_INFO, DwmGetCompositionTimingInfo};
use windows::Win32::Graphics::Gdi::{DEVMODEW, ENUM_CURRENT_SETTINGS, EnumDisplaySettingsW, GetMonitorInfoW, HMONITOR, MONITORINFOEXW};
use windows::Win32::System::Threading::{
    CREATE_WAITABLE_TIMER_HIGH_RESOLUTION, CreateWaitableTimerExW, SetWaitableTimer, TIMER_ALL_ACCESS,
};
use windows::core::PCWSTR;

#[link(name = "kernel32")]
unsafe extern "system" {
    fn QueryPerformanceCounter(count: *mut i64) -> i32;
    fn QueryPerformanceFrequency(freq: *mut i64) -> i32;
}

#[link(name = "winmm")]
unsafe extern "system" {
    fn timeBeginPeriod(ms: u32) -> u32;
    fn timeEndPeriod(ms: u32) -> u32;
}

pub struct Pacer {
    timer: HANDLE,
    high_res: bool,
    /// Coarse fallback timer in use: 1 ms system timer resolution requested.
    period_raised: bool,
    /// Refresh period of the island's monitor.
    pub period: Duration,
    /// A recent vblank, if DWM's clock matches that monitor.
    phase: Option<Instant>,
    checked: Option<Instant>,
    monitor_hz: f64,
    qpc_freq: i64,
}

impl Pacer {
    pub fn new() -> Self {
        let (timer, high_res) = unsafe {
            match CreateWaitableTimerExW(None, PCWSTR::null(), CREATE_WAITABLE_TIMER_HIGH_RESOLUTION, TIMER_ALL_ACCESS.0) {
                Ok(h) => (h, true),
                // Older Windows: plain waitable timer (+ 1 ms timer resolution while animating).
                Err(_) => (CreateWaitableTimerExW(None, PCWSTR::null(), 0, TIMER_ALL_ACCESS.0).unwrap_or_default(), false),
            }
        };
        let mut f = 0i64;
        unsafe { QueryPerformanceFrequency(&mut f) };
        Pacer {
            timer,
            high_res,
            period_raised: false,
            period: Duration::from_micros(16_667),
            phase: None,
            checked: None,
            monitor_hz: 60.0,
            qpc_freq: f.max(1),
        }
    }

    pub fn handle(&self) -> HANDLE {
        self.timer
    }

    /// Refresh rate of `mon` (Hz), from its current display mode.
    pub fn monitor_hz(mon: HMONITOR) -> f64 {
        unsafe {
            let mut mi = MONITORINFOEXW::default();
            mi.monitorInfo.cbSize = std::mem::size_of::<MONITORINFOEXW>() as u32;
            if !GetMonitorInfoW(mon, &mut mi.monitorInfo).as_bool() {
                return 60.0;
            }
            let mut dm = DEVMODEW { dmSize: std::mem::size_of::<DEVMODEW>() as u16, ..Default::default() };
            if EnumDisplaySettingsW(PCWSTR(mi.szDevice.as_ptr()), ENUM_CURRENT_SETTINGS, &mut dm).as_bool()
                && dm.dmDisplayFrequency > 1
            {
                dm.dmDisplayFrequency as f64
            } else {
                60.0
            }
        }
    }

    /// The island moved to `mon` (or the display mode changed).
    pub fn set_monitor(&mut self, mon: HMONITOR) {
        self.monitor_hz = Self::monitor_hz(mon).clamp(24.0, 500.0);
        self.period = Duration::from_secs_f64(1.0 / self.monitor_hz);
        self.checked = None;
        self.phase = None;
    }

    /// Re-read DWM's vblank clock (every half second while animating).
    fn sync(&mut self) {
        let now = Instant::now();
        if self.checked.is_some_and(|c| now.duration_since(c) < Duration::from_millis(500)) {
            return;
        }
        self.checked = Some(now);
        let mut ti = DWM_TIMING_INFO { cbSize: std::mem::size_of::<DWM_TIMING_INFO>() as u32, ..Default::default() };
        let mut qpc_now = 0i64;
        let ok = unsafe { DwmGetCompositionTimingInfo(Default::default(), &mut ti).is_ok() && QueryPerformanceCounter(&mut qpc_now) != 0 };
        if !ok || ti.qpcRefreshPeriod == 0 || ti.qpcVBlank == 0 {
            self.phase = None;
            return;
        }
        let dwm_period = ti.qpcRefreshPeriod as f64 / self.qpc_freq as f64;
        // DWM's clock is the main display's. Use its phase only if it runs at our monitor's rate.
        if ((1.0 / dwm_period) - self.monitor_hz).abs() / self.monitor_hz > 0.03 {
            self.phase = None;
            return;
        }
        self.period = Duration::from_secs_f64(dwm_period);
        let ago = (qpc_now - ti.qpcVBlank as i64) as f64 / self.qpc_freq as f64;
        if (0.0..1.0).contains(&ago) {
            self.phase = now.checked_sub(Duration::from_secs_f64(ago));
        } else if (-1.0..0.0).contains(&ago) {
            self.phase = Some(now + Duration::from_secs_f64(-ago));
        } else {
            self.phase = None;
        }
    }

    /// The next vblank strictly after `after` (estimated when DWM's clock isn't usable).
    pub fn next_vblank(&mut self, after: Instant) -> Instant {
        self.sync();
        let p = self.period.as_secs_f64().max(1e-3);
        match self.phase {
            Some(ph) => {
                let d = if after >= ph { after.duration_since(ph).as_secs_f64() } else { -ph.duration_since(after).as_secs_f64() };
                let k = (d / p).floor() + 1.0;
                if k >= 0.0 { ph + Duration::from_secs_f64(k * p) } else { ph - Duration::from_secs_f64(-k * p) }
            }
            None => after + self.period,
        }
    }

    /// Wake the message loop at `at` (or right away if that's past).
    pub fn arm(&mut self, at: Instant) {
        let d = at.saturating_duration_since(Instant::now());
        // relative due time, 100 ns units (negative = relative)
        let due = -((d.as_nanos() / 100).max(1) as i64);
        unsafe {
            let _ = SetWaitableTimer(self.timer, &due, 0, None, None, false);
        }
        let short = d < Duration::from_millis(40);
        if !self.high_res && short != self.period_raised {
            unsafe {
                if short {
                    timeBeginPeriod(1);
                } else {
                    timeEndPeriod(1);
                }
            }
            self.period_raised = short;
        }
    }
}

impl Drop for Pacer {
    fn drop(&mut self) {
        unsafe {
            if self.period_raised {
                timeEndPeriod(1);
            }
            let _ = CloseHandle(self.timer);
        }
    }
}
