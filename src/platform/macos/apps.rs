//! Installed applications: the bundles in the Applications folders.

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use objc2_foundation::{NSDictionary, NSFileManager, NSNumber, NSString, NSURL};

use crate::platform::apps::AppEntry;

/// What the icon of an entry is loaded from: its bundle.
pub type Handle = PathBuf;

/// (folder, how many folder levels below it to look into).
fn folders() -> Vec<(PathBuf, usize)> {
    let mut dirs: Vec<(PathBuf, usize)> = vec![
        ("/Applications".into(), 3),
        ("/System/Applications".into(), 1),
        ("/System/Library/CoreServices/Applications".into(), 0),
    ];
    if let Some(home) = std::env::var_os("HOME") {
        dirs.push((PathBuf::from(home).join("Applications"), 3));
    }
    dirs
}

/// Installed apps, one entry per bundle.
pub fn enumerate() -> Vec<(AppEntry, Handle)> {
    let mut bundles = Vec::new();
    for (dir, depth) in folders() {
        collect(&dir, depth, &mut bundles);
    }
    bundles.push("/System/Library/CoreServices/Finder.app".into());
    let mut seen = HashSet::new();
    bundles
        .into_iter()
        .filter(|path| seen.insert(path.canonicalize().unwrap_or_else(|_| path.clone())))
        .filter_map(|path| Some((entry(&path)?, path)))
        .collect()
}

/// Bundles in `dir` and its subfolders. Never looks inside a bundle.
fn collect(dir: &Path, depth: usize, out: &mut Vec<PathBuf>) {
    let Ok(entries) = std::fs::read_dir(dir) else { return };
    for e in entries.flatten() {
        let path = e.path();
        if e.file_name().to_string_lossy().starts_with('.') || !path.is_dir() {
            continue;
        }
        match path.extension() {
            Some(ext) if ext.eq_ignore_ascii_case("app") => out.push(path),
            // Other packages (.bundle, .framework, .localized folders are fine to enter).
            Some(ext) if ["bundle", "framework", "plugin", "appex"].iter().any(|x| ext.eq_ignore_ascii_case(x)) => {}
            _ if depth > 0 => collect(&path, depth - 1, out),
            _ => {}
        }
    }
}

fn strip_app(name: &str) -> &str {
    match name.len().checked_sub(4).and_then(|i| name.split_at_checked(i)) {
        Some((stem, ext)) if ext.eq_ignore_ascii_case(".app") && !stem.is_empty() => stem,
        _ => name,
    }
}

fn entry(bundle: &Path) -> Option<AppEntry> {
    let path = bundle.to_str()?;
    let info = Info::read(&bundle.join("Contents/Info.plist"));
    if let Some(info) = &info
        && (info.flag("LSBackgroundOnly") || info.text("CFBundleIdentifier").as_deref() == Some(super::BUNDLE_ID))
    {
        return None;
    }
    if info.as_ref().is_some_and(|i| is_steam_shortcut(bundle, i)) {
        return None; // the game is listed already
    }
    // The localised name, as Finder shows it.
    let shown = NSFileManager::defaultManager().displayNameAtPath(&NSString::from_str(path)).to_string();
    let name = strip_app(&shown).to_owned();
    let mut aliases: Vec<String> = Vec::new();
    let file = bundle.file_name().map(|f| strip_app(&f.to_string_lossy()).to_owned());
    let keys = ["CFBundleDisplayName", "CFBundleName", "CFBundleExecutable"];
    for other in file.into_iter().chain(info.iter().flat_map(|i| keys.iter().filter_map(|k| i.text(k)))) {
        let known = |a: &str| a.eq_ignore_ascii_case(&other);
        if says_something(&other) && !known(&name) && !aliases.iter().any(|a| known(a)) {
            aliases.push(other);
        }
    }
    Some(AppEntry { name, app_id: path.to_owned(), target: Some(path.to_owned()), aliases })
}

/// Steam puts games on the desktop or in ~/Applications as an "app" that is only a script.
fn is_steam_shortcut(bundle: &Path, info: &Info) -> bool {
    if info.text("CFBundleIdentifier").is_some() {
        return false;
    }
    let Some(script) = info.text("CFBundleExecutable").filter(|name| name == "run.sh") else { return false };
    std::fs::read_to_string(bundle.join("Contents/MacOS").join(script)).is_ok_and(|text| text.contains("steam://run"))
}

