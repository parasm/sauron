//! Steam: `libraryfolders.vdf` → `appmanifest_*.acf` per library.

use std::path::{Path, PathBuf};

use super::vdf;
use super::{Game, Launcher, LauncherReport};
use crate::util::native_path;

/// `StateFlags` bit meaning "fully installed".
const STATE_FULLY_INSTALLED: u32 = 4;

/// Tools and runtimes Steam installs alongside games.
const DENYLIST_EXACT: &[&str] = &[
    "steamworks common redistributables",
    "steamvr",
    "steam linux runtime",
    "proton experimental",
    "proton hotfix",
    "proton easyanticheat runtime",
    "proton battleye runtime",
    "steam audio",
    "steam controller configs",
];
const DENYLIST_PREFIX: &[&str] = &["proton ", "steam linux runtime", "steamworks ", "directx ", "microsoft visual c++"];
const DENYLIST_SUFFIX: &[&str] = &[" redistributables", " redistributable", " dedicated server", " sdk", " soundtrack", " - soundtrack"];

/// The Steam install folder (`HKCU\Software\Valve\Steam\SteamPath`, then HKLM).
#[cfg(windows)]
pub(crate) fn steam_path() -> Option<PathBuf> {
    use crate::win::reg_string;
    use windows::Win32::System::Registry::{HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE};
    reg_string(HKEY_CURRENT_USER, r"Software\Valve\Steam", "SteamPath")
        .or_else(|| reg_string(HKEY_LOCAL_MACHINE, r"SOFTWARE\WOW6432Node\Valve\Steam", "InstallPath"))
        .or_else(|| reg_string(HKEY_LOCAL_MACHINE, r"SOFTWARE\Valve\Steam", "InstallPath"))
        .map(|p| native_path(&p))
        .filter(|p| p.is_dir())
}

/// The folder with Steam's data and its first library. The app itself is elsewhere.
#[cfg(target_os = "macos")]
pub(crate) fn steam_path() -> Option<PathBuf> {
    super::mac::support_dir().map(|dir| dir.join("Steam")).filter(|p| p.is_dir())
}

pub(crate) fn discover(report: &mut LauncherReport, all_disks: bool) -> Vec<Game> {
    let Some(steam) = steam_path() else { return Vec::new() };
    report.installed = true;
    discover_in(&steam, report, all_disks)
}

/// The games in all libraries of the Steam installation at `steam`.
fn discover_in(steam: &Path, report: &mut LauncherReport, all_disks: bool) -> Vec<Game> {
    let mut games = Vec::new();
    for library in libraries(steam, report) {
        let steamapps = library.join("steamapps");
        if !super::may_open(&steamapps, all_disks) {
            log::info!("Steam: not looking into a library on another disk");
            continue;
        }
        let entries = match std::fs::read_dir(&steamapps) {
            Ok(entries) => entries,
            Err(e) => {
                report.warnings.push(format!("{}: {e}", steamapps.display()));
                continue;
            }
        };
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            let lower = name.to_lowercase();
            if !lower.starts_with("appmanifest_") || !lower.ends_with(".acf") {
                continue;
            }
            let path = entry.path();
            let text = match std::fs::read(&path) {
                Ok(bytes) => crate::util::decode_text(&bytes),
                Err(e) => {
                    report.warnings.push(format!("{}: {e}", path.display()));
                    continue;
                }
            };
            match parse_manifest(&text) {
                Ok(manifest) => match manifest.to_game(steam, &steamapps) {
                    Some(game) => games.push(game),
                    None => report.skipped += 1,
                },
                Err(e) => report.warnings.push(format!("{}: {e}", path.display())),
            }
        }
    }
    games
}

/// Every library folder, from `steamapps\libraryfolders.vdf` (both the pre-2021
/// `"1" "D:\\Games"` and the current `"1" { "path" "D:\\Games" … }` layouts), plus
/// the Steam folder itself.
fn libraries(steam: &Path, report: &mut LauncherReport) -> Vec<PathBuf> {
    let mut out = vec![steam.to_path_buf()];
    let vdf_path = steam.join("steamapps").join("libraryfolders.vdf");
    match std::fs::read(&vdf_path) {
        Ok(bytes) => match parse_library_folders(&crate::util::decode_text(&bytes)) {
            Ok(paths) => {
                for p in paths {
                    if !out.iter().any(|o| same_path(o, &p)) {
                        out.push(p);
                    }
                }
            }
            Err(e) => report.warnings.push(format!("{}: {e}", vdf_path.display())),
        },
        Err(e) => report.warnings.push(format!("{}: {e}", vdf_path.display())),
    }
    out.retain(|p| p.is_dir());
    out
}

fn same_path(a: &Path, b: &Path) -> bool {
    let norm = |p: &Path| p.to_string_lossy().replace('/', "\\").trim_end_matches('\\').to_lowercase();
    norm(a) == norm(b)
}

