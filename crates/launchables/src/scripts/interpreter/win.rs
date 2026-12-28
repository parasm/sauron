//! Locating interpreters on Windows: `PATH` from the registry, Git for Windows, WSL.

use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use windows::Win32::System::Registry::HKEY_LOCAL_MACHINE;

use super::{Interpreter, Invocation, wsl_path};
use crate::win::{fresh_path, reg_string};

/// Resolves the program to launch for `script`. Lookups on `PATH` are cached for
/// a short while so repeated runs do not stat dozens of directories.
pub(super) fn invocation(interpreter: Interpreter, script: &Path) -> Result<Invocation, String> {
    let script_str = script.to_string_lossy().into_owned();
    let ok = |program: PathBuf, args: &[&str], script: String| {
        Ok(Invocation { program, args: args.iter().map(|s| (*s).to_owned()).collect(), script })
    };
    match interpreter {
        Interpreter::PowerShell => {
            let program = find_program("pwsh.exe").unwrap_or_else(|| system32("WindowsPowerShell\\v1.0\\powershell.exe"));
            ok(program, &["-NoProfile", "-NonInteractive", "-ExecutionPolicy", "Bypass", "-File"], script_str)
        }
        Interpreter::Cmd => ok(system32("cmd.exe"), &["/d", "/c"], script_str),
        Interpreter::Python => {
            if let Some(py) = find_program("py.exe") {
                ok(py, &["-3"], script_str)
            } else if let Some(python) = find_program("python.exe").or_else(|| find_program("python3.exe")) {
                ok(python, &[], script_str)
            } else {
                Err("Python is not installed (no `py.exe` or `python.exe` on PATH)".to_owned())
            }
        }
        Interpreter::Node => match find_program("node.exe") {
            Some(node) => ok(node, &[], script_str),
            None => Err("Node.js is not installed (no `node.exe` on PATH)".to_owned()),
        },
        Interpreter::Bash => {
            if let Some(bash) = git_bash() {
                ok(bash, &[], script_str)
            } else if let Some(wsl) = find_program("wsl.exe") {
                let posix = wsl_path(script).ok_or_else(|| format!("cannot convert {script_str} to a WSL path"))?;
                ok(wsl, &["--exec", "bash"], posix)
            } else {
                Err("no Bash found (install Git for Windows or WSL)".to_owned())
            }
        }
        // `Interpreter::for_path` never picks these on Windows.
        Interpreter::Ruby | Interpreter::Swift | Interpreter::AppleScript | Interpreter::Shebang => {
            Err(format!("{} scripts only run on macOS", interpreter.display_name()))
        }
    }
}

/// Whether scripts of this kind can run on this system at all. A missing Python or Node
/// doesn't count: that is worth telling the user when they run the script.
pub(super) fn runs_here(_interpreter: Interpreter) -> bool {
    true
}

fn system32(relative: &str) -> PathBuf {
    let root = std::env::var_os("SystemRoot").map(PathBuf::from).unwrap_or_else(|| PathBuf::from("C:\\Windows"));
    root.join("System32").join(relative)
}

/// Git for Windows' `bash.exe`, via the registry install path, the Git on `PATH`, or
/// the default install folders. `C:\Windows\System32\bash.exe` is WSL, not Git, so a
/// plain `PATH` lookup for `bash.exe` is not used.
fn git_bash() -> Option<PathBuf> {
    let mut roots: Vec<PathBuf> = Vec::new();
    for root in [HKEY_LOCAL_MACHINE, windows::Win32::System::Registry::HKEY_CURRENT_USER] {
        if let Some(p) = reg_string(root, "SOFTWARE\\GitForWindows", "InstallPath") {
            roots.push(PathBuf::from(p));
        }
    }
    if let Some(git) = find_program("git.exe") {
        // <root>\cmd\git.exe or <root>\bin\git.exe or <root>\mingw64\bin\git.exe
        for ancestor in git.ancestors().skip(1).take(3) {
            roots.push(ancestor.to_path_buf());
        }
    }
    for var in ["ProgramFiles", "ProgramFiles(x86)", "LOCALAPPDATA"] {
        if let Some(base) = std::env::var_os(var).map(PathBuf::from) {
            roots.push(base.join("Git"));
            roots.push(base.join("Programs").join("Git"));
        }
    }
    roots.into_iter().map(|r| r.join("bin").join("bash.exe")).find(|p| p.is_file())
}

struct PathCache {
    taken: Instant,
    entries: Vec<PathBuf>,
}

static PATH_CACHE: OnceLock<Mutex<Option<PathCache>>> = OnceLock::new();
const PATH_CACHE_TTL: Duration = Duration::from_secs(30);

/// Directories to search, from the registry `PATH` (so newly installed tools are
/// found without restarting the launcher), refreshed every 30 seconds.
fn path_dirs() -> Vec<PathBuf> {
    let cache = PATH_CACHE.get_or_init(|| Mutex::new(None));
    let mut guard = crate::util::lock(cache);
    if let Some(c) = guard.as_ref()
        && c.taken.elapsed() < PATH_CACHE_TTL
    {
        return c.entries.clone();
    }
    let entries: Vec<PathBuf> = std::env::split_paths(&fresh_path()).filter(|p| !p.as_os_str().is_empty()).collect();
    *guard = Some(PathCache { taken: Instant::now(), entries: entries.clone() });
    entries
}

/// Finds `name` (with extension) on `PATH`.
fn find_program(name: &str) -> Option<PathBuf> {
    path_dirs().into_iter().map(|d| d.join(name)).find(|p| p.is_file())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cmd_and_powershell_always_resolve() {
        let cmd = Interpreter::Cmd.invocation(Path::new(r"C:\x\a.bat")).unwrap();
        assert!(cmd.program.is_file(), "{:?}", cmd.program);
        assert_eq!(cmd.args, ["/d", "/c"]);
        let ps = Interpreter::PowerShell.invocation(Path::new(r"C:\x\a.ps1")).unwrap();
        assert!(ps.program.is_file(), "{:?}", ps.program);
        assert_eq!(ps.args.last().map(String::as_str), Some("-File"));
        assert_eq!(ps.script, r"C:\x\a.ps1");
    }

    #[test]
    fn mac_only_kinds_say_so() {
        let error = Interpreter::AppleScript.invocation(Path::new(r"C:\x\a.applescript")).unwrap_err();
        assert_eq!(error, "AppleScript scripts only run on macOS");
    }

    #[test]
    fn path_lookup_finds_system_tools() {
        assert!(find_program("cmd.exe").is_some());
        assert!(find_program("definitely-not-installed-xyz.exe").is_none());
        // Second call hits the cache and must agree.
        assert_eq!(find_program("cmd.exe"), find_program("cmd.exe"));
    }
}
