//! Shell scripts for the shared tests, and tests of what only macOS has: `#!` lines, sessions,
//! signals.

use std::os::unix::fs::PermissionsExt;

use sauron_mac::process;

use super::*;

pub const HOME: &str = "HOME";
pub const TEMP: &str = "TMPDIR";
/// The usual kind of script here.
pub const EXT: &str = "sh";

pub const ECHO: &str = "echo first $1 $2\necho\necho '   '\necho last line\necho err line >&2\npwd\nexit 3";
pub const ECHO_FIRST_LINE: &str = "first hello wor ld";
pub const PRINT_FOLDER: &str = "pwd";
/// sleep is a child of our bash; it would run for 31 s on its own.
pub const SLOW: &str = "echo started\nsleep 31\necho never";
/// Leaves a sleep running after bash exits.
pub const DETACH: &str = "sleep 5 &\necho parent done";
pub const DETACHED: &str = "sleep";
pub const TICK: &str = "echo tick $RANDOM$RANDOM$RANDOM\necho second line";
pub const FAIL: &str = "echo boom >&2\nexit 9";

/// A script in a subfolder, for the discovery test.
pub const ALPHA: (&str, &str) = ("pkg/alpha.rb", "# @raycast.schemaVersion 1\n# @raycast.title alpha\n# @raycast.mode silent\n");

/// Already the way paths look here.
pub fn path(p: &str) -> PathBuf {
    PathBuf::from(p)
}

/// Metadata in `#` comments, valid with everything set that is required.
const HEADER: &str = "# @raycast.schemaVersion 1\n# @raycast.title Test\n# @raycast.mode fullOutput\n";

/// A bash script on disk. Not executable, which must not matter.
pub fn shell(dir: &TempDir, name: &str, body: &str) -> ScriptCommand {
    script_at(&dir.write(&format!("{name}.sh"), format!("#!/bin/bash\n{HEADER}{body}\n")))
}

pub fn unicode(dir: &TempDir) -> ScriptCommand {
    let meta = "# @raycast.argument1 { \"type\": \"text\", \"percentEncoded\": true }\n# @raycast.argument2 { \"type\": \"text\", \"optional\": true }\n";
    let body = "printf '\\033[32mfirst\\033[0m %s|%s\\n' \"$1\" \"$2\"\necho\necho \"env=$SAURON_TEST_VAR id=$SAURON_SCRIPT_ID\"\necho 'héllo'\necho oops >&2";
    shell(dir, "args", &format!("{meta}{body}"))
}

pub fn needs_argument(dir: &TempDir) -> ScriptCommand {
    shell(dir, "req", "# @raycast.argument1 { \"type\": \"text\" }\nexit 0")
}

pub fn big_output(dir: &TempDir) -> ScriptCommand {
    shell(dir, "big", "head -c 2600000 /dev/zero | tr '\\0' x\nhead -c 2000000 /dev/zero | tr '\\0' e >&2\necho tail")
}

/// Names of the running processes in the session `pid` started, without `pid` itself. Unlike
/// parents, sessions stay when a process ends.
pub fn children(pid: u32) -> Vec<String> {
    let leader = pid.cast_signed();
    let in_session = |p: &process::Process| p.pid != leader && unsafe { libc::getsid(p.pid) } == leader;
    process::list().into_iter().filter(in_session).map(|p| p.name).collect()
}

/// Whether there is a process or the unreaped remains of one.
fn is_there(pid: u32) -> bool {
    unsafe { libc::kill(pid.cast_signed(), 0) == 0 }
}

fn set_executable(path: &Path) {
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
}

/// Writes and runs a script with the given name, first line and body.
fn run_file(dir: &TempDir, name: &str, shebang: &str, comment: &str, body: &str, args: &[&str]) -> RunResult {
    let header = HEADER.replace('#', comment);
    let file = dir.write(name, format!("{shebang}{}{header}{body}\n", if shebang.is_empty() { "" } else { "\n" }));
    run_to_end(&script_at(&file), args, RunOptions::new())
}

