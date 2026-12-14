//! Now Playing via the Global System Media Transport Controls (whatever Windows
//! shows in its media flyout: Spotify, browsers, Media Player…) plus master volume.
//! All WinRT/COM work happens on one worker thread; the UI reads a snapshot.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use windows::Media::Control::{
    GlobalSystemMediaTransportControlsSessionManager as SessionManager,
    GlobalSystemMediaTransportControlsSessionMediaProperties as MediaProperties,
    GlobalSystemMediaTransportControlsSessionPlaybackStatus as PlaybackStatus,
};
use windows::Storage::Streams::{Buffer, DataReader, InputStreamOptions};
use windows::Win32::Media::Audio::Endpoints::IAudioEndpointVolume;
use windows::Win32::Media::Audio::{IMMDeviceEnumerator, MMDeviceEnumerator, eMultimedia, eRender};
use windows::Win32::System::Com::{CLSCTX_ALL, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    INPUT, INPUT_0, INPUT_KEYBOARD, KEYBD_EVENT_FLAGS, KEYBDINPUT, KEYEVENTF_EXTENDEDKEY, KEYEVENTF_KEYUP, SendInput,
    VIRTUAL_KEY, VK_MEDIA_NEXT_TRACK, VK_MEDIA_PLAY_PAUSE, VK_MEDIA_PREV_TRACK, VK_VOLUME_DOWN, VK_VOLUME_MUTE,
    VK_VOLUME_UP,
};
use windows::core::IUnknown;

#[derive(Clone, Default)]
pub struct MediaState {
    pub has_session: bool,
    pub title: String,
    pub artist: String,
    pub app: String,
    pub playing: bool,
    pub volume: f32,
    pub muted: bool,
    pub art: Option<Arc<egui::ColorImage>>,
    /// Bumped whenever `art` changes so the UI knows to re-upload the texture.
    pub art_id: u64,
}

#[derive(Clone, Copy, Debug)]
pub enum MediaCmd {
    PlayPause,
    Next,
    Prev,
    /// From the in-Eye slider (silent).
    SetVolume(f32),
    /// From the in-Eye speaker button (silent).
    ToggleMute,
    /// From global hotkeys: real volume keys, so Windows shows its volume flyout.
    KeyVolumeUp,
    KeyVolumeDown,
    KeyMute,
    Refresh,
}

pub struct Media {
    tx: Sender<MediaCmd>,
    state: Arc<Mutex<MediaState>>,
    active: Arc<AtomicBool>,
    demo: Arc<AtomicBool>,
}

impl Media {
    pub fn spawn(ctx: egui::Context) -> Self {
        let (tx, rx) = channel();
        let state: Arc<Mutex<MediaState>> = Arc::default();
        let active = Arc::new(AtomicBool::new(false));
        let demo = Arc::new(AtomicBool::new(false));
        let (s, a, d) = (state.clone(), active.clone(), demo.clone());
        let _ = std::thread::Builder::new().name("sauron-media".into()).spawn(move || worker(rx, s, a, d, ctx));
        Self { tx, state, active, demo }
    }

    /// Screenshot mode: show this state and stop reading the real media session.
    pub fn set_demo(&self, demo_state: MediaState) {
        self.demo.store(true, Ordering::Relaxed);
        if let Ok(mut s) = self.state.lock() {
            *s = demo_state;
        }
    }

    pub fn send(&self, cmd: MediaCmd) {
        let _ = self.tx.send(cmd);
    }

    pub fn state(&self) -> MediaState {
        self.state.lock().map(|s| s.clone()).unwrap_or_default()
    }

    /// Poll frequently only while the Eye is open.
    pub fn set_active(&self, on: bool) {
        self.active.store(on, Ordering::Relaxed);
        if on {
            self.send(MediaCmd::Refresh);
        }
    }

    /// Optimistic UI update so the slider and buttons feel instant.
    pub fn patch(&self, f: impl FnOnce(&mut MediaState)) {
        if let Ok(mut s) = self.state.lock() {
            f(&mut s);
        }
    }
}

