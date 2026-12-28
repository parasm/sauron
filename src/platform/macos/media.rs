//! Now Playing and the output volume.
//!
//! macOS doesn't tell other apps what is playing (the system's Now Playing information is
//! closed to them since macOS 15.4), so this covers the two players that publish it
//! themselves: Spotify and Music. They announce every change to all apps, which needs no
//! permission. When Sauron may control the player (macOS asks the first time you press one
//! of the buttons), it also asks for the current track when the Eye opens. With any other
//! player the buttons act as the keyboard's media keys, which macOS sends to whatever
//! played last.

use std::collections::HashMap;
use std::ffi::c_void;
use std::ptr::NonNull;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use objc2_core_audio::{
    AudioObjectGetPropertyData, AudioObjectHasProperty, AudioObjectID, AudioObjectPropertyAddress,
    AudioObjectSetPropertyData, kAudioDevicePropertyMute, kAudioObjectPropertyScopeOutput,
    kAudioHardwarePropertyDefaultOutputDevice, kAudioObjectPropertyElementMain, kAudioObjectPropertyScopeGlobal,
    kAudioObjectSystemObject,
};
use objc2_foundation::{NSDistributedNotificationCenter, NSNotification, NSString};
use sauron_mac::keys::{MediaKey, tap_media_key};
use sauron_mac::script::run_applescript;

use crate::platform::media::{MediaCmd, MediaState};

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
enum Player {
    Spotify,
    Music,
}

const PLAYERS: [Player; 2] = [Player::Spotify, Player::Music];

