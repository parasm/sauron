//! Mapping script extensions to interpreters and locating them.

use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use windows::Win32::System::Registry::HKEY_LOCAL_MACHINE;

use crate::win::{fresh_path, reg_string};

/// The program that runs a script, chosen by file extension.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Interpreter {
    /// `.ps1` → `pwsh.exe` (PowerShell 7) when on `PATH`, else `powershell.exe` (5.1).
    PowerShell,
    /// `.bat` / `.cmd` → `cmd.exe /d /c`.
    Cmd,
    /// `.py` → `py.exe -3` (Python launcher) when available, else `python.exe`.
    Python,
    /// `.js` → `node.exe`.
    Node,
    /// `.sh` → Git for Windows `bash.exe`, else `wsl.exe bash` (with a `/mnt/<drive>/…` path).
    Bash,
}

/// A fully resolved program invocation: `program` followed by `args`, then the
/// script path (already converted for WSL), then the user's arguments.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Invocation {
    pub program: PathBuf,
    pub args: Vec<String>,
    pub script: String,
}

impl Interpreter {
    /// The interpreter for a script path, by extension (case-insensitive).
    pub fn for_path(path: &Path) -> Option<Self> {
        let ext = path.extension()?.to_str()?.to_ascii_lowercase();
        match ext.as_str() {
            "ps1" => Some(Self::PowerShell),
            "bat" | "cmd" => Some(Self::Cmd),
            "py" => Some(Self::Python),
            "js" => Some(Self::Node),
            "sh" => Some(Self::Bash),
            _ => None,
        }
    }

    /// The file extensions this interpreter handles.
    pub fn extensions(self) -> &'static [&'static str] {
        match self {
            Self::PowerShell => &["ps1"],
            Self::Cmd => &["bat", "cmd"],
            Self::Python => &["py"],
            Self::Node => &["js"],
            Self::Bash => &["sh"],
        }
    }

    /// Human-readable name, e.g. for a "missing interpreter" message.
    pub fn display_name(self) -> &'static str {
        match self {
            Self::PowerShell => "PowerShell",
            Self::Cmd => "Command Prompt",
            Self::Python => "Python",
            Self::Node => "Node.js",
            Self::Bash => "Bash",
        }
    }

    /// Resolves the program to launch for `script`. Lookups on `PATH` are cached for
    /// a short while so repeated runs do not stat dozens of directories.
    pub(crate) fn invocation(self, script: &Path) -> Result<Invocation, String> {
        let script_str = script.to_string_lossy().into_owned();
        let ok = |program: PathBuf, args: &[&str], script: String| {
            Ok(Invocation { program, args: args.iter().map(|s| (*s).to_owned()).collect(), script })
        };
        match self {
            Self::PowerShell => {
                let program = find_program("pwsh.exe").unwrap_or_else(|| system32("WindowsPowerShell\\v1.0\\powershell.exe"));
                ok(program, &["-NoProfile", "-NonInteractive", "-ExecutionPolicy", "Bypass", "-File"], script_str)
            }
            Self::Cmd => ok(system32("cmd.exe"), &["/d", "/c"], script_str),
            Self::Python => {
                if let Some(py) = find_program("py.exe") {
                    ok(py, &["-3"], script_str)
                } else if let Some(python) = find_program("python.exe").or_else(|| find_program("python3.exe")) {
                    ok(python, &[], script_str)
                } else {
                    Err("Python is not installed (no `py.exe` or `python.exe` on PATH)".to_owned())
                }
            }
            Self::Node => match find_program("node.exe") {
                Some(node) => ok(node, &[], script_str),
                None => Err("Node.js is not installed (no `node.exe` on PATH)".to_owned()),
            },
            Self::Bash => {
                if let Some(bash) = git_bash() {
                    ok(bash, &[], script_str)
                } else if let Some(wsl) = find_program("wsl.exe") {
                    let posix = wsl_path(script).ok_or_else(|| format!("cannot convert {script_str} to a WSL path"))?;
                    ok(wsl, &["--exec", "bash"], posix)
                } else {
                    Err("no Bash found (install Git for Windows or WSL)".to_owned())
                }
            }
        }
    }
}

fn system32(relative: &str) -> PathBuf {
    let root = std::env::var_os("SystemRoot").map(PathBuf::from).unwrap_or_else(|| PathBuf::from("C:\\Windows"));
    root.join("System32").join(relative)
}

/// Git for Windows' `bash.exe`, via the registry install path, the Git on `PATH`, or
/// the default install folders. `C:\Windows\System32\bash.exe` is WSL, not Git, so a
/// plain `PATH` lookup for `bash.exe` is not used.
pub(crate) fn git_bash() -> Option<PathBuf> {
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

/// `C:\Users\x\s.sh` → `/mnt/c/Users/x/s.sh`.
pub(crate) fn wsl_path(path: &Path) -> Option<String> {
    let s = path.to_string_lossy();
    let s = s.strip_prefix(r"\\?\").unwrap_or(&s);
    let bytes = s.as_bytes();
    if bytes.len() < 2 || !bytes[0].is_ascii_alphabetic() || bytes[1] != b':' {
        return None;
    }
    let drive = bytes[0].to_ascii_lowercase() as char;
    let rest = s[2..].replace('\\', "/");
    let rest = rest.trim_start_matches('/');
    Some(format!("/mnt/{drive}/{rest}"))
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
pub(crate) fn find_program(name: &str) -> Option<PathBuf> {
    path_dirs().into_iter().map(|d| d.join(name)).find(|p| p.is_file())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extensions_map_to_interpreters() {
        assert_eq!(Interpreter::for_path(Path::new("a.PS1")), Some(Interpreter::PowerShell));
        assert_eq!(Interpreter::for_path(Path::new("a.bat")), Some(Interpreter::Cmd));
        assert_eq!(Interpreter::for_path(Path::new("a.cmd")), Some(Interpreter::Cmd));
        assert_eq!(Interpreter::for_path(Path::new("a.py")), Some(Interpreter::Python));
        assert_eq!(Interpreter::for_path(Path::new("a.js")), Some(Interpreter::Node));
        assert_eq!(Interpreter::for_path(Path::new("a.sh")), Some(Interpreter::Bash));
        assert_eq!(Interpreter::for_path(Path::new("a.txt")), None);
        assert_eq!(Interpreter::for_path(Path::new("noext")), None);
        assert_eq!(Interpreter::for_path(Path::new("a.psm1")), None);
    }

    #[test]
    fn wsl_paths() {
        assert_eq!(wsl_path(Path::new(r"C:\Users\x\s.sh")).as_deref(), Some("/mnt/c/Users/x/s.sh"));
        assert_eq!(wsl_path(Path::new(r"\\?\D:\a b\c.sh")).as_deref(), Some("/mnt/d/a b/c.sh"));
        assert_eq!(wsl_path(Path::new(r"\\server\share\x.sh")), None);
        assert_eq!(wsl_path(Path::new("relative.sh")), None);
    }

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
    fn path_lookup_finds_system_tools() {
        assert!(find_program("cmd.exe").is_some());
        assert!(find_program("definitely-not-installed-xyz.exe").is_none());
        // Second call hits the cache and must agree.
        assert_eq!(find_program("cmd.exe"), find_program("cmd.exe"));
    }
}