/// Library paths from `libraryfolders.vdf` text.
pub(crate) fn parse_library_folders(text: &str) -> Result<Vec<PathBuf>, vdf::VdfError> {
    let doc = vdf::parse(text)?;
    let root = doc.get("libraryfolders").or_else(|| doc.get("LibraryFolders")).unwrap_or(&doc);
    let mut paths = Vec::new();
    for (key, value) in root.entries() {
        if !key.chars().all(|c| c.is_ascii_digit()) {
            continue; // "TimeNextStatsReport", "ContentStatsID", …
        }
        let path = match value {
            vdf::Value::Str(s) => Some(s.as_str()),
            vdf::Value::Obj(_) => value.str_of("path"),
        };
        if let Some(p) = path.map(str::trim).filter(|p| !p.is_empty()) {
            paths.push(native_path(p));
        }
    }
    Ok(paths)
}

/// The fields of an `appmanifest_<id>.acf` we use.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Manifest {
    pub appid: u32,
    pub name: String,
    pub installdir: String,
    pub state_flags: u32,
}

impl Manifest {
    pub(crate) fn is_installed(&self) -> bool {
        self.state_flags & STATE_FULLY_INSTALLED != 0
    }

    fn to_game(&self, steam: &Path, steamapps: &Path) -> Option<Game> {
        if !self.is_installed() || self.name.is_empty() || is_denylisted(&self.name) {
            return None;
        }
        let install_dir = (!self.installdir.is_empty()).then(|| steamapps.join("common").join(&self.installdir));
        // The manifest doesn't say what Steam starts, but on a Mac the game is an app.
        #[cfg(target_os = "macos")]
        let exe = install_dir.as_deref().and_then(|dir| super::mac::find_app(dir, &self.name));
        #[cfg(windows)]
        let exe: Option<PathBuf> = None;
        Some(Game {
            id: format!("steam:{}", self.appid),
            name: self.name.clone(),
            launcher: Launcher::Steam,
            launch: format!("steam://rungameid/{}", self.appid),
            install_dir,
            icon: exe.clone().or_else(|| icon_for(steam, self.appid)),
            exe,
        })
    }
}

/// Parses an `appmanifest_*.acf`.
pub(crate) fn parse_manifest(text: &str) -> Result<Manifest, String> {
    let doc = vdf::parse(text).map_err(|e| e.to_string())?;
    let app = doc.get("AppState").ok_or("no AppState block")?;
    let appid = app.str_of("appid").and_then(|s| s.trim().parse().ok()).ok_or("missing or invalid appid")?;
    Ok(Manifest {
        appid,
        name: app.str_of("name").unwrap_or("").trim().to_owned(),
        installdir: app.str_of("installdir").unwrap_or("").trim().to_owned(),
        state_flags: app.str_of("StateFlags").and_then(|s| s.trim().parse().ok()).unwrap_or(0),
    })
}

/// Redistributables, runtimes and other non-games.
pub(crate) fn is_denylisted(name: &str) -> bool {
    let n = name.trim().to_lowercase();
    DENYLIST_EXACT.contains(&n.as_str())
        || DENYLIST_PREFIX.iter().any(|p| n.starts_with(p))
        || DENYLIST_SUFFIX.iter().any(|s| n.ends_with(s))
}