impl Player {
    fn name(self) -> &'static str {
        match self {
            Player::Spotify => "Spotify",
            Player::Music => "Music",
        }
    }
    fn bundle_id(self) -> &'static str {
        match self {
            Player::Spotify => "com.spotify.client",
            Player::Music => "com.apple.Music",
        }
    }
    /// The announcement it makes to all apps on every change.
    fn notification(self) -> &'static str {
        match self {
            Player::Spotify => "com.spotify.client.PlaybackStateChanged",
            Player::Music => "com.apple.Music.playerInfo",
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
struct Track {
    title: String,
    artist: String,
    playing: bool,
    at: Instant,
}

/// The last thing each player said. Written by notifications on the main thread.
type Heard = Arc<Mutex<HashMap<Player, Track>>>;

struct Worker {
    heard: Heard,
    state: Arc<Mutex<MediaState>>,
    art_key: String,
}

pub fn worker(rx: Receiver<MediaCmd>, state: Arc<Mutex<MediaState>>, active: Arc<AtomicBool>, demo: Arc<AtomicBool>, ctx: egui::Context) {
    let heard: Heard = Arc::default();
    if !demo.load(Ordering::Relaxed) {
        let (heard, ctx) = (heard.clone(), ctx.clone());
        sauron_mac::main_thread::run_on_main(move || PLAYERS.into_iter().for_each(|p| listen(p, heard.clone(), ctx.clone())));
    }
    let mut w = Worker { heard, state, art_key: String::new() };
    loop {
        let on = active.load(Ordering::Relaxed);
        let first = match rx.recv_timeout(if on { Duration::from_millis(700) } else { Duration::from_secs(30) }) {
            Ok(cmd) => Some(cmd),
            Err(RecvTimeoutError::Timeout) => None,
            Err(RecvTimeoutError::Disconnected) => return,
        };
        if demo.load(Ordering::Relaxed) {
            while rx.try_recv().is_ok() {}
            continue; // the UI owns the (made-up) state, and nothing real may change
        }
        // Coalesce bursts (slider drags send one command per frame).
        let mut cmds: Vec<MediaCmd> = first.into_iter().collect();
        while let Ok(c) = rx.try_recv() {
            cmds.push(c);
        }
        let last_volume = cmds.iter().rev().find_map(|c| if let MediaCmd::SetVolume(v) = c { Some(*v) } else { None });
        for cmd in &cmds {
            w.handle(*cmd);
        }
        if let Some(v) = last_volume {
            set_volume(v);
        }
        if !cmds.is_empty() || on {
            if cmds.iter().any(|c| matches!(c, MediaCmd::PlayPause | MediaCmd::Next | MediaCmd::Prev)) {
                // Give the player a moment to announce the new track.
                std::thread::sleep(Duration::from_millis(150));
            }
            w.refresh();
            ctx.request_repaint();
        }
    }
}

/// Main thread only.
fn listen(player: Player, heard: Heard, ctx: egui::Context) {
    let block = block2::RcBlock::new(move |note: NonNull<NSNotification>| {
        // SAFETY: a valid notification for the duration of the call.
        let info = unsafe { note.as_ref() }.userInfo();
        let text = |key: &str| {
            let info = info.as_ref()?;
            // SAFETY: looking up a string key; the value's type is checked.
            let value = info.objectForKey(NSString::from_str(key).as_ref())?;
            value.downcast_ref::<NSString>().map(|s| s.to_string())
        };
        let track = parse_announcement(text("Player State").as_deref(), text("Name"), text("Artist"));
        if let Ok(mut h) = heard.lock() {
            match track {
                Some(t) => h.insert(player, t),
                None => h.remove(&player),
            };
        }
        ctx.request_repaint();
    });
    let center = NSDistributedNotificationCenter::defaultCenter();
    // SAFETY: the block may run on any thread: it only captures Send + Sync values.
    let observer =
        unsafe { center.addObserverForName_object_queue_usingBlock(Some(&NSString::from_str(player.notification())), None, None, &block) };
    std::mem::forget(observer); // for as long as Sauron runs
}

fn parse_announcement(state: Option<&str>, title: Option<String>, artist: Option<String>) -> Option<Track> {
    let playing = match state? {
        "Playing" => true,
        "Paused" => false,
        _ => return None, // stopped, or quitting
    };
    Some(Track { title: title.unwrap_or_default(), artist: artist.unwrap_or_default(), playing, at: Instant::now() })
}

/// The player to show and control: the one playing, else the one heard from last.
fn current(heard: &HashMap<Player, Track>) -> Option<(Player, Track)> {
    heard.iter().max_by_key(|(_, t)| (t.playing, t.at)).map(|(p, t)| (*p, t.clone()))
}

fn running_players() -> Vec<Player> {
    PLAYERS.into_iter().filter(|p| !sauron_mac::app::by_bundle_id(p.bundle_id()).is_empty()).collect()
}

impl Worker {
    fn handle(&mut self, cmd: MediaCmd) {
        match cmd {
            MediaCmd::PlayPause | MediaCmd::Next | MediaCmd::Prev => self.transport(cmd),
            MediaCmd::ToggleMute => {
                if let Some((_, muted)) = volume() {
                    set_muted(!muted);
                }
            }
            MediaCmd::KeyVolumeUp => volume_key(MediaKey::VolumeUp),
            MediaCmd::KeyVolumeDown => volume_key(MediaKey::VolumeDown),
            MediaCmd::KeyMute => volume_key(MediaKey::Mute),
            MediaCmd::SetVolume(_) => {} // the caller applies the last one
            MediaCmd::Refresh => {
                for player in running_players() {
                    if may_control(player) {
                        self.ask(player);
                    }
                }
            }
        }
    }

    /// A player that is audibly playing gets the command itself. Otherwise the media key goes
    /// first (macOS knows what played last, also in browsers and other players), and the
    /// player shown in the card is the fallback when Sauron may not press keys.
    fn transport(&mut self, cmd: MediaCmd) {
        let running = running_players();
        let known = self.heard.lock().ok().and_then(|h| current(&h)).filter(|(p, _)| running.contains(p));
        if let Some((player, track)) = &known
            && track.playing
            && command(*player, cmd)
        {
            return;
        }
        let key = match cmd {
            MediaCmd::PlayPause => MediaKey::PlayPause,
            MediaCmd::Next => MediaKey::Next,
            _ => MediaKey::Previous,
        };
        let Err(e) = tap_media_key(key) else { return };
        log::debug!("media key: {e}");
        // Without news from a player, only assume it is the one meant if it is the only one.
        match known.map(|(p, _)| p).or(if running.len() == 1 { running.first().copied() } else { None }) {
            Some(player) => {
                command(player, cmd);
            }
            None if e == sauron_mac::Error::NotTrusted => super::report(super::Problem::NoMediaKeys),
            None => {}
        }
    }

    /// Asks the player what is on (it only announces changes).
    fn ask(&mut self, player: Player) {
        match run_applescript(&status_script(player), Duration::from_secs(3)) {
            Ok(out) => {
                if let (Some(track), Ok(mut h)) = (parse_status(&out), self.heard.lock()) {
                    let at = h.get(&player).map_or(track.at, |old| old.at);
                    h.insert(player, Track { at, ..track });
                }
            }
            Err(e) => log::debug!("{} didn't answer: {e}", player.name()),
        }
    }

    fn refresh(&mut self) {
        let running = running_players();
        let now = self.heard.lock().ok().and_then(|mut h| {
            h.retain(|p, _| running.contains(p));
            current(&h)
        });
        let mut s = self.state.lock().map(|s| s.clone()).unwrap_or_default();
        match now {
            Some((player, track)) => {
                let key = format!("{}|{}|{}", player.name(), track.title, track.artist);
                if key != self.art_key {
                    self.art_key = key;
                    s.art = artwork(player).map(Arc::new);
                    s.art_id += 1;
                }
                s.has_session = true;
                s.app = player.name().into();
                s.playing = track.playing;
                s.title = track.title;
                s.artist = track.artist;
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
                self.art_key.clear();
            }
        }
        let volume = volume();
        s.no_volume = volume.is_none();
        (s.volume, s.muted) = volume.unwrap_or_default();
        if let Ok(mut st) = self.state.lock() {
            *st = s;
        }
    }
}

/// Sends a transport command to a running player. The first time, macOS asks the user
/// whether Sauron may control it.
fn command(player: Player, cmd: MediaCmd) -> bool {
    let verb = match cmd {
        MediaCmd::PlayPause => "playpause",
        MediaCmd::Next => "next track",
        _ => "previous track",
    };
    match run_applescript(&format!("tell application id \"{}\" to {verb}", player.bundle_id()), Duration::from_secs(60)) {
        Ok(_) => true,
        Err(e) => {
            log::warn!("{} didn't take {verb:?}: {e}", player.name());
            false
        }
    }
}

/// Prints state, title and artist on a line each. Doesn't start the player.
fn status_script(player: Player) -> String {
    format!(
        r#"tell application id "{}"
    if player state is stopped then return ""
    set t to current track
    return (player state as text) & linefeed & (name of t) & linefeed & (artist of t)
end tell"#,
        player.bundle_id()
    )
}

fn parse_status(out: &str) -> Option<Track> {
    let mut lines = out.lines();
    let playing = match lines.next()?.trim() {
        "playing" => true,
        "paused" => false,
        _ => return None,
    };
    let mut text = || lines.next().unwrap_or_default().trim().to_owned();
    Some(Track { playing, title: text(), artist: text(), at: Instant::now() })
}

/// Cover art from Music, which keeps it on this Mac. Spotify only offers a web address, and
/// Sauron makes no network requests of its own, so it is represented by its icon.
fn artwork(player: Player) -> Option<egui::ColorImage> {
    let cover = (player == Player::Music && may_control(player)).then(music_cover).flatten();
    cover.or_else(|| {
        let app = sauron_mac::app::by_bundle_id(player.bundle_id()).into_iter().next()?;
        let (w, h, rgba) = sauron_mac::image::icon_for_path(app.bundle_path.as_deref()?, 128)?;
        Some(egui::ColorImage::from_rgba_unmultiplied([w as usize, h as usize], &rgba))
    })
}

fn music_cover() -> Option<egui::ColorImage> {
    let script = r#"tell application id "com.apple.Music" to get raw data of artwork 1 of current track"#;
    let out = run_applescript(script, Duration::from_secs(4)).ok()?;
    let img = image::load_from_memory(&parse_data(&out)?).ok()?;
    let img = img.resize_to_fill(128, 128, image::imageops::FilterType::Triangle).to_rgba8();
    Some(egui::ColorImage::from_rgba_unmultiplied([img.width() as usize, img.height() as usize], img.as_raw()))
}

/// osascript prints binary data as `«data tdtaFFD8FFE0…»`.
fn parse_data(out: &str) -> Option<Vec<u8>> {
    let hex = out.trim().strip_prefix("«data ")?.strip_suffix('»')?.get(4..)?;
    if hex.len() % 2 != 0 || hex.len() > 32 * 1024 * 1024 || !hex.is_ascii() {
        return None;
    }
    (0..hex.len()).step_by(2).map(|i| u8::from_str_radix(&hex[i..i + 2], 16).ok()).collect()
}

/// Whether macOS already lets Sauron send commands to this (running) player. Never asks.
fn may_control(player: Player) -> bool {
    #[repr(C, packed(2))]
    struct AEDesc {
        kind: u32,
        data: *mut c_void,
    }
    #[link(name = "CoreServices", kind = "framework")]
    unsafe extern "C" {
        fn AECreateDesc(kind: u32, data: *const c_void, size: isize, out: *mut AEDesc) -> i16;
        fn AEDisposeDesc(desc: *mut AEDesc) -> i16;
        fn AEDeterminePermissionToAutomateTarget(target: *const AEDesc, class: u32, id: u32, ask: u8) -> i32;
    }
    const BUNDLE_ID: u32 = u32::from_be_bytes(*b"bund");
    const ANY: u32 = u32::from_be_bytes(*b"****");
    let id = player.bundle_id();
    let mut target = AEDesc { kind: 0, data: std::ptr::null_mut() };
    // SAFETY: the descriptor copies the bytes and is disposed of below.
    unsafe {
        if AECreateDesc(BUNDLE_ID, id.as_ptr().cast(), id.len() as isize, &mut target) != 0 {
            return false;
        }
        let status = AEDeterminePermissionToAutomateTarget(&target, ANY, ANY, 0);
        AEDisposeDesc(&mut target);
        status == 0
    }
}

/// A real volume key, so macOS shows its volume display; needs the Accessibility permission.
/// Without it the volume changes silently by the same step.
fn volume_key(key: MediaKey) {
    if let Err(e) = tap_media_key(key) {
        log::debug!("volume key: {e}");
        let Some((level, muted)) = volume() else { return };
        match key {
            MediaKey::VolumeUp => set_volume(level + 1.0 / 16.0),
            MediaKey::VolumeDown => set_volume(level - 1.0 / 16.0),
            _ => set_muted(!muted),
        }
    }
}

/// `kAudioHardwareServiceDeviceProperty_VirtualMainVolume`: what the volume keys change, also
/// on devices with one volume per channel.
const VIRTUAL_MAIN_VOLUME: u32 = u32::from_be_bytes(*b"vmvc");

fn address(selector: u32, scope: u32) -> AudioObjectPropertyAddress {
    AudioObjectPropertyAddress { mSelector: selector, mScope: scope, mElement: kAudioObjectPropertyElementMain }
}

fn get<T: Copy + Default>(object: AudioObjectID, mut address: AudioObjectPropertyAddress) -> Option<T> {
    let mut value = T::default();
    let mut size = std::mem::size_of::<T>() as u32;
    // SAFETY: T is the plain type of the property, and `size` its size.
    unsafe {
        let at = NonNull::from(&mut address);
        if !AudioObjectHasProperty(object, at) {
            return None;
        }
        let status = AudioObjectGetPropertyData(object, at, 0, std::ptr::null(), NonNull::from(&mut size), NonNull::from(&mut value).cast());
        (status == 0 && size as usize == std::mem::size_of::<T>()).then_some(value)
    }
}

fn set<T: Copy>(object: AudioObjectID, mut address: AudioObjectPropertyAddress, mut value: T) -> bool {
    // SAFETY: as in `get`.
    unsafe {
        let at = NonNull::from(&mut address);
        AudioObjectHasProperty(object, at)
            && AudioObjectSetPropertyData(object, at, 0, std::ptr::null(), std::mem::size_of::<T>() as u32, NonNull::from(&mut value).cast()) == 0
    }
}

fn output_device() -> Option<AudioObjectID> {
    get::<u32>(kAudioObjectSystemObject as u32, address(kAudioHardwarePropertyDefaultOutputDevice, kAudioObjectPropertyScopeGlobal)).filter(|d| *d != 0)
}

/// (level 0..1, muted); `None` when the output has no volume of its own (HDMI, some interfaces).
fn volume() -> Option<(f32, bool)> {
    let device = output_device()?;
    let level = get::<f32>(device, address(VIRTUAL_MAIN_VOLUME, kAudioObjectPropertyScopeOutput))?;
    let muted = get::<u32>(device, address(kAudioDevicePropertyMute, kAudioObjectPropertyScopeOutput)).is_some_and(|m| m != 0);
    Some((level.clamp(0.0, 1.0), muted))
}

fn set_volume(level: f32) {
    let Some(device) = output_device() else { return };
    let level = level.clamp(0.0, 1.0);
    set(device, address(VIRTUAL_MAIN_VOLUME, kAudioObjectPropertyScopeOutput), level);
    if level > 0.0 && volume().is_some_and(|(_, muted)| muted) {
        set_muted(false);
    }
}

fn set_muted(muted: bool) {
    if let Some(device) = output_device() {
        set(device, address(kAudioDevicePropertyMute, kAudioObjectPropertyScopeOutput), u32::from(muted));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn track(title: &str, playing: bool, at: Instant) -> Track {
        Track { title: title.into(), artist: String::new(), playing, at }
    }

    #[test]
    fn announcements() {
        let t = parse_announcement(Some("Playing"), Some("Concerning Hobbits".into()), Some("Howard Shore".into())).unwrap();
        assert!(t.playing && t.title == "Concerning Hobbits" && t.artist == "Howard Shore");
        assert!(!parse_announcement(Some("Paused"), None, None).unwrap().playing);
        assert_eq!(parse_announcement(Some("Stopped"), Some("x".into()), None), None);
        assert_eq!(parse_announcement(None, Some("x".into()), None), None);
    }

    #[test]
    fn status_answers() {
        let t = parse_status("playing\nMay It Be\nEnya\n").unwrap();
        assert!(t.playing && t.title == "May It Be" && t.artist == "Enya");
        assert_eq!(parse_status("paused\nPodcast\n").unwrap().artist, "");
        assert_eq!(parse_status(""), None);
    }

    #[test]
    fn the_player_that_plays_wins() {
        let (old, new) = (Instant::now(), Instant::now() + Duration::from_secs(5));
        let mut heard = HashMap::from([(Player::Spotify, track("a", true, old)), (Player::Music, track("b", false, new))]);
        assert_eq!(current(&heard).unwrap().0, Player::Spotify);
        heard.insert(Player::Spotify, track("a", false, old));
        assert_eq!(current(&heard).unwrap().0, Player::Music);
        assert!(current(&HashMap::new()).is_none());
    }

    #[test]
    fn binary_answers() {
        assert_eq!(parse_data("«data tdtaFFD80a»\n"), Some(vec![0xff, 0xd8, 0x0a]));
        assert_eq!(parse_data("«data tdtaFFD»"), None);
        assert_eq!(parse_data("missing value"), None);
    }

    /// Compiled only, never run. Needs the players' dictionaries, so skip the absent ones.
    #[test]
    fn scripts_compile() {
        for (player, app) in [(Player::Music, "/System/Applications/Music.app"), (Player::Spotify, "/Applications/Spotify.app")] {
            if !std::path::Path::new(app).exists() {
                continue;
            }
            let file = std::env::temp_dir().join(format!("sauron-{player:?}-{}.scpt", std::process::id()));
            let out = std::process::Command::new("/usr/bin/osacompile").arg("-o").arg(&file).arg("-e").arg(status_script(player)).output().unwrap();
            let _ = std::fs::remove_file(&file);
            assert!(out.status.success(), "{player:?}: {}", String::from_utf8_lossy(&out.stderr));
        }
    }

    /// Read-only: may be `None` on machines without a volume control.
    #[test]
    fn volume_is_readable() {
        if let Some((level, _)) = volume() {
            assert!((0.0..=1.0).contains(&level));
        }
    }
}