/// Starts a script and waits until it has printed something (through a file, because output only
/// comes at the end) and the process `child` runs in its session.
fn start_and_wait_for(cmd: &ScriptCommand, child: &str) -> RunHandle {
    let handle = run(cmd, &[], RunOptions::new()).unwrap();
    let pid = handle.pid();
    let is_running = wait_until(Duration::from_secs(10), || children(pid).iter().any(|n| n == child));
    assert!(is_running, "{child} never started: {:?}", handle.try_result());
    handle
}

#[test]
fn ids_are_stable_and_case_insensitive() {
    let a = script_id(Path::new("/Users/frodo/Scripts/Hello.sh"));
    assert_eq!(a, script_id(Path::new("/users/frodo/scripts/hello.sh")));
    assert_ne!(a, script_id(Path::new("/Users/frodo/Scripts/Hello2.sh")));
    assert_ne!(script_id(Path::new(r"/a\b")), script_id(Path::new("/a/b")), "a backslash is part of the name");
    assert_eq!(a, "script:041738775685e026", "id derivation must never change");
}

// --- Discovery ---

#[test]
fn discovers_mac_scripts() {
    let dir = TempDir::new("mac-discover");
    let text = |title: &str| format!("#!/bin/sh\n# @raycast.schemaVersion 1\n# @raycast.title {title}\n# @raycast.mode compact\n");
    dir.write("a.rb", text("Ruby"));
    dir.write("b.swift", text("Swift").replace('#', "//"));
    dir.write("c.applescript", text("AppleScript"));
    dir.write("d.scpt", text("Script Editor"));
    set_executable(&dir.write("tool", text("Tool")));
    dir.write("not-executable", text("Not Executable"));
    set_executable(&dir.write("no-shebang", text("No Shebang").replace("#!/bin/sh\n", "")));
    set_executable(&dir.write("binary", b"\xCF\xFA\xED\xFE\x0C\x00\x00\x01"));
    // Only for Windows: not even worth a warning.
    dir.write("e.bat", "REM @raycast.title Batch\nREM @raycast.mode compact\n");
    dir.write("f.cmd", "REM @raycast.title No Mode\n");
    // Kept elsewhere and linked, as in a repository of dot files.
    let elsewhere = TempDir::new("mac-discover-elsewhere");
    std::os::unix::fs::symlink(elsewhere.write("real.sh", text("Linked")), dir.path().join("linked.sh")).unwrap();
    std::os::unix::fs::symlink(elsewhere.path(), dir.path().join("folder")).unwrap();
    std::os::unix::fs::symlink("/definitely/missing.sh", dir.path().join("dangling.sh")).unwrap();
    // Hidden in Finder.
    let hidden = std::ffi::CString::new(dir.write("hidden.sh", text("Hidden")).to_str().unwrap()).unwrap();
    assert_eq!(unsafe { libc::chflags(hidden.as_ptr(), libc::UF_HIDDEN) }, 0);
    // Opening this would block until somebody writes to it.
    let pipe = std::ffi::CString::new(dir.path().join("pipe.sh").to_str().unwrap()).unwrap();
    assert_eq!(unsafe { libc::mkfifo(pipe.as_ptr(), 0o600) }, 0);

    let found = discover(&[dir.path().to_path_buf()]);
    let kinds: Vec<(&str, Interpreter)> = found.commands.iter().map(|c| (c.title.as_str(), c.interpreter)).collect();
    assert_eq!(kinds, [
        ("AppleScript", Interpreter::AppleScript),
        ("Linked", Interpreter::Bash),
        ("Linked", Interpreter::Bash),
        ("Ruby", Interpreter::Ruby),
        ("Script Editor", Interpreter::AppleScript),
        ("Swift", Interpreter::Swift),
        ("Tool", Interpreter::Shebang),
    ]);
    // `no-shebang` has metadata, so its author is told why it doesn't show up.
    assert_eq!(found.warnings.len(), 1, "{:?}", found.warnings);
    assert!(found.warnings[0].0.ends_with("no-shebang") && found.warnings[0].1.contains("unsupported file type"));
}

#[test]
fn powershell_scripts_need_pwsh() {
    let dir = TempDir::new("mac-pwsh");
    dir.write("a.ps1", "# @raycast.schemaVersion 1\n# @raycast.title PowerShell\n# @raycast.mode compact\n");
    dir.write("b.ps1", "# @raycast.title No Mode\n");
    let found = discover(&[dir.path().to_path_buf()]);
    let installed = Interpreter::PowerShell.runs_here();
    assert_eq!(found.commands.len(), usize::from(installed));
    assert_eq!(found.warnings.len(), usize::from(installed), "{:?}", found.warnings);
}

