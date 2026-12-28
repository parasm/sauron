//! Installed-game discovery for Steam and Epic Games, on Windows also GOG and Ubisoft
//! Connect. (On a Mac, GOG games are ordinary apps, and there is no Ubisoft Connect.)
//!
//! Everything here is read-only (registry and launcher data files); nothing is
//! launched. [`discover_games`] typically takes well under 300 ms, runs each
//! launcher independently, and never fails as a whole: a broken manifest or a
//! missing launcher just produces fewer games (see [`LauncherReport`]).

mod epic;
// Only Windows has these launchers' registry entries; making games of them is tested everywhere.
#[cfg(any(windows, test))]
mod gog;
#[cfg(target_os = "macos")]
mod mac;
mod steam;
#[cfg(any(windows, test))]
mod ubisoft;
pub mod vdf;

use std::path::PathBuf;
use std::time::{Duration, Instant};

/// A supported game launcher.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Launcher {
    /// Steam (`steam://rungameid/<appid>`).
    Steam,
    /// Epic Games Launcher (`com.epicgames.launcher://apps/…?action=launch`).
    Epic,
    /// GOG Galaxy (`goggalaxy://openGameView/<id>`) or the game's exe. Windows only.
    Gog,
    /// Ubisoft Connect (`uplay://launch/<id>/0`). Best effort. Windows only.
    Ubisoft,
}

impl Launcher {
    /// All launchers, in discovery order.
    pub const ALL: [Launcher; 4] = [Launcher::Steam, Launcher::Epic, Launcher::Gog, Launcher::Ubisoft];

    /// Name for display, e.g. "Epic Games".
    pub fn display_name(self) -> &'static str {
        match self {
            Self::Steam => "Steam",
            Self::Epic => "Epic Games",
            Self::Gog => "GOG",
            Self::Ubisoft => "Ubisoft Connect",
        }
    }

    /// The prefix of this launcher's game ids (`steam`, `epic`, `gog`, `ubisoft`).
    pub fn id_prefix(self) -> &'static str {
        match self {
            Self::Steam => "steam",
            Self::Epic => "epic",
            Self::Gog => "gog",
            Self::Ubisoft => "ubisoft",
        }
    }
}

/// An installed game.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Game {
    /// Stable id: `<launcher>:<launcher's own id>`, e.g. `steam:570`.
    pub id: String,
    /// Display name.
    pub name: String,
    /// Which launcher owns it.
    pub launcher: Launcher,
    /// What to pass to `ShellExecute("open", …)` or `open`: a protocol URL or an exe path.
    pub launch: String,
    /// Install folder, when known.
    pub install_dir: Option<PathBuf>,
    /// Main executable, when known; on macOS the app bundle. (For Steam on Windows that
    /// would take parsing the binary `appinfo.vdf`.)
    pub exe: Option<PathBuf>,
    /// An icon source: a cached image file (Steam) or the exe to extract an icon from. On
    /// macOS the app bundle comes first, because Steam's image is only 32 pixels wide.
    pub icon: Option<PathBuf>,
}

/// What happened while scanning one launcher.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LauncherReport {
    /// The launcher.
    pub launcher: Launcher,
    /// Whether the launcher appears to be installed.
    pub installed: bool,
    /// Games found.
    pub found: usize,
    /// Entries deliberately skipped (tools, DLC, not fully installed).
    pub skipped: usize,
    /// Non-fatal problems (unreadable or malformed files).
    pub warnings: Vec<String>,
    /// Time spent.
    pub elapsed: Duration,
}

impl LauncherReport {
    fn new(launcher: Launcher) -> Self {
        Self { launcher, installed: false, found: 0, skipped: 0, warnings: Vec::new(), elapsed: Duration::ZERO }
    }
}

/// Result of [`discover_games_detailed`].
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct GameDiscovery {
    /// All games, sorted by name (case-insensitive) then id, with duplicate ids removed.
    pub games: Vec<Game>,
    /// One report per launcher in [`Launcher::ALL`] order.
    pub reports: Vec<LauncherReport>,
}

/// Finds installed games across all supported launchers. Blocking file and
/// registry I/O: call it from a worker thread.
///
/// On macOS other disks are left alone, because opening a folder there makes macOS ask the user;
/// [`discover_games_on_all_disks`] is for when they have agreed.
pub fn discover_games() -> Vec<Game> {
    discover(cfg!(windows)).games
}

