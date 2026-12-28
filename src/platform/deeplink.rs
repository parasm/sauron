//! `sauron://` deeplinks: parsing, and hand-off from a freshly launched process to the
//! running instance. Registering the protocol is OS-specific (`ensure_registered`).
//!
//! Supported links:
//!   sauron://open                     summon the Eye
//!   sauron://search?q=<text>          summon with <text> typed
//!   sauron://settings[/<tab>]         open Settings (appearance|shortcuts|quicklinks|widgets|general)
//!   sauron://run/<item id>            run a root item's primary action (e.g. app:…, sys:lock, ql:g)

use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use super::paths;

pub use super::os::deeplink::ensure_registered;

#[derive(Debug, PartialEq, Eq)]
pub enum Deeplink {
    Open,
    Search(String),
    Settings(Option<String>),
    Run(String),
}

/// Parses a `sauron://` URL. Unknown links return `None`.
pub fn parse(url: &str) -> Option<Deeplink> {
    let rest = url.trim().strip_prefix("sauron://").or_else(|| url.trim().strip_prefix("sauron:"))?;
    let (path, query) = rest.split_once('?').unwrap_or((rest, ""));
    let mut parts = path.trim_matches('/').splitn(2, '/');
    let host = parts.next().unwrap_or("").to_lowercase();
    let tail = parts.next().map(decode).filter(|s| !s.is_empty());
    let param = |name: &str| {
        query.split('&').find_map(|kv| {
            let (k, v) = kv.split_once('=').unwrap_or((kv, ""));
            (k == name).then(|| decode(v))
        })
    };
    match host.as_str() {
        "" | "open" => Some(Deeplink::Open),
        "search" => Some(Deeplink::Search(param("q").or(tail).unwrap_or_default())),
        "settings" => Some(Deeplink::Settings(tail)),
        "run" => tail.map(Deeplink::Run),
        _ => None,
    }
}

/// Percent-decoding (also `+` → space, as browsers encode query strings).
pub fn decode(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'%' if i + 2 < bytes.len() => {
                // Slice bytes, not the string: the two bytes may cut a multi-byte character in half.
                match std::str::from_utf8(&bytes[i + 1..i + 3]).ok().and_then(|h| u8::from_str_radix(h, 16).ok()) {
                    Some(b) => {
                        out.push(b);
                        i += 3;
                    }
                    None => {
                        out.push(b'%');
                        i += 1;
                    }
                }
            }
            b'+' => {
                out.push(b' ');
                i += 1;
            }
            b => {
                out.push(b);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

pub fn link_for_item(id: &str) -> String {
    format!("sauron://run/{}", crate::providers::web::encode(id))
}

/// Links that arrived in this process.
static ARRIVED: Mutex<Vec<String>> = Mutex::new(Vec::new());

/// Running instance: keep a link for [`take_pending`].
#[cfg_attr(windows, allow(dead_code))]
pub fn arrived(url: &str) {
    ARRIVED.lock().unwrap_or_else(|e| e.into_inner()).push(url.to_owned());
}

const PENDING: &str = "pending-deeplink";

/// Second instance: leave the link for the running Sauron to pick up.
pub fn hand_off(url: &str) {
    hand_off_in(&paths::data_dir(), url);
}

/// One file per link, so that several in quick succession don't overwrite each other.
fn hand_off_in(dir: &Path, url: &str) {
    static COUNT: AtomicU32 = AtomicU32::new(0);
    let now = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_nanos());
    let name = format!("{PENDING}-{now:020}-{}-{}", std::process::id(), COUNT.fetch_add(1, Ordering::Relaxed));
    // Under another name until it is complete.
    let unfinished = dir.join(format!("{name}.tmp"));
    let written = std::fs::write(&unfinished, url).and_then(|()| std::fs::rename(&unfinished, dir.join(format!("{name}.txt"))));
    if let Err(e) = written {
        log::warn!("could not hand over the link: {e}");
    }
}

/// Running instance: take the links that have come in, oldest first.
pub fn take_pending() -> Vec<String> {
    let mut links = take_handed_off(&paths::data_dir());
    links.append(&mut ARRIVED.lock().unwrap_or_else(|e| e.into_inner()));
    links
}

fn take_handed_off(dir: &Path) -> Vec<String> {
    let mut files: Vec<PathBuf> = std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|e| {
            let name = e.file_name();
            let name = name.to_string_lossy();
            name.starts_with(PENDING) && name.ends_with(".txt")
        })
        .map(|e| e.path())
        .collect();
    files.sort();
    let take = |path: PathBuf| {
        let url = std::fs::read_to_string(&path);
        // A link that couldn't be removed would come back with every summons.
        std::fs::remove_file(path).and(url).ok()
    };
    files.into_iter().filter_map(take).map(|url| url.trim().to_owned()).filter(|url| !url.is_empty()).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_links() {
        assert_eq!(parse("sauron://open"), Some(Deeplink::Open));
        assert_eq!(parse("sauron://"), Some(Deeplink::Open));
        assert_eq!(parse("sauron://search?q=lord%20of+the%20rings"), Some(Deeplink::Search("lord of the rings".into())));
        assert_eq!(parse("sauron://settings/shortcuts"), Some(Deeplink::Settings(Some("shortcuts".into()))));
        assert_eq!(parse("sauron://settings"), Some(Deeplink::Settings(None)));
        assert_eq!(parse("sauron://run/sys%3Alock"), Some(Deeplink::Run("sys:lock".into())));
        assert_eq!(parse("sauron://nope"), None);
        assert_eq!(parse("https://example.com"), None);
    }

    #[test]
    fn links_are_handed_over_in_order() {
        let dir = std::env::temp_dir().join(format!("sauron-links-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        assert!(take_handed_off(&dir).is_empty());
        for i in 0..12 {
            hand_off_in(&dir, &format!("sauron://run/{i}\n"));
        }
        // From a Sauron before the update, and one that is still being written.
        std::fs::write(dir.join("pending-deeplink.txt"), "sauron://open").unwrap();
        std::fs::write(dir.join("pending-deeplink-0-0-0.tmp"), "sauron://ru").unwrap();
        let links = take_handed_off(&dir);
        let numbered: Vec<String> = (0..12).map(|i| format!("sauron://run/{i}")).collect();
        assert_eq!(links.iter().filter(|l| *l != "sauron://open").cloned().collect::<Vec<_>>(), numbered);
        assert_eq!(links.len(), 13);
        assert!(take_handed_off(&dir).is_empty(), "only once");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn malformed_escapes_are_kept_as_text() {
        for s in ["%aé", "%é", "%", "%4", "%zz", "100%"] {
            assert_eq!(decode(s), s);
        }
        assert_eq!(decode("%C3%A9%"), "é%");
    }

    #[test]
    fn item_links_round_trip() {
        let id = "app:Microsoft.WindowsCalculator_8wekyb3d8bbwe!App";
        assert_eq!(parse(&link_for_item(id)), Some(Deeplink::Run(id.into())));
    }
}
