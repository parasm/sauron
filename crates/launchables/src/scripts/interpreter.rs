//! Mapping scripts to interpreters. Locating them is up to `win.rs` and `mac.rs`.

use std::path::{Path, PathBuf};

#[cfg(target_os = "macos")]
mod mac;
#[cfg(windows)]
mod win;

#[cfg(target_os = "macos")]
use mac as os;
#[cfg(windows)]
use win as os;

/// The program that runs a script, chosen by file extension.
///
/// On macOS a `#!` line in the script wins over the choices below (except for `.ps1`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Interpreter {
    /// `.ps1` → `pwsh` (PowerShell 7) when on `PATH`, else on Windows `powershell.exe` (5.1).
    /// On macOS [`discover`](super::discover) hides these scripts unless `pwsh` is installed.
    PowerShell,
    /// `.bat` / `.cmd` → `cmd.exe /d /c`. Windows only.
    Cmd,
    /// `.py` → Windows: `py.exe -3` (Python launcher) when available, else `python.exe`;
    /// macOS: `python3`.
    Python,
    /// `.js` → `node`.
    Node,
    /// `.sh` → Windows: Git for Windows `bash.exe`, else `wsl.exe bash` (with a
    /// `/mnt/<drive>/…` path); macOS: `/bin/bash`.
    Bash,
    /// `.rb` → `ruby`. macOS only.
    Ruby,
    /// `.swift` → `swift`, from Apple's Command Line Tools or Xcode. macOS only.
    Swift,
    /// `.applescript` / `.scpt` → `/usr/bin/osascript`. macOS only.
    AppleScript,
    /// An executable without extension, run by the program its `#!` line names. macOS only.
    Shebang,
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
        const MAC: bool = cfg!(target_os = "macos");
        let ext = path.extension()?.to_str()?.to_ascii_lowercase();
        match ext.as_str() {
            "ps1" => Some(Self::PowerShell),
            "bat" | "cmd" => Some(Self::Cmd),
            "py" => Some(Self::Python),
            "js" => Some(Self::Node),
            "sh" => Some(Self::Bash),
            "rb" if MAC => Some(Self::Ruby),
            "swift" if MAC => Some(Self::Swift),
            "applescript" | "scpt" if MAC => Some(Self::AppleScript),
            _ => None,
        }
    }

    /// Like [`Interpreter::for_path`], but on macOS a file without an extension counts too
    /// when its text starts with a `#!` line.
    pub(crate) fn for_script(path: &Path, source: &str) -> Option<Self> {
        if cfg!(target_os = "macos") && path.extension().is_none() {
            return source.starts_with("#!").then_some(Self::Shebang);
        }
        Self::for_path(path)
    }

    /// The file extensions this interpreter handles.
    pub fn extensions(self) -> &'static [&'static str] {
        match self {
            Self::PowerShell => &["ps1"],
            Self::Cmd => &["bat", "cmd"],
            Self::Python => &["py"],
            Self::Node => &["js"],
            Self::Bash => &["sh"],
            Self::Ruby => &["rb"],
            Self::Swift => &["swift"],
            Self::AppleScript => &["applescript", "scpt"],
            Self::Shebang => &[],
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
            Self::Ruby => "Ruby",
            Self::Swift => "Swift",
            Self::AppleScript => "AppleScript",
            Self::Shebang => "Executable",
        }
    }

    /// Resolves the program to launch for `script`, or says what is missing.
    pub(crate) fn invocation(self, script: &Path) -> Result<Invocation, String> {
        os::invocation(self, script)
    }

    /// `false` for scripts that can't run on this system whatever the user installs or that
    /// need something Mac users normally don't have; [`discover`](super::discover) leaves
    /// them out without a warning.
    pub(crate) fn runs_here(self) -> bool {
        os::runs_here(self)
    }
}

/// `C:\Users\x\s.sh` → `/mnt/c/Users/x/s.sh`.
#[cfg(any(windows, test))]
fn wsl_path(path: &Path) -> Option<String> {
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
        for (name, kind) in [
            ("a.rb", Interpreter::Ruby),
            ("a.swift", Interpreter::Swift),
            ("a.AppleScript", Interpreter::AppleScript),
            ("a.scpt", Interpreter::AppleScript),
        ] {
            assert_eq!(Interpreter::for_path(Path::new(name)), cfg!(target_os = "macos").then_some(kind), "{name}");
        }
    }

    #[test]
    fn extensions_and_names_agree_with_the_mapping() {
        use Interpreter::*;
        for kind in [PowerShell, Cmd, Python, Node, Bash, Ruby, Swift, AppleScript, Shebang] {
            assert!(!kind.display_name().is_empty());
            for ext in kind.extensions() {
                let found = Interpreter::for_path(&PathBuf::from(format!("x.{ext}")));
                assert!(found == Some(kind) || (cfg!(windows) && found.is_none()), "{ext}: {found:?}");
            }
        }
    }

    #[test]
    fn a_shebang_stands_in_for_the_extension_on_macos_only() {
        let for_script = |name: &str, source: &str| Interpreter::for_script(Path::new(name), source);
        assert_eq!(for_script("tool", "#!/bin/bash\n"), cfg!(target_os = "macos").then_some(Interpreter::Shebang));
        assert_eq!(for_script("tool", "echo\n#!/bin/bash\n"), None, "only the first line counts");
        assert_eq!(for_script("tool.py", "#!/bin/bash\n"), Some(Interpreter::Python));
        assert_eq!(for_script("tool.txt", "#!/bin/bash\n"), None);
    }

    #[test]
    fn wsl_paths() {
        assert_eq!(wsl_path(Path::new(r"C:\Users\x\s.sh")).as_deref(), Some("/mnt/c/Users/x/s.sh"));
        assert_eq!(wsl_path(Path::new(r"\\?\D:\a b\c.sh")).as_deref(), Some("/mnt/d/a b/c.sh"));
        assert_eq!(wsl_path(Path::new(r"\\server\share\x.sh")), None);
        assert_eq!(wsl_path(Path::new("relative.sh")), None);
    }
}
