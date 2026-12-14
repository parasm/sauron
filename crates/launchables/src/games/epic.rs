//! Epic Games Launcher: `%ProgramData%\Epic\EpicGamesLauncher\Data\Manifests\*.item`.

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

pub(crate) fn manifests_dir() -> PathBuf {
    let program_data = std::env::var_os("ProgramData").map(PathBuf::from).unwrap_or_else(|| PathBuf::from(r"C:\ProgramData"));
    program_data.join("Epic").join("EpicGamesLauncher").join("Data").join("Manifests")
}

pub(crate) fn discover(report: &mut LauncherReport) -> Vec<Game> {
    let dir = manifests_dir();
    let Ok(entries) = std::fs::read_dir(&dir) else { return Vec::new() };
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
            Ok(manifest) => match manifest.to_game() {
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
    /// catalog ids the launch URL needs.
    pub(crate) fn to_game(&self) -> Option<Game> {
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
        let exe = match (&install_dir, self.launch_executable.trim()) {
            (Some(dir), exe) if !exe.is_empty() => {
                let exe = Path::new(exe);
                Some(if exe.is_absolute() { exe.to_path_buf() } else { dir.join(exe) })
            }
            _ => None,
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
        let g = m.to_game().unwrap();
        assert_eq!(g.id, "epic:Fortnite");
        assert_eq!(g.launcher, Launcher::Epic);
        assert_eq!(g.launch, "com.epicgames.launcher://apps/fn%3A4fe75bbc5a674f4f9b356b5c90567da5%3AFortnite?action=launch&silent=true");
        assert_eq!(g.install_dir, Some(PathBuf::from(r"D:\Epic\Game")));
        assert_eq!(g.exe, Some(PathBuf::from(r"D:\Epic\Game\Binaries\Win64\Game-Win64-Shipping.exe")));
        assert_eq!(g.icon, g.exe);
    }

    #[test]
    fn skips_dlc_tools_and_incomplete_installs() {
        let dlc = ITEM.replace("\"MainGameAppName\": \"Fortnite\"", "\"MainGameAppName\": \"OtherGame\"");
        assert!(parse_manifest(&dlc).unwrap().to_game().is_none());
        let tool = ITEM.replace("\"bIsApplication\": true", "\"bIsApplication\": false");
        assert!(parse_manifest(&tool).unwrap().to_game().is_none());
        let partial = ITEM.replace("\"bIsIncompleteInstall\": false", "\"bIsIncompleteInstall\": true");
        assert!(parse_manifest(&partial).unwrap().to_game().is_none());
        let no_name = ITEM.replace("\"DisplayName\": \"Fortnite\"", "\"DisplayName\": \" \"");
        assert!(parse_manifest(&no_name).unwrap().to_game().is_none());
    }

    #[test]
    fn tolerates_missing_optional_fields() {
        let minimal = r#"{"DisplayName":"Old","CatalogNamespace":"ns","CatalogItemId":"id","AppName":"old"}"#;
        let g = parse_manifest(minimal).unwrap().to_game().unwrap();
        assert_eq!(g.install_dir, None);
        assert_eq!(g.exe, None);
        assert_eq!(g.icon, None);
        assert!(parse_manifest("{ nope").is_err());
        assert!(parse_manifest("[]").is_err());
        assert!(parse_manifest("{}").unwrap().to_game().is_none(), "no ids → no launch URL");
    }
}