/// [`discover_games`], including those on external and network disks.
pub fn discover_games_on_all_disks() -> Vec<Game> {
    discover(true).games
}

/// Like [`discover_games`], with per-launcher diagnostics.
pub fn discover_games_detailed() -> GameDiscovery {
    discover(cfg!(windows))
}

/// Whether to open a folder that a launcher mentions.
fn may_open(folder: &std::path::Path, all_disks: bool) -> bool {
    #[cfg(target_os = "macos")]
    return all_disks || !mac::is_on_other_disk(folder);
    #[cfg(windows)]
    {
        let _ = (folder, all_disks);
        true
    }
}

fn discover(all_disks: bool) -> GameDiscovery {
    let mut results: Vec<(Vec<Game>, LauncherReport)> = std::thread::scope(|scope| {
        let handles: Vec<_> = Launcher::ALL
            .iter()
            .map(|&launcher| {
                scope.spawn(move || {
                    let start = Instant::now();
                    let mut report = LauncherReport::new(launcher);
                    let games = match launcher {
                        Launcher::Steam => steam::discover(&mut report, all_disks),
                        Launcher::Epic => epic::discover(&mut report, all_disks),
                        #[cfg(windows)]
                        Launcher::Gog => gog::discover(&mut report),
                        #[cfg(windows)]
                        Launcher::Ubisoft => ubisoft::discover(&mut report),
                        #[cfg(target_os = "macos")]
                        Launcher::Gog | Launcher::Ubisoft => Vec::new(),
                    };
                    report.found = games.len();
                    report.elapsed = start.elapsed();
                    for w in &report.warnings {
                        log::warn!("{}: {w}", launcher.display_name());
                    }
                    (games, report)
                })
            })
            .collect();
        handles
            .into_iter()
            .zip(Launcher::ALL)
            .map(|(handle, launcher)| {
                handle.join().unwrap_or_else(|_| {
                    log::error!("{} discovery panicked", launcher.display_name());
                    let mut report = LauncherReport::new(launcher);
                    report.warnings.push("discovery panicked".to_owned());
                    (Vec::new(), report)
                })
            })
            .collect()
    });
    let mut games: Vec<Game> = results.iter_mut().flat_map(|(games, _)| std::mem::take(games)).collect();
    games.sort_by(|a, b| a.name.to_lowercase().cmp(&b.name.to_lowercase()).then_with(|| a.id.cmp(&b.id)));
    games.dedup_by(|a, b| a.id == b.id);
    GameDiscovery { games, reports: results.into_iter().map(|(_, report)| report).collect() }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn launcher_names_and_prefixes() {
        for launcher in Launcher::ALL {
            assert!(!launcher.display_name().is_empty());
            assert!(launcher.id_prefix().chars().all(|c| c.is_ascii_lowercase()));
        }
        assert_eq!(Launcher::Gog.display_name(), "GOG");
        assert_eq!(Launcher::Epic.id_prefix(), "epic");
    }

    /// Read-only smoke test against this machine; prints counts only.
    #[test]
    fn discover_games_smoke() {
        let start = Instant::now();
        let discovery = discover_games_detailed();
        let elapsed = start.elapsed();
        assert_eq!(discovery.reports.len(), Launcher::ALL.len());
        for report in &discovery.reports {
            assert_eq!(report.found, discovery.games.iter().filter(|g| g.launcher == report.launcher).count());
            println!(
                "{:<16} installed={:<5} games={:<4} skipped={:<3} warnings={} ({:?})",
                report.launcher.display_name(),
                report.installed,
                report.found,
                report.skipped,
                report.warnings.len(),
                report.elapsed
            );
        }
        println!("total: {} games in {elapsed:?}", discovery.games.len());
        for game in &discovery.games {
            assert!(game.id.starts_with(&format!("{}:", game.launcher.id_prefix())), "{}", game.id);
            assert!(!game.name.trim().is_empty());
            assert!(!game.launch.is_empty());
            if let Some(dir) = &game.install_dir {
                assert!(dir.is_absolute(), "{}", dir.display());
            }
        }
        let mut ids: Vec<&str> = discovery.games.iter().map(|g| g.id.as_str()).collect();
        ids.sort_unstable();
        ids.dedup();
        assert_eq!(ids.len(), discovery.games.len(), "duplicate ids");
        let sorted = discovery.games.windows(2).all(|w| w[0].name.to_lowercase() <= w[1].name.to_lowercase());
        assert!(sorted);
        assert_eq!(discover_games().len(), discovery.games.len());
    }
}
