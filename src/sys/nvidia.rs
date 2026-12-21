//! Extra NVIDIA sensors through NVML (temperature, power, clock, fan).
//! Load and VRAM come from Windows itself, so this is optional: if the
//! driver's nvml.dll is missing, everything still works.

use nvml_wrapper::Nvml;
use nvml_wrapper::enum_wrappers::device::{Clock, TemperatureSensor};

#[derive(Clone, Debug, Default)]
pub struct NvSensors {
    pub name: String,
    pub temp_c: Option<u32>,
    pub power_w: Option<f32>,
    pub clock_mhz: Option<u32>,
    pub fan_pct: Option<u32>,
    pub usage: Option<u32>,
}

pub struct Nvidia {
    nvml: Option<Nvml>,
}

impl Nvidia {
    pub fn new() -> Self {
        Self { nvml: Nvml::init().ok() }
    }

    pub fn read(&self) -> Vec<NvSensors> {
        let Some(nvml) = &self.nvml else { return Vec::new() };
        let n = nvml.device_count().unwrap_or(0);
        (0..n)
            .filter_map(|i| nvml.device_by_index(i).ok())
            .map(|d| NvSensors {
                name: d.name().unwrap_or_default(),
                temp_c: d.temperature(TemperatureSensor::Gpu).ok(),
                power_w: d.power_usage().ok().map(|mw| mw as f32 / 1000.0),
                clock_mhz: d.clock_info(Clock::Graphics).ok(),
                fan_pct: d.fan_speed(0).ok(),
                usage: d.utilization_rates().ok().map(|u| u.gpu),
            })
            .collect()
    }
}
