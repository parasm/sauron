//! Epic Games Launcher: `Epic\EpicGamesLauncher\Data\Manifests\*.item` in `%ProgramData%`
//! or, on macOS, in `~/Library/Application Support`.

use std::path::{Path, PathBuf};

use serde::Deserialize;

use super::{Game, Launcher, LauncherReport};

/// The fields of an `.item` manifest we use (the files hold many more).
#[derive(Clone, Debug, Default, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub(crate) struct Manifest {
    #[serde(rename = "DisplayName")]
    pub display_name: String,
    #[serde(rename = "CatalogNamespace")]
    pub catalog_namespace: String,
    #[serde(rename = "CatalogItemId")]
    pub catalog_item_id: String,
    #[serde(rename = "AppName")]
    pub app_name: String,
    #[serde(rename = "InstallLocation")]
    pub install_location: String,
    #[serde(rename = "LaunchExecutable")]
    pub launch_executable: String,
    #[serde(rename = "bIsApplication")]
    pub is_application: Option<bool>,
    #[serde(rename = "bIsIncompleteInstall")]
    pub is_incomplete_install: Option<bool>,
    #[serde(rename = "MainGameAppName")]
    pub main_game_app_name: Option<String>,
}

#[cfg(windows)]
fn data_dir() -> Option<PathBuf> {
    Some(std::env::var_os("ProgramData").map(PathBuf::from).unwrap_or_else(|| PathBuf::from(r"C:\ProgramData")))
}

#[cfg(target_os = "macos")]
fn data_dir() -> Option<PathBuf> {
    super::mac::support_dir()
}

pub(crate) fn manifests_dir() -> Option<PathBuf> {
    Some(data_dir()?.join("Epic").join("EpicGamesLauncher").join("Data").join("Manifests"))
}

pub(crate) fn discover(report: &mut LauncherReport, all_disks: bool) -> Vec<Game> {
    manifests_dir().map(|dir| discover_in(&dir, report, all_disks)).unwrap_or_default()
}

/// The games with a manifest in `dir`.
fn discover_in(dir: &Path, report: &mut LauncherReport, all_disks: bool) -> Vec<Game> {
    let Ok(entries) = std::fs::read_dir(dir) else { return Vec::new() };
    report.installed = true;
    let mut games = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        if !path.extension().is_some_and(|e| e.eq_ignore_ascii_case("item")) {
            continue;
        }
        let text = match std::fs::read(&path) {
            Ok(bytes) => crate::util::decode_text(&bytes),
            Err(e) => {
                report.warnings.push(format!("{}: {e}", path.display()));
                continue;
            }
        };
        match parse_manifest(&text) {
            Ok(manifest) => match manifest.to_game(all_disks) {
                Some(game) => games.push(game),
                None => report.skipped += 1,
            },
            Err(e) => report.warnings.push(format!("{}: {e}", path.display())),
        }
    }
    games
}

/// Parses an `.item` manifest.
pub(crate) fn parse_manifest(text: &str) -> Result<Manifest, String> {
    let value: serde_json::Value = serde_json::from_str(text).map_err(|e| format!("invalid manifest JSON: {e}"))?;
    if !value.is_object() {
        return Err("manifest is not a JSON object".to_owned());
    }
    serde_json::from_value(value).map_err(|e| format!("invalid manifest: {e}"))
}

