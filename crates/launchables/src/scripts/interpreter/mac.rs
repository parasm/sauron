//! Locating interpreters on macOS: the script's `#!` line first, then the file type.
//!
//! The interpreter is started with the script as its argument, the way the kernel does it for
//! an executable script. Doing it here means that scripts work without `chmod +x`, that a
//! missing interpreter gets a message people understand, and that a `#!` line written on
//! another machine (`/usr/local/bin/bash`, `/usr/bin/env python`) still finds its program.

use std::io::Read;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

use super::{Interpreter, Invocation};
use crate::mac::{fresh_path, settle_path};

const ENV: &str = "/usr/bin/env";

/// Where programs are looked up, by name. A parameter so that tests can pretend.
type Find<'a> = &'a dyn Fn(&str) -> Option<PathBuf>;

/// Resolves the program to launch for `script`.
pub(super) fn invocation(interpreter: Interpreter, script: &Path) -> Result<Invocation, String> {
    resolve(interpreter, script, read_shebang(script), &find_program)
}

/// Batch files never run on a Mac, PowerShell scripts only for people who installed `pwsh`.
/// May wait for the login shell's `PATH`: for worker threads only.
pub(super) fn runs_here(interpreter: Interpreter) -> bool {
    match interpreter {
        Interpreter::Cmd => false,
        Interpreter::PowerShell => {
            find_program("pwsh").is_some() || {
                settle_path();
                find_program("pwsh").is_some()
            }
        }
        _ => true,
    }
}

fn resolve(interpreter: Interpreter, script: &Path, shebang: Option<Shebang>, find: Find) -> Result<Invocation, String> {
    let script = script.to_string_lossy().into_owned();
    let missing = |what: &str| -> Result<Invocation, String> { Err(what.to_owned()) };
    if interpreter == Interpreter::PowerShell {
        // Always with our own options: `#!/usr/bin/env pwsh` would load the user's profile.
        return match find("pwsh") {
            Some(pwsh) => Ok(Invocation {
                program: pwsh,
                args: ["-NoProfile", "-NonInteractive", "-File"].map(str::to_owned).to_vec(),
                script,
            }),
            None => missing("PowerShell is not installed (no `pwsh` on PATH)"),
        };
    }
    if interpreter == Interpreter::Cmd {
        return missing("batch files (.bat, .cmd) only run on Windows");
    }
    if let Some(shebang) = shebang {
        let (program, args) = shebang.resolve(find)?;
        return Ok(Invocation { program, args, script });
    }
    let program = match interpreter {
        Interpreter::Python => match find("python3").or_else(|| find("python")) {
            Some(python) => python,
            None => return missing("Python is not installed (no `python3` on PATH; `xcode-select --install` gets Apple's)"),
        },
        Interpreter::Node => match find("node") {
            Some(node) => node,
            None => return missing("Node.js is not installed (no `node` on PATH)"),
        },
        Interpreter::Ruby => match find("ruby") {
            Some(ruby) => ruby,
            None => return missing("Ruby is not installed (no `ruby` on PATH)"),
        },
        Interpreter::Swift => match find("swift") {
            Some(swift) => swift,
            None => return missing("Swift is not installed (`xcode-select --install` gets Apple's Command Line Tools)"),
        },
        Interpreter::Bash => match ["/bin/bash", "/bin/zsh"].map(PathBuf::from).into_iter().find(|p| is_program(p)) {
            Some(shell) => shell,
            None => return missing("no /bin/bash found"),
        },
        Interpreter::AppleScript => PathBuf::from("/usr/bin/osascript"),
        Interpreter::Shebang => return missing("the script needs a first line like `#!/bin/bash`"),
        Interpreter::PowerShell | Interpreter::Cmd => unreachable!("handled above"),
    };
    Ok(Invocation { program, args: Vec::new(), script })
}

/// A script's `#!` line: the program and its arguments, split at spaces as macOS does it.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Shebang {
    program: String,
    args: Vec<String>,
}

impl Shebang {
    fn parse(line: &str) -> Option<Self> {
        let mut words = line.strip_prefix("#!")?.split_whitespace().map(str::to_owned);
        Some(Self { program: words.next()?, args: words.collect() })
    }

