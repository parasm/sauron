//! Opening things the way Finder would, through `/usr/bin/open`. Each launch runs on a
//! short-lived thread so a slow handler never freezes the Eye.

use std::path::Path;
use std::process::{Command, Stdio};

use super::Problem;

fn run_open(args: Vec<String>, text_fallback: Option<String>) {
    let _ = std::thread::Builder::new().name("sauron-launch".into()).spawn(move || {
        let Err(e) = open_blocking(&args) else { return };
        log::warn!("open {args:?} failed: {e}");
        // Files without an association (e.g. .toml) fall back to the default text editor.
        if let Some(file) = text_fallback {
            match open_blocking(&["-t".into(), file]) {
                Ok(()) => return,
                Err(e) => log::warn!("open -t failed: {e}"),
            }
        }
        super::report(Problem::Failed(explain(args.last().map_or("", String::as_str), &e)));
    });
}

/// What `open` says, for people. It doesn't show anything itself.
fn explain(target: &str, error: &str) -> String {
    let name = match target.split_once("://") {
        Some((scheme, _)) => format!("{scheme}: links"),
        None => Path::new(target).file_name().map_or_else(|| target.to_owned(), |n| n.to_string_lossy().into_owned()),
    };
    if error.contains("No application knows") || error.contains("-10814") {
        format!("No app is installed that opens {name}")
    } else if ["does not exist", "Unable to find application", "Code=260 "].iter().any(|s| error.contains(s)) {
        format!("{name} isn't there any more")
    } else {
        let reason: String = error.lines().next().unwrap_or("unknown reason").chars().take(120).collect();
        format!("Couldn't open {name}: {reason}")
    }
}

fn open_blocking(args: &[String]) -> Result<(), String> {
    let out = Command::new("/usr/bin/open").args(args).stdin(Stdio::null()).output().map_err(|e| e.to_string())?;
    if out.status.success() { Ok(()) } else { Err(String::from_utf8_lossy(&out.stderr).trim().to_owned()) }
}

/// What `open` gets for a target: links as they are, paths absolute with `~` and `$VAR` expanded.
/// Never something `open` could read as an option.
fn resolve(target: &str) -> Option<String> {
    // Something Sauron found, rather than something typed: a name may end in a space or contain a `$`.
    if target.starts_with('/') && Path::new(target).exists() {
        return Some(target.to_owned());
    }
    let target = target.trim();
    let is_link = target
        .split_once(':')
        .is_some_and(|(scheme, _)| scheme.starts_with(|c: char| c.is_ascii_alphabetic()) && scheme.chars().all(|c| c.is_ascii_alphanumeric() || "+-.".contains(c)));
    if is_link {
        return Some(target.to_owned());
    }
    let path = crate::providers::web::expand_env(target);
    path.starts_with('/').then_some(path)
}

pub fn open(target: &str) {
    let Some(target) = resolve(target) else {
        log::warn!("not a link or an absolute path: {target:?}");
        return;
    };
    let path = Path::new(&target);
    let fallback = path.is_file().then(|| target.clone());
    run_open(vec![target], fallback);
}

/// Opens a script to change it. Never runs it, which is what Terminal does with a script it opens.
pub fn edit(path: &str) {
    // Script Editor, since compiled scripts aren't text.
    let is_applescript = Path::new(path).extension().is_some_and(|e| e.eq_ignore_ascii_case("scpt") || e.eq_ignore_ascii_case("applescript"));
    let mut args = vec![path.to_owned()];
    if !is_applescript {
        args.insert(0, "-t".into());
    }
    run_open(args, None);
}

/// There is no "run as administrator" on macOS; the app never offers it.
pub fn run_as_admin(target: &str) {
    log::warn!("run as administrator isn't available on macOS: {target:?}");
}

/// Launches an app by its bundle path.
pub fn launch_app(app_id: &str) {
    run_open(vec!["-a".into(), app_id.to_owned()], None);
}

pub fn reveal(path: &str) {
    run_open(vec!["-R".into(), path.to_owned()], None);
}

/// Opens a Terminal window in `dir`.
pub fn open_terminal(dir: &Path) {
    run_open(vec!["-b".into(), "com.apple.Terminal".into(), dir.to_string_lossy().into_owned()], None);
}

#[cfg(test)]
mod tests {
    use super::{explain, resolve};

    #[test]
    fn exact_paths_stay_as_they_are() {
        let dir = std::env::temp_dir().join(format!("sauron-shell-{} ", std::process::id()));
        let file = dir.join("$HOME notes.txt");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(&file, "").unwrap();
        for path in [&dir, &file] {
            assert_eq!(resolve(path.to_str().unwrap()).as_deref(), path.to_str());
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn failures_in_plain_words() {
        // As `open` of macOS 15 puts it.
        let e = "No application knows how to open URL steam://run/1 (Error Domain=NSOSStatusErrorDomain Code=-10814";
        assert_eq!(explain("steam://run/1", e), "No app is installed that opens steam: links");
        assert_eq!(explain("/tmp/Gone", "The file /tmp/Gone does not exist."), "Gone isn't there any more");
        let e = "The application /tmp/Gone.app cannot be opened for an unexpected reason, error=Error Domain=NSCocoaErrorDomain Code=260 \"The file…";
        assert_eq!(explain("/tmp/Gone.app", e), "Gone.app isn't there any more");
        assert_eq!(explain("/tmp/a.txt", "strange\nthings"), "Couldn't open a.txt: strange");
    }

    #[test]
    fn targets() {
        let home = std::env::var("HOME").unwrap();
        assert_eq!(resolve("https://example.org/a b").as_deref(), Some("https://example.org/a b"));
        assert_eq!(resolve("steam://rungameid/1").as_deref(), Some("steam://rungameid/1"));
        assert_eq!(resolve("x-apple.systempreferences:com.apple.x?y").as_deref(), Some("x-apple.systempreferences:com.apple.x?y"));
        assert_eq!(resolve("~/.Trash").unwrap(), format!("{home}/.Trash"));
        assert_eq!(resolve("/tmp/a:b").as_deref(), Some("/tmp/a:b"));
        assert_eq!(resolve("--args"), None);
        assert_eq!(resolve("-W:x"), None);
        assert_eq!(resolve("relative/path"), None);
    }
}
