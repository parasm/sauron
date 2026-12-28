//! "Launch at login" through a per-user launch agent, `~/Library/LaunchAgents/<bundle id>.plist`
//! (listed under System Settings → General → Login Items). The file is the source of truth;
//! `config.launch_at_login` mirrors it. It only takes effect at the next login: Sauron is
//! already running when it is written.

use std::path::{Path, PathBuf};

use super::BUNDLE_ID;

fn agent_file() -> Option<PathBuf> {
    // A build with its own data folder is a development copy: keep it away from the real login items.
    if let Some(dir) = std::env::var_os("SAURON_DATA_DIR").filter(|d| !d.is_empty()) {
        return Some(PathBuf::from(dir).join(format!("{BUNDLE_ID}.plist")));
    }
    std::env::var_os("HOME").map(|h| PathBuf::from(h).join("Library/LaunchAgents").join(format!("{BUNDLE_ID}.plist")))
}

fn escape(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;")
}

fn unescape(s: &str) -> String {
    s.replace("&lt;", "<").replace("&gt;", ">").replace("&amp;", "&")
}

fn plist(exe: &str) -> String {
    format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
	<key>Label</key>
	<string>{BUNDLE_ID}</string>
	<key>AssociatedBundleIdentifiers</key>
	<string>{BUNDLE_ID}</string>
	<key>ProgramArguments</key>
	<array>
		<string>{}</string>
		<string>--hidden</string>
	</array>
	<key>RunAtLoad</key>
	<true/>
	<key>LimitLoadToSessionType</key>
	<string>Aqua</string>
	<key>ProcessType</key>
	<string>Interactive</string>
</dict>
</plist>
"#,
        escape(exe)
    )
}

/// The executable a launch agent written by [`set`] starts.
fn registered_exe(plist: &str) -> Option<PathBuf> {
    let args = plist.split("<key>ProgramArguments</key>").nth(1)?;
    let exe = args.split("<string>").nth(1)?.split("</string>").next()?;
    Some(PathBuf::from(unescape(exe)))
}

fn read(file: &Path) -> Option<String> {
    std::fs::read_to_string(file).ok()
}

pub fn is_enabled() -> bool {
    agent_file().is_some_and(|f| f.exists())
}

/// If autostart points at an executable that no longer exists (moved/rebuilt elsewhere),
/// re-point it at the running one. Leaves a valid registration alone, so dev builds
/// don't hijack an installed copy.
pub fn repair() {
    let missing = agent_file().and_then(|f| read(&f)).and_then(|p| registered_exe(&p)).is_some_and(|exe| !exe.exists());
    if missing {
        log::info!("autostart pointed at a missing executable; re-registering");
        if let Err(e) = set(true) {
            log::warn!("autostart repair failed: {e}");
        }
    }
}

pub fn set(enabled: bool) -> Result<(), String> {
    let file = agent_file().ok_or("no home folder")?;
    if enabled {
        let exe = std::env::current_exe().map_err(|e| e.to_string())?;
        if let Some(dir) = file.parent() {
            std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
        }
        std::fs::write(&file, plist(&exe.to_string_lossy())).map_err(|e| e.to_string())
    } else {
        match std::fs::remove_file(&file) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e.to_string()),
            _ => Ok(()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plist_round_trips_the_path() {
        for exe in ["/Applications/Sauron.app/Contents/MacOS/sauron", "/Users/x/R&D <new>/sauron"] {
            assert_eq!(registered_exe(&plist(exe)).unwrap(), PathBuf::from(exe));
        }
        assert_eq!(registered_exe("<plist></plist>"), None);
    }

    #[test]
    fn plist_is_valid() {
        let file = std::env::temp_dir().join(format!("sauron-agent-{}.plist", std::process::id()));
        std::fs::write(&file, plist("/Users/x/R&D <new>/sauron")).unwrap();
        let out = std::process::Command::new("/usr/bin/plutil").arg("-lint").arg(&file).output().unwrap();
        let _ = std::fs::remove_file(&file);
        assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stdout));
    }
}