// --- Interpreters ---

#[test]
fn the_first_line_picks_the_interpreter() {
    let dir = TempDir::new("mac-shebang");
    // `print -r` and `${(U)…}` are zsh, although the name says `.sh`.
    let zsh = run_file(&dir, "z.sh", "#!/bin/zsh", "#", "print -r -- ${(U)1}", &["loud"]);
    assert_eq!(zsh.stdout, "LOUD\n", "{zsh:?}");
    let env = run_file(&dir, "e.sh", "#!/usr/bin/env -S bash -u", "#", "echo \"${BASH_VERSION%%.*} $-\"", &[]);
    assert!(env.success() && env.stdout.contains('u'), "{env:?}");
    // JavaScript for macOS rather than Node.
    let jxa = run_file(&dir, "j.js", "#!/usr/bin/osascript -l JavaScript", "//", "function run(argv) { return 'jxa ' + argv[0]; }", &["héy"]);
    assert_eq!(jxa.stdout, "jxa héy\n", "{jxa:?}");
    let bash = run_file(&dir, "plain.sh", "", "#", "echo \"bash $BASH_VERSION\"", &[]);
    assert!(bash.stdout.starts_with("bash 3") || bash.stdout.starts_with("bash 5"), "{bash:?}");
}

#[test]
fn runs_executables_without_extension() {
    let dir = TempDir::new("mac-tool");
    let file = dir.write("tool", format!("#!/usr/bin/perl -w\n{HEADER}print \"perl $ARGV[0]\\n\";\n"));
    set_executable(&file);
    let cmd = script_at(&file);
    assert_eq!(cmd.interpreter, Interpreter::Shebang);
    assert_eq!(run_to_end(&cmd, &["x y"], RunOptions::new()).stdout, "perl x y\n");
}

#[test]
fn missing_interpreters_are_reported_before_anything_starts() {
    let dir = TempDir::new("mac-missing");
    let cmd = script_at(&dir.write("m.sh", format!("#!/usr/bin/env definitely-not-installed-xyz\n{HEADER}")));
    match run(&cmd, &[], RunOptions::new()) {
        Err(RunError::Interpreter(why)) => assert!(why.starts_with("`definitely-not-installed-xyz` is not installed"), "{why}"),
        other => panic!("{other:?}"),
    }
    let cmd = script_at(&dir.write("m.bat", "REM @raycast.title T\nREM @raycast.mode compact\n"));
    assert!(matches!(run(&cmd, &[], RunOptions::new()), Err(RunError::Interpreter(_))));
}

/// Runs a script without a `#!` line, if its interpreter is installed.
fn run_by_extension(name: &str, comment: &str, body: &str) -> Option<RunResult> {
    let dir = TempDir::new(&format!("mac-ext-{name}"));
    let kind = Interpreter::for_path(Path::new(name)).unwrap();
    if let Err(why) = kind.invocation(&dir.path().join(name)) {
        eprintln!("{name} not tested: {why}");
        return None;
    }
    let result = run_file(&dir, name, "", comment, body, &["wör ld", "$HOME \"*\" 'x'"]);
    assert!(result.success(), "{result:?}");
    Some(result)
}

const ARGUMENTS: &str = "wör ld|$HOME \"*\" 'x'\n";

#[test]
fn runs_python() {
    if let Some(result) = run_by_extension("a.py", "#", "import sys\nprint('|'.join(sys.argv[1:]))") {
        assert_eq!(result.stdout, ARGUMENTS);
    }
}

#[test]
fn runs_ruby() {
    if let Some(result) = run_by_extension("a.rb", "#", "puts ARGV.join('|')\nputs Encoding.default_external") {
        assert_eq!(result.stdout, format!("{ARGUMENTS}UTF-8\n"));
    }
}

#[test]
fn runs_node() {
    if let Some(result) = run_by_extension("a.js", "//", "console.log(process.argv.slice(2).join('|'))") {
        assert_eq!(result.stdout, ARGUMENTS);
    }
}

