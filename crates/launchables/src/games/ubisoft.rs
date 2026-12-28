//! Ubisoft Connect (best effort): install ids from
//! `HKLM\SOFTWARE\WOW6432Node\Ubisoft\Launcher\Installs\<id>`, names from the
//! matching `Uninstall\Uplay Install <id>` entry (falling back to the folder name).

use std::path::{Path, PathBuf};

#[cfg(windows)]
use windows::Win32::System::Registry::HKEY_LOCAL_MACHINE;

#[cfg(windows)]
use super::LauncherReport;
use super::{Game, Launcher};
#[cfg(windows)]
use crate::win::{reg_string, reg_subkeys};

#[cfg(windows)]
const INSTALLS: &str = r"SOFTWARE\WOW6432Node\Ubisoft\Launcher\Installs";
#[cfg(windows)]
const UNINSTALL_KEYS: &[&str] =
    &[r"SOFTWARE\WOW6432Node\Microsoft\Windows\CurrentVersion\Uninstall", r"SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall"];

/// One install entry plus whatever the uninstall database knows about it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Entry {
    pub id: String,
    pub install_dir: String,
    pub display_name: Option<String>,
    pub display_icon: Option<String>,
}

#[cfg(windows)]
pub(crate) fn discover(report: &mut LauncherReport) -> Vec<Game> {
    let ids = reg_subkeys(HKEY_LOCAL_MACHINE, INSTALLS);
    if ids.is_empty() {
        report.installed = reg_string(HKEY_LOCAL_MACHINE, r"SOFTWARE\WOW6432Node\Ubisoft\Launcher", "InstallDir").is_some();
        return Vec::new();
    }
    report.installed = true;
    let mut games = Vec::new();
    for id in ids {
        let install_dir = reg_string(HKEY_LOCAL_MACHINE, &format!("{INSTALLS}\\{id}"), "InstallDir").unwrap_or_default();
        let uninstall = UNINSTALL_KEYS.iter().map(|k| format!("{k}\\Uplay Install {id}")).find_map(|sub| {
            reg_string(HKEY_LOCAL_MACHINE, &sub, "DisplayName").map(|name| (name, reg_string(HKEY_LOCAL_MACHINE, &sub, "DisplayIcon")))
        });
        let (display_name, display_icon) = match uninstall {
            Some((name, icon)) => (Some(name), icon),
            None => (None, None),
        };
        match (Entry { id, install_dir, display_name, display_icon }).to_game() {
            Some(game) => games.push(game),
            None => report.skipped += 1,
        }
    }
    games
}

impl Entry {
    pub(crate) fn to_game(&self) -> Option<Game> {
        let id = self.id.trim();
        if id.is_empty() || !id.chars().all(|c| c.is_ascii_digit()) {
            return None;
        }
        let install_dir = {
            let d = self.install_dir.trim().replace('/', "\\");
            let d = d.trim_end_matches('\\');
            (!d.is_empty()).then(|| PathBuf::from(d))
        };
        let name = self
            .display_name
            .as_deref()
            .map(str::trim)
            .filter(|n| !n.is_empty())
            .map(str::to_owned)
            .or_else(|| install_dir.as_deref().and_then(Path::file_name).map(|n| n.to_string_lossy().into_owned()))?;
        // `DisplayIcon` is `C:\…\game.exe` or `C:\…\game.exe,0`.
        let exe = self
            .display_icon
            .as_deref()
            .map(|i| i.trim().trim_matches('"'))
            .map(|i| i.rsplit_once(',').filter(|(_, idx)| idx.trim().parse::<i32>().is_ok()).map_or(i, |(p, _)| p))
            .filter(|p| p.to_ascii_lowercase().ends_with(".exe"))
            .map(PathBuf::from);
        Some(Game {
            id: format!("ubisoft:{id}"),
            name,
            launcher: Launcher::Ubisoft,
            launch: format!("uplay://launch/{id}/0"),
            install_dir,
            icon: exe.clone(),
            exe,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builds_games_from_registry_entries() {
        let e = Entry {
            id: "5595".into(),
            install_dir: r"D:/Ubisoft/games/Assassin's Creed Odyssey/".into(),
            display_name: Some("Assassin's Creed Odyssey".into()),
            display_icon: Some(r"D:\Ubisoft\games\Assassin's Creed Odyssey\ACOdyssey.exe,0".into()),
        };
        let g = e.to_game().unwrap();
        assert_eq!(g.id, "ubisoft:5595");
        assert_eq!(g.launch, "uplay://launch/5595/0");
        assert_eq!(g.launcher, Launcher::Ubisoft);
        assert_eq!(g.install_dir, Some(PathBuf::from(r"D:\Ubisoft\games\Assassin's Creed Odyssey")));
        assert_eq!(g.exe, Some(PathBuf::from(r"D:\Ubisoft\games\Assassin's Creed Odyssey\ACOdyssey.exe")));
        assert_eq!(g.icon, g.exe);
    }

    // Takes the last part of a Windows path, which only Windows knows how to split.
    #[cfg(windows)]
    #[test]
    fn falls_back_to_folder_name_and_skips_junk() {
        let e = Entry { id: "42".into(), install_dir: r"C:\Games\Rayman Legends\".into(), display_name: None, display_icon: None };
        let g = e.to_game().unwrap();
        assert_eq!(g.name, "Rayman Legends");
        assert_eq!(g.exe, None);
        assert!(Entry { id: "abc".into(), ..Default::default() }.to_game().is_none());
        assert!(Entry { id: "7".into(), ..Default::default() }.to_game().is_none(), "no name at all");
        let icon_not_exe = Entry { display_icon: Some(r"C:\x\icon.ico".into()), ..e };
        assert_eq!(icon_not_exe.to_game().unwrap().exe, None);
    }

    #[cfg(windows)]
    #[test]
    fn registry_probe_is_read_only_and_tolerant() {
        let mut report = LauncherReport::new(Launcher::Ubisoft);
        let games = discover(&mut report);
        assert!(games.iter().all(|g| g.id.starts_with("ubisoft:")));
    }
}