/// Whether people might type this name: not `app`, `run.sh` or `com.docker.backend`.
fn says_something(name: &str) -> bool {
    const GENERIC: &[&str] = &["electron", "app", "applet", "launcher", "app_mode_loader", "main", "run"];
    !name.is_empty() && !GENERIC.contains(&name.to_lowercase().as_str()) && !name.ends_with(".sh") && name.matches('.').count() < 2
}

struct Info(objc2::rc::Retained<NSDictionary<NSString>>);

impl Info {
    fn read(plist: &Path) -> Option<Self> {
        let url = NSURL::from_file_path(plist)?;
        // SAFETY: property list dictionaries always have string keys.
        unsafe { NSDictionary::dictionaryWithContentsOfURL_error(&url) }.ok().map(Self)
    }

    fn text(&self, key: &str) -> Option<String> {
        self.0.objectForKey(&NSString::from_str(key))?.downcast_ref::<NSString>().map(|s| s.to_string())
    }

    /// `true`, `1` or `"1"`.
    fn flag(&self, key: &str) -> bool {
        self.0.objectForKey(&NSString::from_str(key)).is_some_and(|v| {
            v.downcast_ref::<NSNumber>().is_some_and(|n| n.as_bool())
                || v.downcast_ref::<NSString>().is_some_and(|s| matches!(s.to_string().to_lowercase().as_str(), "1" | "yes" | "true"))
        })
    }
}

/// The app's icon as straight-alpha RGBA.
pub fn icon_rgba(bundle: &Handle, size: i32) -> Option<(usize, usize, Vec<u8>)> {
    icon_for_path(bundle, size)
}

/// Icon of any file (scripts, game shortcuts, documents).
pub fn icon_for_path(path: &Path, size: i32) -> Option<(usize, usize, Vec<u8>)> {
    let (w, h, rgba) = sauron_mac::image::icon_for_path(path, size.max(1) as u32)?;
    Some((w as usize, h as usize, rgba))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strips_the_extension() {
        assert_eq!(strip_app("Notes.app"), "Notes");
        assert_eq!(strip_app("zoom.us.APP"), "zoom.us");
        assert_eq!(strip_app("Écran"), "Écran");
        assert_eq!(strip_app(".app"), ".app");
    }

    #[test]
    fn aliases_are_names_people_type() {
        for name in ["Code", "iTerm2", "zoom.us", "VoiceMemos"] {
            assert!(says_something(name), "{name}");
        }
        for name in ["", "app", "Electron", "run.sh", "com.docker.backend"] {
            assert!(!says_something(name), "{name}");
        }
    }

    #[test]
    fn games_of_steam_are_not_listed_twice() {
        let dir = std::env::temp_dir().join(format!("sauron-apps-{}", std::process::id()));
        let bundle = |name: &str, script: &str| {
            let contents = dir.join(name).join("Contents");
            std::fs::create_dir_all(contents.join("MacOS")).unwrap();
            std::fs::write(contents.join("MacOS/run.sh"), script).unwrap();
            let plist = r#"<plist version="1.0"><dict><key>CFBundleExecutable</key><string>run.sh</string></dict></plist>"#;
            std::fs::write(contents.join("Info.plist"), plist).unwrap();
            dir.join(name)
        };
        assert!(entry(&bundle("Hades.app", "#!/bin/bash\nopen steam://run/1145350\n")).is_none());
        assert!(entry(&bundle("My Tool.app", "#!/bin/bash\necho hello\n")).is_some());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn finds_the_system_apps() {
        let t = std::time::Instant::now();
        let apps = enumerate();
        eprintln!("{} apps in {:?}", apps.len(), t.elapsed());
        for path in [
            "/System/Applications/Calculator.app",
            "/System/Applications/Utilities/Terminal.app",
            "/System/Library/CoreServices/Finder.app",
            "/Applications/Safari.app",
        ] {
            assert!(apps.iter().any(|(a, _)| a.app_id == path), "{path}");
        }
        assert!(apps.iter().all(|(a, _)| !a.name.is_empty() && !a.name.ends_with(".app")));
        let paths: HashSet<_> = apps.iter().map(|(a, _)| &a.app_id).collect();
        assert_eq!(paths.len(), apps.len(), "duplicates");
    }

    #[test]
    fn icons_load() {
        let (w, h, rgba) = icon_rgba(&"/System/Applications/Calculator.app".into(), 64).unwrap();
        assert_eq!((w, h, rgba.len()), (64, 64, 64 * 64 * 4));
        assert!(rgba.chunks(4).any(|p| p[3] > 0));
    }
}