#[test]
fn runs_applescript() {
    let body = "on run argv\n\tset AppleScript's text item delimiters to \"|\"\n\treturn argv as text\nend run";
    assert_eq!(run_by_extension("a.applescript", "--", body).unwrap().stdout, ARGUMENTS);
    assert_eq!(run_by_extension("a.scpt", "#", body).unwrap().stdout, ARGUMENTS);
}

#[test]
fn runs_swift() {
    if let Some(result) = run_by_extension("a.swift", "//", "print(CommandLine.arguments.dropFirst().joined(separator: \"|\"))") {
        assert_eq!(result.stdout, ARGUMENTS);
    }
}

// --- The environment a script finds ---

#[test]
fn scripts_have_no_input_and_no_terminal() {
    let dir = TempDir::new("mac-stdin");
    let body = "read -r x || echo no input\n( : < /dev/tty ) 2>/dev/null || echo no terminal\necho \"$PATH\"\necho \"$LANG$LC_ALL$LC_CTYPE\"\nps -o pgid= -p $$ | tr -d ' '\necho $$";
    let result = run_to_end(&shell(&dir, "env", body), &[], RunOptions::new());
    let lines: Vec<&str> = result.stdout.lines().collect();
    assert_eq!(lines[..2], ["no input", "no terminal"], "{result:?}");
    for folder in ["/opt/homebrew/bin", "/usr/local/bin", "/usr/bin", "/sbin"] {
        assert!(lines[2].split(':').any(|dir| dir == folder), "{folder} missing in {}", lines[2]);
    }
    assert!(lines[2].contains("/.local/bin") && lines[2].contains("/.cargo/bin"), "{}", lines[2]);
    assert!(!lines[3].is_empty(), "no locale");
    assert_eq!(lines[4], lines[5], "leader of its own process group");
}

#[test]
fn scripts_can_set_their_own_variables() {
    let dir = TempDir::new("mac-env");
    let cmd = shell(&dir, "env", "echo \"$PATH $LC_CTYPE\"");
    let options = RunOptions::new().env("PATH", "/usr/bin:/bin").env("LC_CTYPE", "C");
    assert_eq!(run_to_end(&cmd, &[], options).stdout, "/usr/bin:/bin C\n");
}

// --- Endings ---

#[test]
fn exit_codes() {
    let dir = TempDir::new("mac-exit");
    let killed = run_to_end(&shell(&dir, "killed", "kill -9 $$"), &[], RunOptions::new());
    assert_eq!(killed.exit_code, Some(137), "128 + SIGKILL, {killed:?}");
    assert_eq!(killed.error_line().as_deref(), Some("exited with code 137"));
    assert!(!killed.cancelled && !killed.timed_out);
    // Ended before anybody waits for them, or nearly.
    let quick = shell(&dir, "quick", "exit 7");
    for _ in 0..25 {
        let handle = run(&quick, &[], RunOptions::new()).unwrap();
        let result = handle.wait_timeout(Duration::from_secs(20)).expect("finished");
        assert_eq!(result.exit_code, Some(7));
        assert!(!is_there(handle.pid()), "left a zombie");
    }
}

#[test]
fn many_scripts_at_once() {
    let dir = TempDir::new("mac-many");
    let cmd = shell(&dir, "many", "echo $1; echo $1 >&2");
    let started = Instant::now();
    std::thread::scope(|scope| {
        for t in 0..4 {
            let cmd = &cmd;
            scope.spawn(move || {
                for i in 0..8 {
                    let word = format!("{t}-{i}");
                    let result = run_to_end(cmd, &[&word], RunOptions::new());
                    assert_eq!((result.stdout.trim(), result.stderr.trim()), (word.as_str(), word.as_str()));
                }
            });
        }
    });
    // Pipes inherited by the wrong script would cost 1.5 s each time.
    assert!(started.elapsed() < Duration::from_secs(20), "{:?}", started.elapsed());
}

#[test]
fn cancel_lets_scripts_clean_up() {
    let dir = TempDir::new("mac-trap");
    let cmd = shell(&dir, "trap", "trap 'echo cleaned up; exit 0' TERM\necho started\nsleep 31 &\nwait");
    let handle = start_and_wait_for(&cmd, "sleep");
    handle.cancel();
    let result = handle.wait_timeout(Duration::from_secs(20)).expect("finished");
    assert_eq!(result.stdout, "started\ncleaned up\n");
    assert!(result.cancelled && result.exit_code.is_none(), "{result:?}");
    assert!(children(handle.pid()).is_empty() && !is_there(handle.pid()));
}