    /// The program to start and its arguments, with the program known to exist.
    fn resolve(mut self, find: Find) -> Result<(PathBuf, Vec<String>), String> {
        if base_name(&self.program) == "env" {
            // `env` could find the program itself, but doesn't tell people what is missing, and
            // would start one of Apple's placeholders (see `is_program`) if that comes first.
            if let Some(index) = self.env_command() {
                let found = locate(&self.args[index], find)?;
                if let (Some(folder), Some(name)) = (found.parent(), found.file_name()) {
                    // Not as one path: `env` takes that for a variable if there is a `=` in it,
                    // and splits it at spaces after `-S`.
                    self.args[index] = name.to_string_lossy().into_owned();
                    self.args.splice(0..0, ["-P".to_owned(), folder.to_string_lossy().into_owned()]);
                }
            }
            return Ok((PathBuf::from(ENV), self.args));
        }
        Ok((locate(&self.program, find)?, self.args))
    }

    /// Which of `env`'s arguments is the program to run. `None` when that takes more than a
    /// glance or the line says where to look (`-P`, `PATH=…`); `env` reports the problem itself
    /// then.
    fn env_command(&self) -> Option<usize> {
        let mut skip_next = false;
        for (index, word) in self.args.iter().enumerate() {
            if std::mem::take(&mut skip_next) {
                continue;
            }
            match word.as_str() {
                "-S" | "-v" | "-i" => {}
                "-u" => skip_next = true,
                _ if word.starts_with('-') || word.starts_with("PATH=") => return None,
                _ if word.contains('=') => {}
                _ => return Some(index),
            }
        }
        None
    }
}

/// The program a `#!` line asks for: at the path it names, else one of the same name on
/// `PATH`, else its present-day successor.
fn locate(program: &str, find: Find) -> Result<PathBuf, String> {
    let path = Path::new(program);
    if path.is_absolute() && is_program(path) {
        return Ok(path.to_path_buf());
    }
    let name = base_name(program);
    let successor = match name {
        // Apple dropped /usr/bin/python (version 2) in macOS 12.3; most scripts run with 3.
        "python" => Some("python3"),
        "nodejs" => Some("node"),
        _ => None,
    };
    find(name)
        .or_else(|| find(successor?))
        .ok_or_else(|| format!("`{name}` is not installed (the script's first line asks for {program})"))
}

fn base_name(program: &str) -> &str {
    program.rsplit('/').next().unwrap_or(program)
}

/// Reads the script's `#!` line, if it has one.
fn read_shebang(script: &Path) -> Option<Shebang> {
    let mut head = Vec::new();
    std::fs::File::open(script).ok()?.take(1024).read_to_end(&mut head).ok()?;
    Shebang::parse(crate::util::decode_text(&head).lines().next()?)
}

/// Finds an executable on `PATH`.
fn find_program(name: &str) -> Option<PathBuf> {
    std::env::split_paths(&fresh_path()).map(|dir| dir.join(name)).find(|p| is_program(p))
}

/// Whether this is an executable file that will do its job. On a Mac without Apple's developer
/// tools, `/usr/bin/python3` and `/usr/bin/swift` are only placeholders: starting one opens a
/// dialog that offers to install the tools, which a script refreshing in the background must
/// not do.
fn is_program(path: &Path) -> bool {
    is_executable(path) && (!is_developer_tool(path) || developer_tools_installed())
}

fn is_executable(path: &Path) -> bool {
    std::fs::metadata(path).is_ok_and(|meta| meta.is_file() && meta.permissions().mode() & 0o111 != 0)
}

/// The placeholders in `/usr/bin` a script may plausibly name as its interpreter.
fn is_developer_tool(path: &Path) -> bool {
    path.parent() == Some(Path::new("/usr/bin"))
        && ["python3", "swift", "make"].iter().any(|tool| path.file_name().is_some_and(|name| name == *tool))
}

