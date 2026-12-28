//! GOG: `HKLM\SOFTWARE\WOW6432Node\GOG.com\Games\<id>`, launched through GOG
//! Galaxy when it is installed, otherwise directly.

use std::path::PathBuf;

#[cfg(windows)]
use windows::Win32::System::Registry::{HKEY_CLASSES_ROOT, HKEY_LOCAL_MACHINE};

#[cfg(windows)]
use super::LauncherReport;
use super::{Game, Launcher};
#[cfg(windows)]
use crate::win::{reg_key_exists, reg_string, reg_subkeys};

#[cfg(windows)]
const GAMES_KEYS: &[&str] = &[r"SOFTWARE\WOW6432Node\GOG.com\Games", r"SOFTWARE\GOG.com\Games"];

/// The registry values of one game key.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Entry {
    pub id: String,
    pub game_name: String,
    pub exe: String,
    pub path: String,
    pub depends_on: String,
}

/// GOG Galaxy registers the `goggalaxy:` protocol and its client path.
#[cfg(windows)]
pub(crate) fn galaxy_installed() -> bool {
    reg_key_exists(HKEY_CLASSES_ROOT, r"goggalaxy\shell\open\command")
        || reg_string(HKEY_LOCAL_MACHINE, r"SOFTWARE\WOW6432Node\GOG.com\GalaxyClient\paths", "client").is_some()
}

#[cfg(windows)]
pub(crate) fn discover(report: &mut LauncherReport) -> Vec<Game> {
    let mut entries = Vec::new();
    for key in GAMES_KEYS {
        for id in reg_subkeys(HKEY_LOCAL_MACHINE, key) {
            let sub = format!("{key}\\{id}");
            let value = |name: &str| reg_string(HKEY_LOCAL_MACHINE, &sub, name).unwrap_or_default();
            entries.push(Entry {
                id,
                game_name: value("gameName"),
                exe: value("exe"),
                path: value("path"),
                depends_on: value("dependsOn"),
            });
        }
    }
    if entries.is_empty() {
        report.installed = galaxy_installed();
        return Vec::new();
    }
    report.installed = true;
    let galaxy = galaxy_installed();
    let mut games = Vec::new();
    for entry in entries {
        match entry.to_game(galaxy) {
            Some(game) => games.push(game),
            None => report.skipped += 1,
        }
    }
    games
}

impl Entry {
    /// `None` for DLC (`dependsOn` set) and entries without a name.
    pub(crate) fn to_game(&self, galaxy: bool) -> Option<Game> {
        if self.game_name.trim().is_empty() || !self.depends_on.trim().is_empty() || self.id.trim().is_empty() {
            return None;
        }
        let exe = (!self.exe.trim().is_empty()).then(|| PathBuf::from(self.exe.trim()));
        let launch = if galaxy {
            format!("goggalaxy://openGameView/{}", self.id.trim())
        } else {
            exe.as_ref()?.to_string_lossy().into_owned()
        };
        Some(Game {
            id: format!("gog:{}", self.id.trim()),
            name: self.game_name.trim().to_owned(),
            launcher: Launcher::Gog,
            launch,
            install_dir: (!self.path.trim().is_empty()).then(|| PathBuf::from(self.path.trim())),
            icon: exe.clone(),
            exe,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry() -> Entry {
        Entry {
            id: "1207658924".into(),
            game_name: "The Witcher 3: Wild Hunt".into(),
            exe: r"D:\GOG Games\The Witcher 3\bin\x64\witcher3.exe".into(),
            path: r"D:\GOG Games\The Witcher 3".into(),
            depends_on: String::new(),
        }
    }

    #[test]
    fn galaxy_and_direct_launch() {
        let g = entry().to_game(true).unwrap();
        assert_eq!(g.id, "gog:1207658924");
        assert_eq!(g.launch, "goggalaxy://openGameView/1207658924");
        assert_eq!(g.launcher, Launcher::Gog);
        assert_eq!(g.install_dir, Some(PathBuf::from(r"D:\GOG Games\The Witcher 3")));
        assert_eq!(g.exe, Some(PathBuf::from(r"D:\GOG Games\The Witcher 3\bin\x64\witcher3.exe")));
        assert_eq!(g.icon, g.exe);
        let direct = entry().to_game(false).unwrap();
        assert_eq!(direct.launch, r"D:\GOG Games\The Witcher 3\bin\x64\witcher3.exe");
    }

    #[test]
    fn skips_dlc_and_incomplete_entries() {
        assert!(Entry { depends_on: "1207658924".into(), ..entry() }.to_game(true).is_none());
        assert!(Entry { game_name: "  ".into(), ..entry() }.to_game(true).is_none());
        assert!(Entry { exe: String::new(), ..entry() }.to_game(false).is_none(), "nothing to launch without Galaxy");
        let no_exe = Entry { exe: String::new(), ..entry() }.to_game(true).unwrap();
        assert_eq!(no_exe.exe, None);
    }

    #[cfg(windows)]
    #[test]
    fn registry_probe_is_read_only_and_tolerant() {
        // Works whether or not GOG is installed.
        let mut report = LauncherReport::new(Launcher::Gog);
        let games = discover(&mut report);
        assert!(games.iter().all(|g| g.id.starts_with("gog:")));
        let _ = galaxy_installed();
    }
}
