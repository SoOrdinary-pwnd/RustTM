//! Now playing (Spotify first) through Windows' media controls
//! (`GlobalSystemMediaTransportControlsSessionManager`, the same source as the volume flyout).
//! Polled once a second on its own thread; the UI never waits for it.

use std::sync::Arc;
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender};
use std::time::{Duration, Instant};

use windows::Media::Control::{
    GlobalSystemMediaTransportControlsSession as Session, GlobalSystemMediaTransportControlsSessionManager as Manager,
    GlobalSystemMediaTransportControlsSessionMediaProperties as Props,
    GlobalSystemMediaTransportControlsSessionPlaybackStatus as Status,
};
use windows::Storage::Streams::DataReader;
use windows::Win32::System::WinRT::{RO_INIT_MULTITHREADED, RoInitialize};

use super::lyrics::LyricsReq;
use super::state::{Art, Shared, Track, is_ad, track_key};

#[derive(Clone, Copy, Debug)]
pub enum MediaCmd {
    PlayPause,
    Next,
    Prev,
}

pub fn spawn(shared: Arc<Shared>, notify: impl Fn() + Send + 'static, lyrics: Sender<LyricsReq>) -> Sender<MediaCmd> {
    let (tx, rx) = std::sync::mpsc::channel();
    let _ = std::thread::Builder::new()
        .name("companion-media".into())
        .spawn(move || run(shared, notify, lyrics, rx));
    tx
}

/// 100 ns ticks since 1601-01-01 (FILETIME / WinRT DateTime) for "now".
fn now_ticks() -> i64 {
    const EPOCH_DIFF_SECS: i64 = 11_644_473_600;
    let d = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default();
    (d.as_secs() as i64 + EPOCH_DIFF_SECS) * 10_000_000 + d.subsec_nanos() as i64 / 100
}

fn pick_session(mgr: &Manager) -> Option<Session> {
    // Prefer Spotify even when another app (a browser tab…) is the "current" session.
    if let Ok(list) = mgr.GetSessions() {
        let n = list.Size().unwrap_or(0);
        let mut first_playing = None;
        for i in 0..n {
            let Ok(s) = list.GetAt(i) else { continue };
            let id = s.SourceAppUserModelId().map(|h| h.to_string()).unwrap_or_default();
            if id.to_lowercase().contains("spotify") {
                return Some(s);
            }
            if first_playing.is_none()
                && s.GetPlaybackInfo().and_then(|p| p.PlaybackStatus()).is_ok_and(|st| st == Status::Playing)
            {
                first_playing = Some(s);
            }
        }
        if first_playing.is_some() {
            return first_playing;
        }
    }
    mgr.GetCurrentSession().ok()
}

fn read_art(props: &Props) -> Option<Arc<Art>> {
    let stream = props.Thumbnail().ok()?.OpenReadAsync().ok()?.join().ok()?;
    let size = stream.Size().ok()?;
    if size == 0 || size > 16 * 1024 * 1024 {
        return None;
    }
    let reader = DataReader::CreateDataReader(&stream).ok()?;
    let got = reader.LoadAsync(size as u32).ok()?.join().ok()?;
    let mut buf = vec![0u8; got as usize];
    reader.ReadBytes(&mut buf).ok()?;
    let img = image::load_from_memory(&buf).ok()?.to_rgba8();
    // Centre square (some apps send 16:9 thumbnails), then scale to 128 px.
    let (w, h) = img.dimensions();
    let side = w.min(h);
    let sq = image::imageops::crop_imm(&img, (w - side) / 2, (h - side) / 2, side, side).to_image();
    const N: u32 = 128;
    let small = if side > N { image::imageops::resize(&sq, N, N, image::imageops::FilterType::Triangle) } else { sq };
    let (w, h) = small.dimensions();
    Some(Arc::new(Art { w: w as usize, h: h as usize, rgba: small.into_raw() }))
}

struct Polled {
    title: String,
    artist: String,
    album: String,
    playing: bool,
    pos: f64,
    duration: f64,
    rate: f64,
}