impl Manifest {
    /// `None` for DLC, add-ons, incomplete installs and manifests missing the
    /// catalog ids the launch URL needs. A game on another disk that is to be left alone
    /// (`all_disks`) has no `exe` and icon.
    pub(crate) fn to_game(&self, all_disks: bool) -> Option<Game> {
        if self.is_application == Some(false) || self.is_incomplete_install == Some(true) {
            return None;
        }
        if self.main_game_app_name.as_deref().is_some_and(|main| !main.is_empty() && main != self.app_name) {
            return None;
        }
        if self.display_name.trim().is_empty()
            || self.catalog_namespace.is_empty()
            || self.catalog_item_id.is_empty()
            || self.app_name.is_empty()
        {
            return None;
        }
        let install_dir = (!self.install_location.trim().is_empty()).then(|| PathBuf::from(self.install_location.trim()));
        #[cfg(windows)]
        let _ = all_disks;
        let exe = match (&install_dir, self.launch_executable.trim()) {
            (Some(dir), exe) if !exe.is_empty() => {
                let exe = Path::new(exe);
                Some(if exe.is_absolute() { exe.to_path_buf() } else { dir.join(exe) })
            }
            _ => None,
        };
        // The app rather than the program inside it, which has no icon.
        #[cfg(target_os = "macos")]
        let exe = match exe {
            _ if !install_dir.as_deref().is_none_or(|dir| super::may_open(dir, all_disks)) => None,
            Some(exe) => Some(super::mac::app_of(exe)),
            None => install_dir.as_deref().and_then(|dir| super::mac::find_app(dir, &self.display_name)),
        };
        Some(Game {
            id: format!("epic:{}", self.app_name),
            name: self.display_name.trim().to_owned(),
            launcher: Launcher::Epic,
            launch: format!(
                "com.epicgames.launcher://apps/{}%3A{}%3A{}?action=launch&silent=true",
                self.catalog_namespace, self.catalog_item_id, self.app_name
            ),
            install_dir,
            icon: exe.clone(),
            exe,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::util::TempDir;

    const ITEM: &str = r#"{
	"FormatVersion": 0,
	"bIsIncompleteInstall": false,
	"LaunchCommand": "",
	"LaunchExecutable": "Binaries\\Win64\\Game-Win64-Shipping.exe",
	"ManifestLocation": "D:/Epic/Game/.egstore",
	"bIsApplication": true,
	"bIsExecutable": true,
	"bIsManaged": false,
	"bNeedsValidation": false,
	"bRequiresAuth": true,
	"AppVersionString": "1.2.3",
	"CatalogNamespace": "fn",
	"CatalogItemId": "4fe75bbc5a674f4f9b356b5c90567da5",
	"AppName": "Fortnite",
	"DisplayName": "Fortnite",
	"InstallLocation": "D:\\Epic\\Game",
	"InstallSize": 123,
	"MainGameAppName": "Fortnite",
	"MandatoryAppFolderName": "Game"
}"#;

    #[test]
    fn parses_item_manifest() {
        let m = parse_manifest(ITEM).unwrap();
        assert_eq!(m.display_name, "Fortnite");
        assert_eq!(m.is_application, Some(true));
        let g = m.to_game(true).unwrap();
        assert_eq!(g.id, "epic:Fortnite");
        assert_eq!(g.launcher, Launcher::Epic);
        assert_eq!(g.launch, "com.epicgames.launcher://apps/fn%3A4fe75bbc5a674f4f9b356b5c90567da5%3AFortnite?action=launch&silent=true");
        assert_eq!(g.install_dir, Some(PathBuf::from(r"D:\Epic\Game")));
        #[cfg(windows)]
        assert_eq!(g.exe, Some(PathBuf::from(r"D:\Epic\Game\Binaries\Win64\Game-Win64-Shipping.exe")));
        assert_eq!(g.icon, g.exe);
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn mac_games_are_apps() {
        let item = ITEM
            .replace("D:\\\\Epic\\\\Game", "/Users/Shared/Epic Games/Fortnite")
            .replace("Binaries\\\\Win64\\\\Game-Win64-Shipping.exe", "FortniteGame/Binaries/Mac/Fortnite.app/Contents/MacOS/Fortnite");
        let g = parse_manifest(&item).unwrap().to_game(true).unwrap();
        assert_eq!(g.install_dir, Some(PathBuf::from("/Users/Shared/Epic Games/Fortnite")));
        assert_eq!(g.exe, Some(PathBuf::from("/Users/Shared/Epic Games/Fortnite/FortniteGame/Binaries/Mac/Fortnite.app")));
        assert_eq!(g.icon, g.exe);
        assert!(manifests_dir().is_some_and(|d| d.ends_with("Library/Application Support/Epic/EpicGamesLauncher/Data/Manifests")));
    }

    #[test]
    fn discovers_manifests_in_a_folder() {
        let dir = TempDir::new("epic");
        let game = dir.path().join("My Game");
        let with = |name: &str, location: &Path| {
            serde_json::json!({
                "DisplayName": name, "CatalogNamespace": "ns", "CatalogItemId": "item", "AppName": name.to_lowercase(),
                "InstallLocation": location, "LaunchExecutable": "", "bIsApplication": true
            })
            .to_string()
        };
        dir.write("Manifests/one.item", with("One", &game));
        dir.write("Manifests/TWO.ITEM", with("Two", &dir.path().join("gone")));
        dir.write("Manifests/dlc.item", r#"{"AppName":"dlc","MainGameAppName":"one"}"#);
        dir.write("Manifests/broken.item", "{");
        dir.write("Manifests/readme.txt", "ignored");
        dir.write("My Game/One.app/Contents/Info.plist", b"x");

        let mut report = LauncherReport::new(Launcher::Epic);
        let mut games = discover_in(&dir.path().join("Manifests"), &mut report, true);
        games.sort_by(|a, b| a.id.cmp(&b.id));
        assert!(report.installed);
        assert_eq!(games.iter().map(|g| g.id.as_str()).collect::<Vec<_>>(), ["epic:one", "epic:two"]);
        assert_eq!((report.skipped, report.warnings.len()), (1, 1), "{:?}", report.warnings);
        assert!(report.warnings[0].contains("broken.item"));
        assert_eq!(games[0].install_dir.as_deref(), Some(game.as_path()));
        // Without a launch executable, a Mac still finds the app.
        assert_eq!(games[0].exe, cfg!(target_os = "macos").then(|| game.join("One.app")));
        assert_eq!(games[1].exe, None);

        let mut report = LauncherReport::new(Launcher::Epic);
        assert!(discover_in(&dir.path().join("nothing"), &mut report, true).is_empty());
        assert!(!report.installed && report.warnings.is_empty());
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn games_on_other_disks_are_listed_but_not_looked_into() {
        // Not connected, so nothing here can make macOS ask.
        let item = serde_json::json!({
            "DisplayName": "One", "CatalogNamespace": "ns", "CatalogItemId": "item", "AppName": "one",
            "InstallLocation": "/Volumes/Sauron test disk/One", "LaunchExecutable": "One.app/Contents/MacOS/One"
        });
        let manifest = parse_manifest(&item.to_string()).unwrap();
        assert_eq!(manifest.to_game(false).unwrap().icon, None);
        assert_eq!(manifest.to_game(true).unwrap().icon, Some("/Volumes/Sauron test disk/One/One.app".into()));
    }

    #[test]
    fn skips_dlc_tools_and_incomplete_installs() {
        let dlc = ITEM.replace("\"MainGameAppName\": \"Fortnite\"", "\"MainGameAppName\": \"OtherGame\"");
        assert!(parse_manifest(&dlc).unwrap().to_game(true).is_none());
        let tool = ITEM.replace("\"bIsApplication\": true", "\"bIsApplication\": false");
        assert!(parse_manifest(&tool).unwrap().to_game(true).is_none());
        let partial = ITEM.replace("\"bIsIncompleteInstall\": false", "\"bIsIncompleteInstall\": true");
        assert!(parse_manifest(&partial).unwrap().to_game(true).is_none());
        let no_name = ITEM.replace("\"DisplayName\": \"Fortnite\"", "\"DisplayName\": \" \"");
        assert!(parse_manifest(&no_name).unwrap().to_game(true).is_none());
    }

    #[test]
    fn tolerates_missing_optional_fields() {
        let minimal = r#"{"DisplayName":"Old","CatalogNamespace":"ns","CatalogItemId":"id","AppName":"old"}"#;
        let g = parse_manifest(minimal).unwrap().to_game(true).unwrap();
        assert_eq!(g.install_dir, None);
        assert_eq!(g.exe, None);
        assert_eq!(g.icon, None);
        assert!(parse_manifest("{ nope").is_err());
        assert!(parse_manifest("[]").is_err());
        assert!(parse_manifest("{}").unwrap().to_game(true).is_none(), "no ids → no launch URL");
    }
}