fn worker(rx: Receiver<MediaCmd>, state: Arc<Mutex<MediaState>>, active: Arc<AtomicBool>, demo: Arc<AtomicBool>, ctx: egui::Context) {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
    }
    let manager = SessionManager::RequestAsync()
        .and_then(|op| op.join())
        .map_err(|e| log::warn!("media session manager unavailable: {e}"))
        .ok();
    let mut art_key = String::new();
    loop {
        let on = active.load(Ordering::Relaxed);
        let first = match rx.recv_timeout(if on { Duration::from_millis(700) } else { Duration::from_secs(30) }) {
            Ok(cmd) => Some(cmd),
            Err(RecvTimeoutError::Timeout) => None,
            Err(RecvTimeoutError::Disconnected) => return,
        };
        // Coalesce bursts (slider drags send one command per frame).
        let mut cmds: Vec<MediaCmd> = first.into_iter().collect();
        while let Ok(c) = rx.try_recv() {
            cmds.push(c);
        }
        let last_volume = cmds.iter().rev().find_map(|c| if let MediaCmd::SetVolume(v) = c { Some(*v) } else { None });
        for cmd in &cmds {
            match cmd {
                MediaCmd::SetVolume(_) => {}
                other => handle(*other, manager.as_ref()),
            }
        }
        if demo.load(Ordering::Relaxed) {
            continue; // the UI owns the (made-up) state
        }
        if let Some(v) = last_volume {
            set_volume(v);
        }
        if !cmds.is_empty() || on {
            if cmds.iter().any(|c| matches!(c, MediaCmd::PlayPause | MediaCmd::Next | MediaCmd::Prev)) {
                // Give the player a moment to update its metadata.
                std::thread::sleep(Duration::from_millis(150));
            }
            refresh(manager.as_ref(), &state, &mut art_key);
            ctx.request_repaint();
        }
    }
}

fn handle(cmd: MediaCmd, manager: Option<&SessionManager>) {
    match cmd {
        MediaCmd::PlayPause | MediaCmd::Next | MediaCmd::Prev => {
            let done = manager
                .and_then(|m| m.GetCurrentSession().ok())
                .map(|s| {
                    let op = match cmd {
                        MediaCmd::PlayPause => s.TryTogglePlayPauseAsync(),
                        MediaCmd::Next => s.TrySkipNextAsync(),
                        _ => s.TrySkipPreviousAsync(),
                    };
                    op.and_then(|o| o.join()).unwrap_or(false)
                })
                .unwrap_or(false);
            if !done {
                // No controllable session: fall back to the media keys.
                send_key(match cmd {
                    MediaCmd::PlayPause => VK_MEDIA_PLAY_PAUSE,
                    MediaCmd::Next => VK_MEDIA_NEXT_TRACK,
                    _ => VK_MEDIA_PREV_TRACK,
                });
            }
        }
        MediaCmd::ToggleMute => {
            if let Some(ep) = endpoint() {
                unsafe {
                    let muted = ep.GetMute().map(|b| b.as_bool()).unwrap_or(false);
                    let _ = ep.SetMute(!muted, std::ptr::null());
                }
            }
        }
        MediaCmd::KeyVolumeUp => send_key(VK_VOLUME_UP),
        MediaCmd::KeyVolumeDown => send_key(VK_VOLUME_DOWN),
        MediaCmd::KeyMute => send_key(VK_VOLUME_MUTE),
        MediaCmd::SetVolume(v) => set_volume(v),
        MediaCmd::Refresh => {}
    }
}

fn refresh(manager: Option<&SessionManager>, state: &Mutex<MediaState>, art_key: &mut String) {
    let mut s = state.lock().map(|s| s.clone()).unwrap_or_default();
    match manager.and_then(|m| m.GetCurrentSession().ok()) {
        Some(session) => {
            s.has_session = true;
            s.app = pretty_app(&session.SourceAppUserModelId().map(|h| h.to_string()).unwrap_or_default());
            s.playing = session
                .GetPlaybackInfo()
                .and_then(|i| i.PlaybackStatus())
                .map(|st| st == PlaybackStatus::Playing)
                .unwrap_or(false);
            if let Ok(props) = session.TryGetMediaPropertiesAsync().and_then(|o| o.join()) {
                s.title = props.Title().map(|h| h.to_string()).unwrap_or_default();
                s.artist = props.Artist().map(|h| h.to_string()).unwrap_or_default();
                let key = format!("{}|{}|{}", s.app, s.title, s.artist);
                if key != *art_key {
                    *art_key = key;
                    s.art = load_thumbnail(&props).map(Arc::new);
                    s.art_id += 1;
                }
            }
        }
        None => {
            s.has_session = false;
            s.playing = false;
            s.title.clear();
            s.artist.clear();
            s.app.clear();
            if s.art.take().is_some() {
                s.art_id += 1;
            }
            art_key.clear();
        }
    }
    if let Some(ep) = endpoint() {
        unsafe {
            s.volume = ep.GetMasterVolumeLevelScalar().unwrap_or(s.volume);
            s.muted = ep.GetMute().map(|b| b.as_bool()).unwrap_or(s.muted);
        }
    }
    if let Ok(mut st) = state.lock() {
        *st = s;
    }
}