/// The small library icon: `appcache\librarycache\<appid>_icon.jpg` (older clients)
/// or `appcache\librarycache\<appid>\<sha1>.jpg` (2024+ layout, where the icon is the
/// only file named by a 40-hex-digit hash).
pub(crate) fn icon_for(steam: &Path, appid: u32) -> Option<PathBuf> {
    let cache = steam.join("appcache").join("librarycache");
    let flat = cache.join(format!("{appid}_icon.jpg"));
    if flat.is_file() {
        return Some(flat);
    }
    let dir = cache.join(appid.to_string());
    let entries = std::fs::read_dir(&dir).ok()?;
    let mut hashed: Vec<PathBuf> = entries
        .flatten()
        .map(|e| e.path())
        .filter(|p| {
            let stem = p.file_stem().and_then(|s| s.to_str()).unwrap_or("");
            let ext = p.extension().and_then(|s| s.to_str()).unwrap_or("").to_ascii_lowercase();
            stem.len() == 40 && stem.chars().all(|c| c.is_ascii_hexdigit()) && matches!(ext.as_str(), "jpg" | "png" | "ico")
        })
        .collect();
    hashed.sort();
    hashed.into_iter().next()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::util::TempDir;

    const NEW_LIBRARIES: &str = r#""libraryfolders"
{
	"0"
	{
		"path"		"C:\\Program Files (x86)\\Steam"
		"label"		""
		"contentid"		"123"
		"totalsize"		"0"
		"apps"
		{
			"228980"		"388546580"
		}
	}
	"1"
	{
		"path"		"D:\\SteamLibrary"
		"label"		"Games"
		"apps"
		{
			"570"		"33438448768"
		}
	}
	"TimeNextStatsReport"		"1700000000"
}
"#;

    const OLD_LIBRARIES: &str = "\"LibraryFolders\"\n{\n\t\"TimeNextStatsReport\"\t\t\"1600000000\"\n\t\"ContentStatsID\"\t\t\"-1\"\n\t\"1\"\t\t\"D:\\\\Games\\\\Steam\"\n\t\"2\"\t\t\"E:/More\"\n}\n";

    const MANIFEST: &str = r#""AppState"
{
	"appid"		"570"
	"Universe"		"1"
	"LauncherPath"		"C:\\Program Files (x86)\\Steam\\steam.exe"
	"name"		"Dota 2"
	"StateFlags"		"4"
	"installdir"		"dota 2 beta"
	"LastUpdated"		"1700000000"
	"SizeOnDisk"		"40000000000"
	"InstalledDepots"
	{
		"373301"
		{
			"manifest"		"1234"
			"size"		"100"
		}
	}
	"UserConfig"
	{
		"language"		"english"
	}
}
"#;

    #[test]
    fn parses_both_library_layouts() {
        let new = parse_library_folders(NEW_LIBRARIES).unwrap();
        assert_eq!(new, vec![PathBuf::from(r"C:\Program Files (x86)\Steam"), PathBuf::from(r"D:\SteamLibrary")]);
        let old = parse_library_folders(OLD_LIBRARIES).unwrap();
        let forward_slashes = if cfg!(windows) { r"E:\More" } else { "E:/More" };
        assert_eq!(old, vec![PathBuf::from(r"D:\Games\Steam"), PathBuf::from(forward_slashes)]);
        assert!(parse_library_folders("\"libraryfolders\" {").is_err());
        assert_eq!(parse_library_folders("\"libraryfolders\" { }").unwrap(), Vec::<PathBuf>::new());
    }

    #[test]
    fn parses_manifests() {
        let m = parse_manifest(MANIFEST).unwrap();
        assert_eq!(m, Manifest { appid: 570, name: "Dota 2".into(), installdir: "dota 2 beta".into(), state_flags: 4 });
        assert!(m.is_installed());
        let steamapps = Path::new(r"D:\Lib\steamapps");
        let game = m.to_game(Path::new(r"C:\Steam"), steamapps).unwrap();
        assert_eq!(game.id, "steam:570");
        assert_eq!(game.launch, "steam://rungameid/570");
        assert_eq!(game.launcher, Launcher::Steam);
        assert_eq!(game.install_dir, Some(steamapps.join("common").join("dota 2 beta")));
        assert_eq!(game.exe, None);
        assert_eq!(game.icon, None, "no cache dir in the test path");

        let updating = parse_manifest(&MANIFEST.replace("\"StateFlags\"\t\t\"4\"", "\"StateFlags\"\t\t\"1026\"")).unwrap();
        assert!(!updating.is_installed());
        assert!(updating.to_game(Path::new("C:\\"), Path::new("C:\\")).is_none());
        let partial = parse_manifest(&MANIFEST.replace("\"StateFlags\"\t\t\"4\"", "\"StateFlags\"\t\t\"6\"")).unwrap();
        assert!(partial.is_installed(), "bit 4 set with update pending still counts");

        assert_eq!(parse_manifest("\"Other\" { }").unwrap_err(), "no AppState block");
        assert!(parse_manifest("\"AppState\" { \"name\" \"x\" }").unwrap_err().contains("appid"));
        assert!(parse_manifest("\"AppState\" { \"appid\" \"abc\" }").is_err());
        assert!(parse_manifest("\"AppState\" {").is_err());
        let minimal = parse_manifest("\"AppState\" { \"appid\" \"1\" }").unwrap();
        assert_eq!(minimal, Manifest { appid: 1, name: String::new(), installdir: String::new(), state_flags: 0 });
    }

    #[test]
    fn denylist() {
        for name in [
            "Steamworks Common Redistributables",
            "Proton 9.0 (Beta)",
            "Proton Experimental",
            "Steam Linux Runtime 3.0 (sniper)",
            "SteamVR",
            "Half-Life Dedicated Server",
            "Celeste - Soundtrack",
            "Source SDK",
        ] {
            assert!(is_denylisted(name), "{name}");
        }
        for name in ["Dota 2", "Portal 2", "Protonic Blast", "Steam Marines", "Hollow Knight"] {
            assert!(!is_denylisted(name), "{name}");
        }
    }

    #[test]
    fn icon_lookup_layouts() {
        let dir = TempDir::new("steamicons");
        let cache = dir.path().join("appcache").join("librarycache");
        let hashed = "20/0123456789abcdef0123456789abcdef01234567.jpg";
        for file in ["10_icon.jpg", "20/header.jpg", hashed, "20/library_600x900.jpg"] {
            dir.write(&format!("appcache/librarycache/{file}"), b"x");
        }
        assert_eq!(icon_for(dir.path(), 10), Some(cache.join("10_icon.jpg")));
        assert_eq!(icon_for(dir.path(), 20), Some(cache.join("20").join("0123456789abcdef0123456789abcdef01234567.jpg")));
        assert_eq!(icon_for(dir.path(), 30), None);
    }

    fn manifest(appid: u32, name: &str, installdir: &str, flags: u32) -> String {
        format!(
            "\"AppState\"\n{{\n\t\"appid\"\t\t\"{appid}\"\n\t\"name\"\t\t\"{name}\"\n\t\"StateFlags\"\t\t\"{flags}\"\n\t\"installdir\"\t\t\"{installdir}\"\n}}\n"
        )
    }

    #[test]
    fn discovers_games_in_every_library() {
        let dir = TempDir::new("steam");
        let steam = dir.path().join("Steam");
        let second = dir.path().join("Second Library");
        let escaped = |path: &Path| path.to_string_lossy().replace('\\', "\\\\");
        // As Steam writes it: the first library is the Steam folder itself. One disk is not connected.
        dir.write(
            "Steam/steamapps/libraryfolders.vdf",
            format!(
                "\"libraryfolders\"\n{{\n\"0\" {{ \"path\" \"{}\" }}\n\"1\" {{ \"path\" \"{}\" }}\n\"2\" {{ \"path\" \"{}\" }}\n}}\n",
                escaped(&steam),
                escaped(&second),
                escaped(&dir.path().join("not connected"))
            ),
        );
        dir.write("Steam/steamapps/appmanifest_10.acf", manifest(10, "Hollow Knight", "Hollow Knight", 4));
        dir.write("Steam/steamapps/appmanifest_228980.acf", manifest(228_980, "Steamworks Common Redistributables", "Steamworks Shared", 4));
        dir.write("Steam/steamapps/appmanifest_11.acf", manifest(11, "Still Downloading", "x", 1026));
        dir.write("Steam/steamapps/appmanifest_12.acf", "\"AppState\" {");
        dir.write("Steam/steamapps/notes.txt", "ignored");
        dir.write("Steam/appcache/librarycache/10_icon.jpg", b"x");
        dir.write("Second Library/steamapps/appmanifest_20.acf", manifest(20, "Portal", "Portal", 4));
        dir.write("Second Library/steamapps/common/Portal/Portal.app/Contents/Info.plist", b"x");

        let mut report = LauncherReport::new(Launcher::Steam);
        let mut games = discover_in(&steam, &mut report, true);
        games.sort_by(|a, b| a.id.cmp(&b.id));
        assert_eq!(games.iter().map(|g| (g.id.as_str(), g.name.as_str())).collect::<Vec<_>>(), [
            ("steam:10", "Hollow Knight"),
            ("steam:20", "Portal")
        ]);
        assert_eq!(report.skipped, 2);
        assert_eq!(report.warnings.len(), 1, "{:?}", report.warnings);
        assert!(report.warnings[0].contains("appmanifest_12.acf"), "{:?}", report.warnings);

        let (knight, portal) = (&games[0], &games[1]);
        assert_eq!(knight.install_dir, Some(steam.join("steamapps").join("common").join("Hollow Knight")));
        assert_eq!(knight.icon, Some(steam.join("appcache").join("librarycache").join("10_icon.jpg")));
        assert_eq!(knight.exe, None, "nothing on the disk");
        // On a Mac the game's app is found, and its icon is the better one.
        let app = second.join("steamapps").join("common").join("Portal").join("Portal.app");
        assert_eq!(portal.exe, cfg!(target_os = "macos").then(|| app.clone()));
        assert_eq!(portal.icon, portal.exe);
        assert_eq!(portal.launch, "steam://rungameid/20");
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn mac_libraries() {
        let text = "\"libraryfolders\" {\n\"0\" { \"path\" \"/Users/frodo/Library/Application Support/Steam\" }\n\"1\" { \"path\" \"/Volumes/Games/SteamLibrary\" } }";
        assert_eq!(parse_library_folders(text).unwrap(), [
            PathBuf::from("/Users/frodo/Library/Application Support/Steam"),
            PathBuf::from("/Volumes/Games/SteamLibrary")
        ]);
        assert!(same_path(Path::new("/Volumes/Games/"), Path::new("/volumes/games")));
        assert!(!same_path(Path::new("/Volumes/Games"), Path::new("/Volumes/Games2")));
    }
}