fn poll(session: &Session) -> Option<(Polled, Props)> {
    let props = session.TryGetMediaPropertiesAsync().ok()?.join().ok()?;
    let title = props.Title().map(|h| h.to_string()).unwrap_or_default();
    if title.trim().is_empty() {
        return None;
    }
    let artist = props.Artist().map(|h| h.to_string()).unwrap_or_default();
    let album = props.AlbumTitle().map(|h| h.to_string()).unwrap_or_default();
    let info = session.GetPlaybackInfo().ok();
    let playing = info.as_ref().and_then(|p| p.PlaybackStatus().ok()).is_some_and(|s| s == Status::Playing);
    let rate = info
        .as_ref()
        .and_then(|p| p.PlaybackRate().ok())
        .and_then(|r| r.Value().ok())
        .filter(|r| r.is_finite() && *r > 0.0)
        .unwrap_or(1.0);
    let (mut pos, mut duration) = (0.0, 0.0);
    if let Ok(tl) = session.GetTimelineProperties() {
        let start = tl.StartTime().map(|t| t.Duration).unwrap_or(0);
        let end = tl.EndTime().map(|t| t.Duration).unwrap_or(0);
        duration = ((end - start) as f64 / 1e7).max(0.0);
        pos = (tl.Position().map(|t| t.Duration).unwrap_or(0) - start) as f64 / 1e7;
        // The position is only updated on play/pause/seek: extrapolate from when it was set.
        if playing && let Ok(upd) = tl.LastUpdatedTime() {
            let age = (now_ticks() - upd.UniversalTime) as f64 / 1e7;
            if upd.UniversalTime > 0 && (0.0..6.0 * 3600.0).contains(&age) {
                pos += age * rate;
            }
        }
        if duration > 0.0 {
            pos = pos.clamp(0.0, duration);
        }
    }
    Some((Polled { title, artist, album, playing, pos: pos.max(0.0), duration, rate }, props))
}

fn run(shared: Arc<Shared>, notify: impl Fn(), lyrics: Sender<LyricsReq>, rx: Receiver<MediaCmd>) {
    unsafe {
        let _ = RoInitialize(RO_INIT_MULTITHREADED);
    }
    let mgr = loop {
        match Manager::RequestAsync().and_then(|op| op.join()) {
            Ok(m) => break m,
            Err(_) => match rx.recv_timeout(Duration::from_secs(15)) {
                Err(RecvTimeoutError::Disconnected) => return,
                _ => continue,
            },
        }
    };
    let mut art_for: u64 = 0;
    let mut lyrics_for: u64 = 0;
    let mut lyrics_sent: u64 = 0;
    let mut art: Option<Arc<Art>> = None;
    let mut art_tries = 0;
    let mut wait = Duration::from_millis(0);
    loop {
        match rx.recv_timeout(wait) {
            Ok(cmd) => {
                if let Some(s) = pick_session(&mgr) {
                    let op = match cmd {
                        MediaCmd::PlayPause => s.TryTogglePlayPauseAsync(),
                        MediaCmd::Next => s.TrySkipNextAsync(),
                        MediaCmd::Prev => s.TrySkipPreviousAsync(),
                    };
                    if let Ok(op) = op {
                        let _ = op.join();
                    }
                }
                // Let the player update its state, then poll right away.
                std::thread::sleep(Duration::from_millis(250));
            }
            Err(RecvTimeoutError::Disconnected) => return,
            Err(RecvTimeoutError::Timeout) => {}
        }
        wait = Duration::from_secs(1);

        let polled = pick_session(&mgr).and_then(|s| poll(&s));
        let Some((p, props)) = polled else {
            let changed = shared.media.lock().map(|mut m| m.take().is_some()).unwrap_or(false);
            if changed {
                notify();
            }
            continue;
        };
        let key = track_key(&p.title, &p.artist, &p.album);
        let ad = is_ad(&p.title, &p.artist, &p.album);
        if key != lyrics_for {
            lyrics_for = key;
            art_tries = 0;
            art = None;
        }
        if key != lyrics_sent && !ad {
            // Ads never have lyrics: no lookup (the island just says "No lyrics found").
            lyrics_sent = key;
            let _ = lyrics.send(LyricsReq {
                key,
                title: p.title.clone(),
                artist: p.artist.clone(),
                album: p.album.clone(),
                duration: p.duration,
            });
        }
        // Spotify sometimes publishes the thumbnail a moment after the title: retry a few times.
        if key != art_for && art_tries < 5 {
            art_tries += 1;
            art = read_art(&props);
            if art.is_some() {
                art_for = key;
            }
        }
        let new = Track {
            title: p.title,
            artist: p.artist,
            playing: p.playing,
            pos: p.pos,
            pos_at: Instant::now(),
            duration: p.duration,
            art: art.clone(),
            key,
            rate: p.rate,
            ad,
        };
        let changed = match shared.media.lock() {
            Ok(mut m) => {
                let differs = match m.as_ref() {
                    None => true,
                    Some(old) => {
                        old.key != new.key
                            || old.playing != new.playing
                            || (old.duration - new.duration).abs() > 0.5
                            || (old.rate - new.rate).abs() > 0.01
                            || old.art.is_some() != new.art.is_some()
                            || (old.position() - new.position()).abs() > 1.2
                    }
                };
                if differs {
                    *m = Some(new);
                }
                differs
            }
            Err(_) => false,
        };
        if changed {
            notify();
        }
    }
}
