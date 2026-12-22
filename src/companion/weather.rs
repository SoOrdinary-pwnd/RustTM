//! Current weather from Open-Meteo (free, no key), refreshed every 15 minutes.
//! Location: the city from the settings (geocoded by Open-Meteo), or — when empty — the
//! approximate location of the internet connection (ipapi.co, then ipwho.is). No weather is
//! shown while neither is known.

use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use super::net::{Got, enc, get_json};
use super::state::{Shared, Weather};

pub enum WeatherCmd {
    /// City setting changed (or refresh now).
    Reload,
}

#[derive(Clone)]
struct Place {
    lat: f64,
    lon: f64,
    name: String,
}

pub fn spawn(shared: Arc<Shared>, city: Arc<Mutex<String>>, notify: impl Fn() + Send + 'static) -> Sender<WeatherCmd> {
    let (tx, rx) = std::sync::mpsc::channel();
    let _ = std::thread::Builder::new()
        .name("companion-weather".into())
        .spawn(move || run(shared, city, notify, rx));
    tx
}

fn f(v: &serde_json::Value, k: &str) -> Option<f64> {
    v.get(k).and_then(|x| x.as_f64())
}

fn geocode(city: &str) -> Option<Place> {
    let url = format!("https://geocoding-api.open-meteo.com/v1/search?name={}&count=1&format=json", enc(city));
    let Got::Json(v) = get_json(&url) else { return None };
    let r = v.get("results")?.get(0)?;
    Some(Place { lat: f(r, "latitude")?, lon: f(r, "longitude")?, name: r.get("name")?.as_str()?.to_string() })
}

fn ip_location() -> Option<Place> {
    for url in ["https://ipapi.co/json/", "https://ipwho.is/"] {
        if let Got::Json(v) = get_json(url)
            && let (Some(lat), Some(lon)) = (f(&v, "latitude"), f(&v, "longitude"))
        {
            let name = v.get("city").and_then(|c| c.as_str()).unwrap_or("").to_string();
            return Some(Place { lat, lon, name });
        }
    }
    None
}

fn forecast(p: &Place) -> Option<Weather> {
    let url = format!(
        "https://api.open-meteo.com/v1/forecast?latitude={:.4}&longitude={:.4}&current=temperature_2m,weather_code,is_day&timezone=auto",
        p.lat, p.lon
    );
    let Got::Json(v) = get_json(&url) else { return None };
    let c = v.get("current")?;
    Some(Weather {
        temp_c: f(c, "temperature_2m")? as f32,
        code: f(c, "weather_code").unwrap_or(0.0) as u8,
        is_day: f(c, "is_day").unwrap_or(1.0) != 0.0,
        city: p.name.clone(),
    })
}

fn run(shared: Arc<Shared>, city: Arc<Mutex<String>>, notify: impl Fn(), rx: Receiver<WeatherCmd>) {
    let mut place: Option<(String, Place)> = None; // (setting it was resolved for, place)
    loop {
        let want = city.lock().map(|c| c.trim().to_string()).unwrap_or_default();
        if place.as_ref().is_none_or(|(w, _)| *w != want) {
            let p = if want.is_empty() { ip_location() } else { geocode(&want) };
            place = p.map(|p| (want.clone(), p));
        }
        let ok = match place.as_ref().map(|(_, p)| forecast(p)) {
            Some(Some(w)) => {
                if let Ok(mut s) = shared.weather.lock() {
                    *s = Some(w);
                }
                notify();
                true
            }
            Some(None) => false,
            // A city that doesn't exist: better nothing than the weather of the one before.
            None => {
                if shared.weather.lock().is_ok_and(|mut s| s.take().is_some()) {
                    notify();
                }
                false
            }
        };
        let wait = if ok { Duration::from_secs(15 * 60) } else { Duration::from_secs(120) };
        match rx.recv_timeout(wait) {
            Ok(WeatherCmd::Reload) => {
                while rx.try_recv().is_ok() {}
            }
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => return,
        }
    }
}