#[test]
fn scripts_that_ignore_the_request_are_killed() {
    let dir = TempDir::new("mac-stubborn");
    // Ignored signals stay ignored in children.
    let cmd = shell(&dir, "stubborn", "trap '' TERM HUP INT\necho started\nwhile true; do sleep 31; done");
    let handle = start_and_wait_for(&cmd, "sleep");
    let asked = Instant::now();
    handle.cancel();
    let result = handle.wait_timeout(Duration::from_secs(20)).expect("finished");
    assert!(result.cancelled, "{result:?}");
    assert!(asked.elapsed() < Duration::from_secs(5), "{:?}", asked.elapsed());
    assert!(children(handle.pid()).is_empty() && !is_there(handle.pid()));
}

#[test]
fn background_jobs_in_their_own_group_are_killed() {
    let dir = TempDir::new("mac-jobs");
    // Job control puts every job in a process group of its own; the parents of the second sleep
    // end at once, so that it belongs to launchd.
    let cmd = shell(&dir, "jobs", "set -m\nsleep 31 &\n( ( sleep 32 & ) & )\necho started\nwait\nsleep 31");
    let handle = start_and_wait_for(&cmd, "sleep");
    let pid = handle.pid();
    let sleeping = || children(pid).iter().filter(|n| *n == "sleep").count();
    assert!(wait_until(Duration::from_secs(5), || sleeping() >= 2), "{:?}", children(pid));
    handle.cancel();
    assert!(handle.wait_timeout(Duration::from_secs(20)).expect("finished").cancelled);
    assert!(children(pid).is_empty(), "{:?}", children(pid));
}

#[test]
fn processes_in_another_session_are_found_through_their_parents() {
    let dir = TempDir::new("mac-daemon");
    // The child starts its own session and says which; its parent keeps waiting for it.
    let perl = "my $p = fork; if ($p) { waitpid $p, 0; exit } POSIX::setsid(); open my $f, q(>), $ARGV[0]; print $f $$; close $f; sleep 31";
    let file = dir.path().join("pid");
    let cmd = shell(&dir, "daemon", &format!("/usr/bin/perl -MPOSIX -e '{perl}' '{}'", file.display()));
    let handle = run(&cmd, &[], RunOptions::new()).unwrap();
    let read_pid = || std::fs::read_to_string(&file).ok().and_then(|s| s.parse::<u32>().ok());
    assert!(wait_until(Duration::from_secs(10), || read_pid().is_some()));
    let daemon = read_pid().unwrap();
    assert!(is_there(daemon) && !children(handle.pid()).is_empty());
    handle.cancel();
    assert!(handle.wait_timeout(Duration::from_secs(20)).expect("finished").cancelled);
    assert!(wait_until(Duration::from_secs(5), || !is_there(daemon)), "the daemon survived");
}

#[test]
fn quitting_ends_running_scripts() {
    let dir = TempDir::new("mac-quit");
    // Runs only the test below, in a process of its own.
    let status = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "scripts::tests::os::quits_with_a_script_running"])
        .env("SAURON_TEST_QUIT", dir.path())
        .stdout(std::process::Stdio::null())
        .status()
        .unwrap();
    assert_eq!(status.code(), Some(42), "the other test didn't do its part");
    let pid: u32 = std::fs::read_to_string(dir.path().join("pid")).unwrap().parse().unwrap();
    assert!(wait_until(Duration::from_secs(5), || children(pid).is_empty() && !is_there(pid)), "still running: {:?}", children(pid));
}

/// The other half of `quitting_ends_running_scripts`; does nothing by itself.
#[test]
fn quits_with_a_script_running() {
    let Some(dir) = std::env::var_os("SAURON_TEST_QUIT").map(PathBuf::from) else { return };
    let file = dir.join("slow.sh");
    std::fs::write(&file, format!("#!/bin/bash\n{HEADER}{SLOW}\n")).unwrap();
    let handle = start_and_wait_for(&script_at(&file), "sleep");
    std::fs::write(dir.join("pid"), handle.pid().to_string()).unwrap();
    std::process::exit(42);
}