/// Where `xcode-select` looks: the folder the user chose, else Xcode, else the Command Line Tools.
fn developer_tools_installed() -> bool {
    ["/var/db/xcode_select_link", "/Applications/Xcode.app/Contents/Developer", "/Library/Developer/CommandLineTools"]
        .iter()
        .any(|dir| Path::new(dir).is_dir())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::util::TempDir;

    fn shebang(line: &str) -> Option<Shebang> {
        Shebang::parse(line)
    }

    /// A machine with only these programs on `PATH`, all in `/tools`.
    fn only(names: &'static [&'static str]) -> impl Fn(&str) -> Option<PathBuf> {
        move |name| names.contains(&name).then(|| Path::new("/tools").join(name))
    }

    fn run(kind: Interpreter, line: &str, names: &'static [&'static str]) -> Result<(String, Vec<String>), String> {
        let invocation = resolve(kind, Path::new("/s/a b"), shebang(line), &only(names))?;
        assert_eq!(invocation.script, "/s/a b");
        Ok((invocation.program.to_string_lossy().into_owned(), invocation.args))
    }

    fn ok(program: &str, args: &[&str]) -> Result<(String, Vec<String>), String> {
        Ok((program.to_owned(), args.iter().map(|a| (*a).to_owned()).collect()))
    }

    #[test]
    fn parses_shebang_lines() {
        let parsed = |line: &str| shebang(line).map(|s| (s.program, s.args));
        assert_eq!(parsed("#!/bin/bash"), Some(("/bin/bash".into(), vec![])));
        assert_eq!(parsed("#! /bin/bash -l "), Some(("/bin/bash".into(), vec!["-l".into()])));
        assert_eq!(parsed("#!/usr/bin/env node\r"), Some(("/usr/bin/env".into(), vec!["node".into()])));
        assert_eq!(parsed("#!"), None);
        assert_eq!(parsed("# comment"), None);
        assert_eq!(parsed("echo '#!/bin/bash'"), None);
    }

    #[test]
    fn the_shebang_beats_the_extension() {
        assert_eq!(run(Interpreter::Bash, "#!/bin/zsh -f", &[]), ok("/bin/zsh", &["-f"]));
        assert_eq!(run(Interpreter::Node, "#!/usr/bin/osascript -l JavaScript", &["node"]), ok("/usr/bin/osascript", &["-l", "JavaScript"]));
        assert_eq!(run(Interpreter::Shebang, "#!/bin/sh", &[]), ok("/bin/sh", &[]));
    }

    #[test]
    fn env_lines_keep_env_and_say_where_the_program_is() {
        assert_eq!(run(Interpreter::Python, "#!/usr/bin/env python3 -u", &["python3"]), ok(ENV, &["-P", "/tools", "python3", "-u"]));
        // On other systems `env` can live elsewhere.
        assert_eq!(run(Interpreter::Python, "#!/bin/env python3", &["python3"]), ok(ENV, &["-P", "/tools", "python3"]));
        assert_eq!(
            run(Interpreter::Node, "#!/usr/bin/env -S node --no-warnings", &["node"]),
            ok(ENV, &["-P", "/tools", "-S", "node", "--no-warnings"])
        );
        assert_eq!(
            run(Interpreter::Node, "#!/usr/bin/env -i -u X A=b node", &["node"]),
            ok(ENV, &["-P", "/tools", "-i", "-u", "X", "A=b", "node"])
        );
        assert_eq!(
            run(Interpreter::Bash, "#!/usr/bin/env fish", &["bash"]).unwrap_err(),
            "`fish` is not installed (the script's first line asks for fish)"
        );
        // A path that is wrong here, or that leads to one of Apple's placeholders.
        assert_eq!(run(Interpreter::Python, "#!/usr/bin/env /nowhere/python3", &["python3"]), ok(ENV, &["-P", "/tools", "python3"]));
        // Not our business: `env` explains it, or the line says itself where to look.
        assert_eq!(run(Interpreter::Bash, "#!/usr/bin/env -P /x bash", &[]), ok(ENV, &["-P", "/x", "bash"]));
        assert_eq!(run(Interpreter::Bash, "#!/usr/bin/env PATH=/x bash", &[]), ok(ENV, &["PATH=/x", "bash"]));
        assert_eq!(run(Interpreter::Bash, "#!/usr/bin/env", &[]), ok(ENV, &[]));
    }

    #[test]
    fn env_starts_the_program_we_found() {
        // `env` alone would take the first one on `PATH`, also if that is one of Apple's
        // placeholders, which `find_program` skips. Here the skipped one is the real Perl: running
        // a placeholder by mistake would open a dialog on a Mac without the developer tools.
        let dir = TempDir::new("env a=b");
        let script = dir.write("script", "print \"the first on PATH\\n\";\n");
        let perl = dir.write("tools/perl", "#!/bin/sh\necho \"found $A $*\"\n");
        std::fs::set_permissions(&perl, std::fs::Permissions::from_mode(0o755)).unwrap();
        let find = |name: &str| (name == "perl").then(|| perl.clone());
        for (line, expected) in [
            ("#!/usr/bin/env perl -w", "found  -w"),
            ("#!/usr/bin/env -S perl -w", "found  -w"),
            ("#!/usr/bin/env -u X A=b perl", "found b"),
            ("#!/usr/bin/env -i A=b perl", "found b"),
        ] {
            let invocation = resolve(Interpreter::Shebang, &script, shebang(line), &find).unwrap();
            let output = std::process::Command::new(&invocation.program)
                .args(&invocation.args)
                .arg(&invocation.script)
                .env("PATH", "/usr/bin:/bin")
                .env_remove("A")
                .output()
                .unwrap();
            assert_eq!(String::from_utf8_lossy(&output.stdout), format!("{expected} {}\n", script.display()), "{line}: {output:?}");
        }
    }

    #[test]
    fn programs_that_moved_are_found_by_name() {
        assert_eq!(run(Interpreter::Bash, "#!/nowhere/bin/bash -e", &["bash"]), ok("/tools/bash", &["-e"]));
        assert_eq!(run(Interpreter::Python, "#!/nowhere/python", &["python3"]), ok("/tools/python3", &[]));
        assert_eq!(run(Interpreter::Python, "#!/usr/bin/env python", &["python3"]), ok(ENV, &["-P", "/tools", "python3"]));
        assert_eq!(run(Interpreter::Python, "#!/usr/bin/env python", &["python", "python3"]), ok(ENV, &["-P", "/tools", "python"]));
        assert_eq!(run(Interpreter::Node, "#!/usr/bin/env nodejs", &["node"]), ok(ENV, &["-P", "/tools", "node"]));
        assert_eq!(
            run(Interpreter::Shebang, "#!/nowhere/bin/perl6", &["perl"]).unwrap_err(),
            "`perl6` is not installed (the script's first line asks for /nowhere/bin/perl6)"
        );
    }

    #[test]
    fn without_a_shebang_the_file_type_decides() {
        assert_eq!(run(Interpreter::Bash, "", &[]), ok("/bin/bash", &[]));
        assert_eq!(run(Interpreter::AppleScript, "", &[]), ok("/usr/bin/osascript", &[]));
        assert_eq!(run(Interpreter::Python, "", &["python3", "python"]), ok("/tools/python3", &[]));
        assert_eq!(run(Interpreter::Python, "", &["python"]), ok("/tools/python", &[]));
        assert_eq!(run(Interpreter::Node, "", &["node"]), ok("/tools/node", &[]));
        assert_eq!(run(Interpreter::Ruby, "", &["ruby"]), ok("/tools/ruby", &[]));
        assert_eq!(run(Interpreter::Swift, "", &["swift"]), ok("/tools/swift", &[]));
    }

    #[test]
    fn missing_interpreters_are_named() {
        for (kind, name) in [
            (Interpreter::Python, "Python"),
            (Interpreter::Node, "Node.js"),
            (Interpreter::Ruby, "Ruby"),
            (Interpreter::Swift, "Swift"),
            (Interpreter::PowerShell, "PowerShell"),
        ] {
            let error = run(kind, "", &[]).unwrap_err();
            assert!(error.starts_with(&format!("{name} is not installed (")), "{error}");
        }
        assert!(run(Interpreter::Shebang, "", &["bash"]).unwrap_err().contains("#!/bin/bash"));
    }

    #[test]
    fn windows_scripts() {
        let pwsh = ["-NoProfile", "-NonInteractive", "-File"];
        assert_eq!(run(Interpreter::PowerShell, "", &["pwsh"]), ok("/tools/pwsh", &pwsh));
        assert_eq!(run(Interpreter::PowerShell, "#!/usr/bin/env pwsh", &["pwsh"]), ok("/tools/pwsh", &pwsh));
        assert_eq!(run(Interpreter::Cmd, "", &["cmd"]).unwrap_err(), "batch files (.bat, .cmd) only run on Windows");
        assert!(!runs_here(Interpreter::Cmd));
        assert_eq!(runs_here(Interpreter::PowerShell), find_program("pwsh").is_some());
        assert!(runs_here(Interpreter::Node), "a missing Node is reported when the script is run");
    }

    #[test]
    fn finds_programs() {
        assert!(find_program("osascript").is_some_and(|p| p == Path::new("/usr/bin/osascript")));
        assert_eq!(find_program("definitely-not-installed-xyz"), None);
        assert!(!is_program(Path::new("/usr/bin")), "a folder has execute permission too");
        assert!(!is_program(Path::new("/etc/hosts")), "not executable");
        assert!(is_developer_tool(Path::new("/usr/bin/python3")) && is_developer_tool(Path::new("/usr/bin/swift")));
        assert!(!is_developer_tool(Path::new("/opt/homebrew/bin/python3")) && !is_developer_tool(Path::new("/usr/bin/ruby")));
        assert_eq!(is_program(Path::new("/usr/bin/python3")), developer_tools_installed());
    }
}