fn load_thumbnail(props: &MediaProperties) -> Option<egui::ColorImage> {
    let stream = props.Thumbnail().ok()?.OpenReadAsync().ok()?.join().ok()?;
    let size = stream.Size().ok()? as u32;
    if size == 0 || size > 8 * 1024 * 1024 {
        return None;
    }
    let buffer = Buffer::Create(size).ok()?;
    let filled = stream.ReadAsync(&buffer, size, InputStreamOptions::None).ok()?.join().ok()?;
    let len = filled.Length().ok()? as usize;
    let reader = DataReader::FromBuffer(&filled).ok()?;
    let mut bytes = vec![0u8; len];
    reader.ReadBytes(&mut bytes).ok()?;
    let img = image::load_from_memory(&bytes).ok()?;
    // Square-crop (video thumbnails are 16:9) and shrink.
    let img = img.resize_to_fill(128, 128, image::imageops::FilterType::Triangle).to_rgba8();
    Some(egui::ColorImage::from_rgba_unmultiplied([img.width() as usize, img.height() as usize], img.as_raw()))
}

/// "SpotifyAB.SpotifyMusic_zpdnekdrzrea0!Spotify" → "Spotify", "msedge.exe" → "Edge".
fn pretty_app(aumid: &str) -> String {
    let tail = aumid.rsplit('!').next().unwrap_or(aumid);
    let tail = tail.trim_end_matches(".exe").trim_end_matches(".EXE");
    let tail = tail.rsplit('.').next().unwrap_or(tail);
    match tail.to_lowercase().as_str() {
        "msedge" => "Edge".into(),
        "chrome" => "Chrome".into(),
        "brave" => "Brave".into(),
        "firefox" | "308046b0af4a39cb" => "Firefox".into(),
        "zunemusic" | "mediaplayer" => "Media Player".into(),
        "" => String::new(),
        _ => {
            let mut c = tail.chars();
            c.next().map(|f| f.to_uppercase().collect::<String>() + c.as_str()).unwrap_or_default()
        }
    }
}

fn endpoint() -> Option<IAudioEndpointVolume> {
    unsafe {
        let enumerator: IMMDeviceEnumerator = CoCreateInstance(&MMDeviceEnumerator, None::<&IUnknown>, CLSCTX_ALL).ok()?;
        let device = enumerator.GetDefaultAudioEndpoint(eRender, eMultimedia).ok()?;
        device.Activate::<IAudioEndpointVolume>(CLSCTX_ALL, None).ok()
    }
}

fn set_volume(v: f32) {
    if let Some(ep) = endpoint() {
        unsafe {
            let _ = ep.SetMasterVolumeLevelScalar(v.clamp(0.0, 1.0), std::ptr::null());
            if v > 0.0 && ep.GetMute().map(|b| b.as_bool()).unwrap_or(false) {
                let _ = ep.SetMute(false, std::ptr::null());
            }
        }
    }
}

fn send_key(vk: VIRTUAL_KEY) {
    let key = |flags: KEYBD_EVENT_FLAGS| INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 { ki: KEYBDINPUT { wVk: vk, wScan: 0, dwFlags: flags, time: 0, dwExtraInfo: 0 } },
    };
    let inputs = [key(KEYEVENTF_EXTENDEDKEY), key(KEYEVENTF_EXTENDEDKEY | KEYEVENTF_KEYUP)];
    unsafe {
        SendInput(&inputs, std::mem::size_of::<INPUT>() as i32);
    }
}

#[cfg(test)]
mod tests {
    use super::pretty_app;

    #[test]
    fn app_names() {
        assert_eq!(pretty_app("SpotifyAB.SpotifyMusic_zpdnekdrzrea0!Spotify"), "Spotify");
        assert_eq!(pretty_app("Spotify.exe"), "Spotify");
        assert_eq!(pretty_app("MSEdge"), "Edge");
        assert_eq!(pretty_app("308046B0AF4A39CB"), "Firefox");
    }
}
