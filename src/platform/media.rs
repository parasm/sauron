//! Now Playing and the master volume. All OS work happens on one worker thread
//! (`os::media::worker`); the UI reads a snapshot and sends commands.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Sender, channel};
use std::sync::{Arc, Mutex};

#[derive(Clone, Default)]
pub struct MediaState {
    pub has_session: bool,
    pub title: String,
    pub artist: String,
    pub app: String,
    pub playing: bool,
    pub volume: f32,
    pub muted: bool,
    /// The sound goes to something whose volume the system can't change, such as a TV (macOS).
    pub no_volume: bool,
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
        let _ = std::thread::Builder::new().name("sauron-media".into()).spawn(move || super::os::media::worker(rx, s, a, d, ctx));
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
