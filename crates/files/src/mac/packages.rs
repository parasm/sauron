//! Packages: folders the Finder shows as one file, such as apps and photo libraries. The index does
//! the same. Their insides are of no interest, there can be a lot of them, and opening some of them
//! (the Photos library) makes macOS ask the user for permission.

use std::collections::HashMap;
use std::sync::{LazyLock, Mutex};

use objc2::rc::autoreleasepool;
use objc2_foundation::NSString;
use objc2_uniform_type_identifiers::{UTType, UTTypePackage};

/// Known extensions, also when the app they belong to isn't installed. macOS adds the types that the
/// installed apps declare. Some of these are plain folders to the Finder (`.framework`,
/// `.xcassets`), but are just as much one thing.
const EXTENSIONS: &[&str] = &[
    // Apps, plug-ins and code
    "app", "appex", "bundle", "framework", "xcframework", "kext", "dext", "systemextension", "plugin", "xpc", "prefpane",
    "qlgenerator", "mdimporter", "saver", "service", "component", "vst", "vst3", "aaxplugin", "clap", "action", "workflow",
    "scptd", "safariextension", "wdgt", "pkg", "mpkg",
    // Media libraries and projects
    "photoslibrary", "photolibrary", "migratedphotolibrary", "aplibrary", "photoboothlibrary", "musiclibrary", "tvlibrary",
    "imovielibrary", "imovieproject", "theater", "fcpbundle", "fcpxmld", "band", "logicx", "lrdata", "lrlibrary",
    "cocatalog", "cosessiondb",
    // Development
    "xcodeproj", "xcworkspace", "xcarchive", "xcassets", "xcdatamodeld", "xcresult", "xctoolchain", "playground",
    "playgroundbook", "docc", "doccarchive", "docset", "dsym", "storyboardc", "tmbundle",
    // Documents
    "rtfd", "pages", "numbers", "key", "textbundle", "scriv", "oo3", "ooutline", "graffle", "omnifocus", "epub", "abbu",
    "download",
    // Disk images and virtual machines
    "sparsebundle", "backupbundle", "pvm", "utm", "vmwarevm",
];

/// The answers of macOS, by lowercase extension.
static DECLARED: LazyLock<Mutex<HashMap<String, bool>>> = LazyLock::new(Mutex::default);
/// Folder names can end in anything; don't collect answers without limit.
const DECLARED_CAP: usize = 4096;

/// Whether a *folder* with this name is a package.
pub(crate) fn is_package(name: &str) -> bool {
    // The one well-known package that has no extension.
    if name == "Photo Booth Library" {
        return true;
    }
    let Some((stem, extension)) = name.rsplit_once('.') else { return false };
    // An extension has no spaces, and `.app` alone is a hidden folder.
    if stem.is_empty() || extension.is_empty() || !extension.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-') {
        return false;
    }
    let extension = extension.to_ascii_lowercase();
    if EXTENSIONS.contains(&extension.as_str()) {
        return true;
    }
    if let Some(&known) = lock().get(&extension) {
        return known;
    }
    let declared = is_declared(&extension);
    let mut answers = lock();
    if answers.len() >= DECLARED_CAP {
        answers.clear();
    }
    answers.insert(extension, declared);
    declared
}

fn lock() -> std::sync::MutexGuard<'static, HashMap<String, bool>> {
    DECLARED.lock().unwrap_or_else(|e| e.into_inner())
}

/// Whether macOS or an installed app declares a package type with this extension.
fn is_declared(extension: &str) -> bool {
    autoreleasepool(|_| {
        // SAFETY: a constant object exported by UniformTypeIdentifiers.
        let package = unsafe { UTTypePackage };
        // For unknown extensions macOS makes up a type that conforms to whatever was asked for.
        UTType::typeWithFilenameExtension_conformingToType(&NSString::from_str(extension), package)
            .is_some_and(|t| t.isDeclared())
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn packages_by_name() {
        for name in [
            "Safari.app", "SAFARI.APP", "Photos Library.photoslibrary", "Music Library.musiclibrary", "Foo.framework",
            "Sauron.xcodeproj", "Letter.pages", "Notes.rtfd", "a.b.bundle", "Photo Booth Library",
        ] {
            assert!(is_package(name), "{name}");
        }
        for name in ["Documents", ".app", "app", "v1.2", "com.example.tool", "Mr. Smith", "Vol. 2 app", "x.", "archive.d", "a.txt"] {
            assert!(!is_package(name), "{name}");
        }
    }

    #[test]
    fn macos_knows_further_types() {
        assert!(is_declared("app") && is_declared("rtfd"), "types macOS declares itself");
        assert!(!is_declared("txt") && !is_declared("pdf"), "files, not packages");
        assert!(!is_declared("sauron-unknown-type"));
        assert!(!is_package("x.sauron-unknown-type"));
        assert_eq!(lock().get("sauron-unknown-type"), Some(&false), "remembered");
    }

    #[test]
    fn the_list_is_lowercase_and_has_no_duplicates() {
        for (i, e) in EXTENSIONS.iter().enumerate() {
            assert_eq!(*e, e.to_ascii_lowercase());
            assert!(!EXTENSIONS[..i].contains(e), "{e} twice");
        }
    }
}
