//! Thin macOS helpers: the `PATH` a terminal would have, output decoding, hidden files.

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Condvar, Mutex};
use std::time::Duration;

use crate::util::{lock, merge_lists};

/// How long the login shell may take to tell its `PATH`. Slow setups (version managers,
/// prompts) need a second or two; one that waits for input never answers.
const SHELL_TIMEOUT: Duration = Duration::from_secs(5);

/// The `PATH` `launchd` gives to apps started from Finder.
const SYSTEM_DIRS: [&str; 4] = ["/usr/bin", "/bin", "/usr/sbin", "/sbin"];

/// Printed around the login shell's answer, because start-up files like to print things too.
const MARK: &str = "__SAURON_PATH__";

/// Captured output is UTF-8 on macOS; anything else becomes `U+FFFD`.
pub(crate) fn decode_output(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

/// `PATH` as the user's terminal has it. An app started from Finder only gets
/// [`SYSTEM_DIRS`], where neither Homebrew nor any version manager lives.
///
/// Never waits: until the login shell has answered (see [`settle_path`]; the first call asks),
/// this is our own `PATH` plus the usual places for tools.
pub(crate) fn fresh_path() -> OsString {
    let login = LOGIN_PATH.get();
    if login.is_none() {
        LOGIN_PATH.ask();
    }
    let own = std::env::var("PATH").unwrap_or_default();
    let home = std::env::home_dir().unwrap_or_default();
    combined_path(login.flatten().as_deref(), &own, &home).into()
}

/// Waits until the login shell's `PATH` is known, or known to be unavailable: [`SHELL_TIMEOUT`]
/// and about 2 seconds of clean-up at worst, the first time only. For worker threads.
pub(crate) fn settle_path() {
    LOGIN_PATH.ask();
    LOGIN_PATH.wait();
}

/// Puts the lists in order of trust: the login shell's, our own, then the usual places. While
/// the shell hasn't answered and our own list is just the system's, the usual places go first,
/// as Homebrew's setup does it: a `python3` people installed is the one they want.
fn combined_path(login: Option<&str>, own: &str, home: &Path) -> String {
    let home = home.to_string_lossy();
    let mut usual = vec!["/opt/homebrew/bin".to_owned(), "/usr/local/bin".to_owned()];
    if home.starts_with('/') {
        usual.extend([format!("{home}/.local/bin"), format!("{home}/.cargo/bin")]);
    }
    let usual = usual.join(":");
    let system = SYSTEM_DIRS.join(":");
    let own_is_bare = own.split(':').all(|dir| dir.is_empty() || SYSTEM_DIRS.contains(&dir));
    let lists = match login {
        Some(login) => [login, own, &usual, &system],
        None if own_is_bare => [&usual, own, &system, ""],
        None => [own, &usual, &system, ""],
    };
    let merged = merge_lists(&lists, ':', |dir| dir.trim_end_matches('/').to_owned());
    // Relative entries would make it matter which folder a script runs in.
    merged.split(':').filter(|dir| dir.starts_with('/')).collect::<Vec<_>>().join(":")
}

static LOGIN_PATH: LoginPath = LoginPath { state: Mutex::new(Answer::NotAsked), changed: Condvar::new() };

/// The login shell's `PATH`, asked for once per run of the app.
struct LoginPath {
    state: Mutex<Answer>,
    changed: Condvar,
}

enum Answer {
    NotAsked,
    Asked,
    /// `None`: the shell didn't answer.
    Known(Option<String>),
}

impl LoginPath {
    /// `None` while there is no answer yet.
    fn get(&self) -> Option<Option<String>> {
        match &*lock(&self.state) {
            Answer::Known(path) => Some(path.clone()),
            Answer::NotAsked | Answer::Asked => None,
        }
    }

    /// Asks the shell on a thread of its own, unless that has happened already.
    fn ask(&'static self) {
        let mut state = lock(&self.state);
        if !matches!(*state, Answer::NotAsked) {
            return;
        }
        *state = Answer::Asked;
        let asking = std::thread::Builder::new().name("sauron-login-path".into()).spawn(|| {
            let answer = login_shell().and_then(|shell| ask_shell(&shell, &[], SHELL_TIMEOUT));
            *lock(&self.state) = Answer::Known(answer);
            self.changed.notify_all();
        });
        if let Err(e) = asking {
            log::warn!("cannot ask the login shell for its PATH: {e}");
            *state = Answer::Known(None);
            self.changed.notify_all();
        }
    }

    fn wait(&self) {
        let state = lock(&self.state);
        drop(self.changed.wait_while(state, |s| matches!(s, Answer::Asked)).unwrap_or_else(|e| e.into_inner()));
    }
}

/// The user's shell; macOS sets `SHELL` for apps too. Unit tests get none: they must not run
/// the start-up files of whoever runs them.
fn login_shell() -> Option<PathBuf> {
    if cfg!(test) {
        return None;
    }
    let shell = std::env::var_os("SHELL").map(PathBuf::from).filter(|p| p.is_absolute() && p.is_file());
    Some(shell.unwrap_or_else(|| PathBuf::from("/bin/zsh")))
}

/// Starts `shell` as an interactive login shell, so that it reads every start-up file a
/// terminal would make it read, and returns the `PATH` it ends up with. `None` when it fails or
/// takes too long. Blocks.
fn ask_shell(shell: &Path, env: &[(&str, &Path)], timeout: Duration) -> Option<String> {
    let mut command = Command::new(shell);
    command
        // `printenv` instead of `$PATH`: that is a list in fish, and spelled `$env.PATH` in Nushell.
        .args(["-l", "-i", "-c", &format!("echo {MARK}; /usr/bin/printenv PATH; echo {MARK}")])
        .current_dir(std::env::home_dir().filter(|home| home.is_dir()).unwrap_or_else(|| PathBuf::from("/")))
        // For start-up files that want to do less when nobody is watching...
        .env("SAURON_RESOLVING_ENVIRONMENT", "1")
        .env("TERM", "dumb")
        // ...and against the common reasons for one to wait forever or go online.
        .env("DISABLE_AUTO_UPDATE", "true")
        .env("ZSH_DISABLE_COMPFIX", "true")
        .env("ZSH_TMUX_AUTOSTART", "false")
        .env("ZSH_TMUX_AUTOSTARTED", "true")
        .envs(env.iter().copied());
    let result = match crate::scripts::start(command, "login shell", timeout, None) {
        Ok(handle) => handle.wait(),
        Err(e) => {
            log::warn!("cannot start {} to ask for its PATH: {e}", shell.display());
            return None;
        }
    };
    let path = parse_answer(&result.stdout);
    match &path {
        Some(_) => log::debug!("{} told its PATH in {:?}", shell.display(), result.duration),
        None => log::warn!(
            "{} did not tell its PATH ({}); scripts may not find every tool",
            shell.display(),
            result.error_line().unwrap_or_else(|| "no answer".to_owned())
        ),
    }
    path
}

/// The text between the last two marks, if it looks like a `PATH`.
fn parse_answer(output: &str) -> Option<String> {
    let (before, _) = output.rsplit_once(MARK)?;
    let (_, answer) = before.rsplit_once(MARK)?;
    let answer = answer.trim();
    (answer.starts_with('/') && !answer.contains(['\n', '\0'])).then(|| answer.to_owned())
}

/// Tells programs to read and write UTF-8, as Terminal does. Apps have no locale set, and
/// without one Ruby, Perl and others treat text as ASCII. A locale the user did set stays.
pub(crate) fn prepare_environment(command: &mut Command) {
    let is_set = |name: &str| std::env::var_os(name).is_some_and(|value| !value.is_empty());
    if !["LC_ALL", "LC_CTYPE", "LANG"].into_iter().any(is_set) {
        // Character set only: dates, numbers and messages stay as they are.
        command.env("LC_CTYPE", "en_US.UTF-8");
    }
}

/// A directory entry's metadata, or `None` when it is hidden, can't be read or is neither a
/// file nor a folder. Follows symbolic links, which people use to keep scripts in a repository.
pub(crate) fn visible_metadata(entry: &std::fs::DirEntry) -> Option<std::fs::Metadata> {
    use std::os::macos::fs::MetadataExt;
    let is_hidden = |meta: &std::fs::Metadata| meta.st_flags() & libc::UF_HIDDEN != 0;
    if entry.metadata().is_ok_and(|link| is_hidden(&link)) {
        return None;
    }
    // Reading a named pipe or a device would block, so those don't count.
    std::fs::metadata(entry.path()).ok().filter(|meta| !is_hidden(meta) && (meta.is_file() || meta.is_dir()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::util::TempDir;
    use std::time::Instant;

    const PATIENT: Duration = Duration::from_secs(30);

    #[test]
    fn output_is_utf8() {
        assert_eq!(decode_output("héllo 👁".as_bytes()), "héllo 👁");
        assert_eq!(decode_output(b"caf\x82"), "caf\u{FFFD}");
    }

    #[test]
    fn puts_paths_in_order() {
        let home = Path::new("/Users/frodo");
        let usual = "/opt/homebrew/bin:/usr/local/bin:/Users/frodo/.local/bin:/Users/frodo/.cargo/bin";
        // Started from Finder, the shell has not answered yet: Homebrew first.
        assert_eq!(combined_path(None, "/usr/bin:/bin:/usr/sbin:/sbin", home), format!("{usual}:/usr/bin:/bin:/usr/sbin:/sbin"));
        assert_eq!(combined_path(None, "", home), format!("{usual}:/usr/bin:/bin:/usr/sbin:/sbin"));
        // Started from a terminal: the user's order is there already.
        assert_eq!(combined_path(None, "/x/shims:/usr/bin", home), format!("/x/shims:/usr/bin:{usual}:/bin:/usr/sbin:/sbin"));
        // The shell's order wins, and its folders are not repeated.
        assert_eq!(
            combined_path(Some("/nvm/bin:/opt/homebrew/bin/:/usr/bin"), "/usr/bin:/bin", home),
            "/nvm/bin:/opt/homebrew/bin/:/usr/bin:/bin:/usr/local/bin:/Users/frodo/.local/bin:/Users/frodo/.cargo/bin:/usr/sbin:/sbin"
        );
        // Nothing relative.
        assert_eq!(combined_path(Some(".:bin:~/x:/a"), "", Path::new("")), "/a:/opt/homebrew/bin:/usr/local/bin:/usr/bin:/bin:/usr/sbin:/sbin");
    }

    #[test]
    fn finds_the_answer_between_the_marks() {
        let answer = |text: &str| parse_answer(&text.replace('@', MARK));
        assert_eq!(answer("@\n/a:/b\n@\n").as_deref(), Some("/a:/b"));
        assert_eq!(answer("Welcome!\n\u{1b}[1m@\r\n/a b\r\n@\nbye").as_deref(), Some("/a b"));
        for nothing in ["", "/a:/b", "@\n/a", "@@", "@\nnot a path\n@", "@\n/a\n/b\n@"] {
            assert_eq!(answer(nothing), None, "{nothing:?}");
        }
    }

    #[test]
    fn asks_login_shells() {
        // Start-up files of our own, not the user's.
        let dir = TempDir::new("login-shell");
        dir.write(".zprofile", "echo 'noise from .zprofile'\nexport PATH=\"/from/zprofile:$PATH\"\n");
        dir.write(".zshrc", "[[ -n $SAURON_RESOLVING_ENVIRONMENT ]] && export PATH=\"/from/zshrc:$PATH\"\n");
        let path = ask_shell(Path::new("/bin/zsh"), &[("ZDOTDIR", dir.path())], PATIENT).unwrap();
        assert!(path.starts_with("/from/zshrc:/from/zprofile:"), "{path}");

        dir.write(".bash_profile", "PATH=\"/from/bash profile:$PATH\"\n");
        let path = ask_shell(Path::new("/bin/bash"), &[("HOME", dir.path())], PATIENT).unwrap();
        assert!(path.starts_with("/from/bash profile:"), "{path}");
    }

    #[test]
    fn gives_up_on_shells_that_do_not_answer() {
        let dir = TempDir::new("login-shell-hangs");
        dir.write(".zshrc", "while true; do sleep 31; done\n");
        let started = Instant::now();
        assert_eq!(ask_shell(Path::new("/bin/zsh"), &[("ZDOTDIR", dir.path())], Duration::from_millis(400)), None);
        assert!(started.elapsed() < Duration::from_secs(5), "{:?}", started.elapsed());
        // An interactive zsh survives the polite request to end; only the command it waits for
        // does not. So it goes on and still gives its answer.
        dir.write(".zshrc", "sleep 31\nPATH=\"/late:$PATH\"\n");
        let late = ask_shell(Path::new("/bin/zsh"), &[("ZDOTDIR", dir.path())], Duration::from_millis(400));
        assert!(late.is_some_and(|path| path.starts_with("/late:")));
        assert_eq!(ask_shell(Path::new("/usr/bin/false"), &[], PATIENT), None);
        assert_eq!(ask_shell(Path::new("/definitely/not/here"), &[], PATIENT), None);
    }

    #[test]
    fn the_answer_is_waited_for_once() {
        // Unit tests have no login shell (see `login_shell`), so the answer is "unknown".
        settle_path();
        assert_eq!(LOGIN_PATH.get(), Some(None));
        settle_path();
        let path = fresh_path().into_string().unwrap();
        assert!(path.split(':').any(|dir| dir == "/opt/homebrew/bin") && path.split(':').any(|dir| dir == "/sbin"), "{path}");
        assert!(path.split(':').all(|dir| dir.starts_with('/')), "{path}");
    }

    #[test]
    #[ignore = "runs the start-up files (.zprofile, .zshrc, …) of whoever runs the test, as opening a terminal does"]
    fn asks_the_real_login_shell() {
        let shell = std::env::var_os("SHELL").map(PathBuf::from).unwrap();
        let started = Instant::now();
        let path = ask_shell(&shell, &[], SHELL_TIMEOUT).unwrap();
        println!("{} answered in {:?}: {} folders", shell.display(), started.elapsed(), path.split(':').count());
        assert!(path.split(':').any(|dir| dir == "/usr/bin"), "{path}");
    }
}
