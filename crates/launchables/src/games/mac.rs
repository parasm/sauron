//! Where launchers keep their data on a Mac, and finding a game's app in its folder.

use std::path::{Path, PathBuf};

/// `~/Library/Application Support`.
pub(crate) fn support_dir() -> Option<PathBuf> {
    std::env::home_dir().filter(|home| home.is_absolute()).map(|home| home.join("Library").join("Application Support"))
}

/// Whether a folder is on an external or a network disk. macOS asks the user before an app may open
/// folders there; looking up where a path leads is free.
pub(crate) fn is_on_other_disk(folder: &Path) -> bool {
    let real = folder.canonicalize().unwrap_or_else(|_| folder.to_path_buf());
    ["/Volumes", "/Network", "/net"].iter().any(|disks| real.starts_with(disks))
}

/// How far below the install folder to look for the app, and in how many folders at most: some
/// games consist of tens of thousands of files.
const MAX_DEPTH: usize = 3;
const MAX_FOLDERS: usize = 100;

/// The app of the game installed in `dir`: of those closest to the top the one named like the
/// game, else one that isn't obviously something else (an uninstaller, a crash reporter).
pub(crate) fn find_app(dir: &Path, game: &str) -> Option<PathBuf> {
    let mut level = vec![dir.to_path_buf()];
    let mut folders_left = MAX_FOLDERS;
    for _ in 0..=MAX_DEPTH {
        let mut apps = Vec::new();
        let mut below = Vec::new();
        for folder in level {
            if folders_left == 0 {
                break;
            }
            folders_left -= 1;
            for entry in std::fs::read_dir(&folder).into_iter().flatten().flatten() {
                let path = entry.path();
                if entry.file_name().to_string_lossy().starts_with('.') || !entry.file_type().is_ok_and(|t| t.is_dir()) {
                    continue;
                }
                match path.extension() {
                    Some(ext) if ext.eq_ignore_ascii_case("app") => apps.push(path),
                    // Other packages hold parts of programs.
                    Some(ext) if ["framework", "bundle", "plugin", "dsym"].iter().any(|x| ext.eq_ignore_ascii_case(x)) => {}
                    _ => below.push(path),
                }
            }
        }
        if !apps.is_empty() {
            apps.sort();
            // The first of the best ones.
            return apps.into_iter().rev().max_by_key(|app| resemblance(app, dir, game));
        }
        below.sort();
        level = below;
    }
    None
}

/// How much the app looks like the game's own: 3 is certain, 0 is unlikely.
fn resemblance(app: &Path, dir: &Path, game: &str) -> u8 {
    fn plain(name: &str) -> String {
        name.chars().filter(|c| c.is_alphanumeric()).flat_map(char::to_lowercase).collect()
    }
    let stem = |path: &Path| path.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
    let app = plain(&stem(app));
    let wanted = [plain(game), plain(&dir.file_name().unwrap_or_default().to_string_lossy())];
    if wanted.contains(&app) {
        return 3;
    }
    const HELPERS: [&str; 9] = ["helper", "crash", "report", "install", "setup", "update", "server", "redist", "config"];
    if HELPERS.iter().any(|word| app.contains(word)) {
        return 0;
    }
    let related = |name: &String| !name.is_empty() && !app.is_empty() && (name.contains(&app) || app.contains(name.as_str()));
    if wanted.iter().any(related) { 2 } else { 1 }
}

/// The app an executable inside a bundle belongs to (`Game.app` for
/// `Game.app/Contents/MacOS/Game`): that is what has the icon. Other paths stay as they are.
pub(crate) fn app_of(exe: PathBuf) -> PathBuf {
    sauron_mac::process::bundle_path(&exe).unwrap_or(exe)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::util::TempDir;

    #[test]
    fn support_dir_is_in_the_library() {
        assert!(support_dir().is_some_and(|dir| dir.is_absolute() && dir.ends_with("Library/Application Support")));
    }

    #[test]
    fn other_disks_are_recognised() {
        assert!(is_on_other_disk(Path::new("/Volumes/Games that is not connected/SteamLibrary/steamapps")));
        let dir = TempDir::new("disk");
        assert!(!is_on_other_disk(dir.path()));
        assert!(!is_on_other_disk(Path::new("/Users/me/Volumes/x")));
        // A library folder may be a link to another disk.
        let link = dir.path().join("library");
        std::os::unix::fs::symlink("/Volumes", &link).unwrap();
        assert!(is_on_other_disk(&link));
    }

    #[test]
    fn finds_the_app_named_like_the_game() {
        let dir = TempDir::new("find-app");
        let game = dir.path().join("Hollow Knight");
        for name in ["Another.app", "hollow_knight.app", "Unity Crash Handler.app"] {
            std::fs::create_dir_all(game.join(name).join("Contents")).unwrap();
        }
        assert_eq!(find_app(&game, "Hollow Knight"), Some(game.join("hollow_knight.app")));
        // The folder's name is as good as the game's.
        assert_eq!(find_app(&game, "ホロウナイト"), Some(game.join("hollow_knight.app")));
        std::fs::remove_dir_all(game.join("hollow_knight.app")).unwrap();
        assert_eq!(find_app(&game, "Hollow Knight"), Some(game.join("Another.app")));
        std::fs::remove_dir_all(game.join("Another.app")).unwrap();
        assert_eq!(find_app(&game, "Hollow Knight"), Some(game.join("Unity Crash Handler.app")), "better than nothing");
    }

    #[test]
    fn looks_into_folders_but_not_into_packages() {
        let dir = TempDir::new("find-app-deep");
        let deep = dir.path().join("game/bin/osx64/dota2.app");
        std::fs::create_dir_all(deep.join("Contents/Helpers/Inner.app")).unwrap();
        std::fs::create_dir_all(dir.path().join("Some.framework/Tool.app")).unwrap();
        std::fs::create_dir_all(dir.path().join(".hidden/Secret.app")).unwrap();
        std::fs::write(dir.path().join("fake.app"), b"a file").unwrap();
        assert_eq!(find_app(dir.path(), "Dota 2"), Some(deep));
        std::fs::remove_dir_all(dir.path().join("game")).unwrap();
        assert_eq!(find_app(dir.path(), "Dota 2"), None);
        std::fs::create_dir_all(dir.path().join("a/b/c/d/TooDeep.app")).unwrap();
        assert_eq!(find_app(dir.path(), "Dota 2"), None);
        assert_eq!(find_app(&dir.path().join("missing"), "x"), None);
    }

    #[test]
    fn gives_up_on_huge_folders() {
        let dir = TempDir::new("find-app-huge");
        for i in 0..MAX_FOLDERS + 20 {
            std::fs::create_dir_all(dir.path().join(format!("{i:04}"))).unwrap();
        }
        std::fs::create_dir_all(dir.path().join("zzz/Late.app")).unwrap();
        assert_eq!(find_app(dir.path(), "x"), None);
    }

    #[test]
    fn executables_lead_to_their_app() {
        assert_eq!(app_of("/G/Fortnite/Mac/F.app/Contents/MacOS/F".into()), PathBuf::from("/G/Fortnite/Mac/F.app"));
        assert_eq!(app_of("/G/tool".into()), PathBuf::from("/G/tool"));
    }
}
