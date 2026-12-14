use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use super::metadata::{icon_for_tests, keys_for_tests};
use super::runner::marshal_args;
use super::*;

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

struct TempDir(PathBuf);

impl TempDir {
    fn new(name: &str) -> Self {
        let dir = std::env::temp_dir().join(format!("sauron-launchables-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }

    fn write(&self, rel: &str, contents: impl AsRef<[u8]>) -> PathBuf {
        let path = self.0.join(rel);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, contents).unwrap();
        path
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        // A process that just exited can still hold the folder as its working
        // directory for a moment (the detached-child test); retry briefly.
        for _ in 0..60 {
            if std::fs::remove_dir_all(&self.0).is_ok() || !self.0.exists() {
                return;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        eprintln!("could not remove {}", self.0.display());
    }
}

fn parse(name: &str, source: &str) -> ParseOutcome {
    parse_script(&PathBuf::from(r"C:\scripts").join(name), source)
}

fn command(name: &str, source: &str) -> (ScriptCommand, Vec<String>) {
    match parse(name, source) {
        ParseOutcome::Command { command, warnings } => (*command, warnings),
        other => panic!("expected a command, got {other:?}"),
    }
}

fn invalid(name: &str, source: &str) -> String {
    match parse(name, source) {
        ParseOutcome::Invalid(reason) => reason,
        other => panic!("expected Invalid, got {other:?}"),
    }
}

/// Script command for a real file on disk (so `run` can use it).
fn script_at(path: &Path) -> ScriptCommand {
    let source = std::fs::read(path).unwrap();
    match parse_script(path, &crate::util::decode_text(&source)) {
        ParseOutcome::Command { command, .. } => *command,
        other => panic!("{}: {other:?}", path.display()),
    }
}

fn bat(dir: &TempDir, name: &str, body: &str) -> ScriptCommand {
    let header = "@echo off\r\nREM @raycast.schemaVersion 1\r\nREM @raycast.title Test\r\nREM @raycast.mode fullOutput\r\n";
    script_at(&dir.write(name, format!("{header}{}\r\n", body.replace('\n', "\r\n"))))
}

fn ps1(dir: &TempDir, name: &str, meta: &str, body: &str) -> ScriptCommand {
    // UTF-8 BOM: Windows PowerShell 5.1 reads BOM-less files as ANSI.
    let header = "\u{FEFF}# @raycast.schemaVersion 1\n# @raycast.title Test\n# @raycast.mode fullOutput\n";
    script_at(&dir.write(name, format!("{header}{meta}\n{body}\n")))
}

fn run_to_end(command: &ScriptCommand, args: &[&str], options: RunOptions) -> RunResult {
    let args: Vec<String> = args.iter().map(|s| (*s).to_owned()).collect();
    let handle = run(command, &args, options).unwrap();
    handle.wait_timeout(Duration::from_secs(60)).expect("script did not finish in time")
}

/// Names of processes whose parent is `pid` (Toolhelp snapshot).
fn child_process_names(pid: u32) -> Vec<String> {
    use windows::Win32::Foundation::CloseHandle;
    use windows::Win32::System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW, TH32CS_SNAPPROCESS,
    };
    let mut names = Vec::new();
    unsafe {
        let Ok(snapshot) = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) else { return names };
        let mut entry = PROCESSENTRY32W { dwSize: std::mem::size_of::<PROCESSENTRY32W>() as u32, ..Default::default() };
        if Process32FirstW(snapshot, &mut entry).is_ok() {
            loop {
                if entry.th32ParentProcessID == pid {
                    let len = entry.szExeFile.iter().position(|&c| c == 0).unwrap_or(entry.szExeFile.len());
                    names.push(String::from_utf16_lossy(&entry.szExeFile[..len]).to_lowercase());
                }
                if Process32NextW(snapshot, &mut entry).is_err() {
                    break;
                }
            }
        }
        let _ = CloseHandle(snapshot);
    }
    names
}

fn wait_until(timeout: Duration, mut cond: impl FnMut() -> bool) -> bool {
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        if cond() {
            return true;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    cond()
}

// ---------------------------------------------------------------------------
// Metadata parsing
// ---------------------------------------------------------------------------

const FULL_PS1: &str = r##"#!/usr/bin/env pwsh

# Required parameters:
# @raycast.schemaVersion 1
# @raycast.title Say Hello
# @raycast.mode compact

# Optional parameters:
# @raycast.icon 👋
# @raycast.iconDark ./icons/dark.png
# @raycast.packageName Greetings
# @raycast.argument1 { "type": "text", "placeholder": "Name", "percentEncoded": true }
# @raycast.argument2 { "type": "dropdown", "placeholder": "Tone", "optional": true, "data": [{"title": "Formal", "value": "f"}, {"title": "Casual", "value": "c"}] }
# @raycast.argument3 { "type": "password", "placeholder": "Secret", "optional": true }
# @raycast.needsConfirmation true
# @raycast.currentDirectoryPath ~/Desktop

# Documentation:
# @raycast.description Says hello.
# @raycast.author Frodo
# @raycast.authorURL https://example.com/frodo

param($name)
Write-Output "Hello $name"
"##;

#[test]
fn parses_every_key() {
    let (cmd, warnings) = command("hello.ps1", FULL_PS1);
    assert!(warnings.is_empty(), "{warnings:?}");
    assert_eq!(cmd.title, "Say Hello");
    assert_eq!(cmd.mode, OutputMode::Compact);
    assert_eq!(cmd.package_name.as_deref(), Some("Greetings"));
    assert_eq!(cmd.icon, Some(ScriptIcon::Emoji("👋".into())));
    assert_eq!(cmd.icon_dark, Some(ScriptIcon::File(PathBuf::from(r"C:\scripts\icons\dark.png"))));
    assert_eq!(cmd.description.as_deref(), Some("Says hello."));
    assert_eq!(cmd.author.as_deref(), Some("Frodo"));
    assert_eq!(cmd.author_url.as_deref(), Some("https://example.com/frodo"));
    assert!(cmd.needs_confirmation);
    assert_eq!(cmd.refresh_time, None);
    assert_eq!(cmd.interpreter, Interpreter::PowerShell);
    assert_eq!(cmd.path, PathBuf::from(r"C:\scripts\hello.ps1"));
    assert!(cmd.id.starts_with("script:") && cmd.id.len() == 7 + 16, "{}", cmd.id);
    let home = std::env::var("USERPROFILE").unwrap();
    assert_eq!(cmd.current_dir, Some(PathBuf::from(format!("{home}\\Desktop"))));

    assert_eq!(cmd.arguments.len(), 3);
    assert_eq!(cmd.arguments[0], ScriptArgument {
        kind: ArgumentKind::Text,
        placeholder: "Name".into(),
        optional: false,
        percent_encoded: true,
        data: vec![],
    });
    assert_eq!(cmd.arguments[1].kind, ArgumentKind::Dropdown);
    assert!(cmd.arguments[1].optional);
    assert_eq!(cmd.arguments[1].data, vec![
        DropdownOption { title: "Formal".into(), value: "f".into() },
        DropdownOption { title: "Casual".into(), value: "c".into() },
    ]);
    assert_eq!(cmd.arguments[2].kind, ArgumentKind::Password);
    assert!(cmd.has_required_arguments());
    assert_eq!(cmd.effective_mode(), OutputMode::Compact);
}

#[test]
fn bat_rem_and_double_colon_comments() {
    let src = "@echo off\r\nREM @raycast.schemaVersion 1\r\n:: @raycast.title Disk Space\r\n@rem @raycast.mode inline\r\nrem @raycast.refreshTime 5m\r\nREM@raycast.icon nope\r\necho hi\r\n";
    let (cmd, warnings) = command("disk.bat", src);
    assert_eq!(cmd.title, "Disk Space");
    assert_eq!(cmd.mode, OutputMode::Inline);
    assert_eq!(cmd.refresh_time, Some(Duration::from_secs(300)));
    assert_eq!(cmd.icon, None, "REM without a space is not a comment");
    assert_eq!(cmd.interpreter, Interpreter::Cmd);
    assert!(cmd.auto_refreshes());
    assert!(warnings.is_empty(), "{warnings:?}");
}

#[test]
fn js_line_and_block_comments() {
    let src = "#!/usr/bin/env node\n/*\n * @raycast.schemaVersion 1\n * @raycast.title Block\n */\n// @raycast.mode silent\n// @raycast.description   spaced out   \nconsole.log('x')\n";
    let (cmd, _) = command("block.js", src);
    assert_eq!(cmd.title, "Block");
    assert_eq!(cmd.mode, OutputMode::Silent);
    assert_eq!(cmd.description.as_deref(), Some("spaced out"));
    assert_eq!(cmd.interpreter, Interpreter::Node);
}

#[test]
fn powershell_block_comment_and_sh_lua_markers() {
    let ps = "<#\n@raycast.schemaVersion 1\n@raycast.title PS Block\n@raycast.mode fullOutput #>\nWrite-Output 1\n";
    let (cmd, _) = command("b.ps1", ps);
    assert_eq!((cmd.title.as_str(), cmd.mode), ("PS Block", OutputMode::FullOutput));
    let one_line = "<# @raycast.title One #>\n# @raycast.mode compact\n# @raycast.schemaVersion 1\n";
    assert_eq!(command("o.ps1", one_line).0.title, "One");
    let sh = "#!/bin/bash\n## @raycast.schemaVersion 1\n#@raycast.title Shell\n# @raycast.mode compact\n";
    let (cmd, _) = command("s.sh", sh);
    assert_eq!((cmd.title.as_str(), cmd.interpreter), ("Shell", Interpreter::Bash));
    let dashes = "-- @raycast.schemaVersion 1\n-- @raycast.title Dash\n-- @raycast.mode compact\n";
    assert_eq!(keys_for_tests(dashes).len(), 3);
}

#[test]
fn sauron_prefix_overrides_raycast_and_first_occurrence_wins() {
    let src = "# @raycast.schemaVersion 1\n# @raycast.title Raycast Title\n# @sauron.title Sauron Title\n# @raycast.mode compact\n# @raycast.mode silent\n# @Raycast.Description case\n";
    let (cmd, _) = command("x.py", src);
    assert_eq!(cmd.title, "Sauron Title");
    assert_eq!(cmd.mode, OutputMode::Compact);
    assert_eq!(cmd.description.as_deref(), Some("case"));
    let keys = keys_for_tests(src);
    assert!(keys.contains(&(true, "title".into(), "Sauron Title".into())));
    assert!(keys.contains(&(false, "title".into(), "Raycast Title".into())));
}

#[test]
fn required_keys_are_reported_not_dropped() {
    assert_eq!(invalid("a.ps1", "# @raycast.schemaVersion 1\n# @raycast.mode compact\n"), "missing required key `title`");
    assert_eq!(invalid("a.ps1", "# @raycast.schemaVersion 1\n# @raycast.title T\n"), "missing required key `mode`");
    assert_eq!(invalid("a.ps1", "# @raycast.schemaVersion 1\n"), "missing required keys `title` and `mode`");
    assert_eq!(invalid("a.ps1", "# @raycast.title   \n# @raycast.mode compact\n"), "missing required key `title`");
    assert!(invalid("a.ps1", "# @raycast.title T\n# @raycast.mode loud\n").starts_with("unknown mode `loud`"));
    assert!(invalid("a.ps1", "# @raycast.schemaVersion 2\n# @raycast.title T\n# @raycast.mode compact\n").contains("schemaVersion"));
}

#[test]
fn missing_schema_version_is_a_warning() {
    let (cmd, warnings) = command("a.ps1", "# @raycast.title T\n# @raycast.mode compact\n");
    assert_eq!(cmd.title, "T");
    assert_eq!(warnings, vec!["missing `schemaVersion`; assuming 1".to_owned()]);
}

#[test]
fn files_without_metadata_are_not_commands() {
    assert_eq!(parse("a.ps1", "Write-Output 'plain'\n# just a comment\n"), ParseOutcome::NotAScriptCommand);
    assert_eq!(parse("a.ps1", ""), ParseOutcome::NotAScriptCommand);
    // `@raycast.` in code, not in a comment, does not count.
    assert_eq!(parse("a.ps1", "$x = '@raycast.title nope'\n"), ParseOutcome::NotAScriptCommand);
    // Metadata beyond the first 60 lines is not seen.
    let late = format!("{}# @raycast.title Late\n# @raycast.mode compact\n", "\n".repeat(60));
    assert_eq!(parse("a.ps1", &late), ParseOutcome::NotAScriptCommand);
    let on_time = format!("{}# @raycast.title On Time\n# @raycast.mode compact\n", "\n".repeat(57));
    assert!(matches!(parse("a.ps1", &on_time), ParseOutcome::Command { .. }));
}

#[test]
fn platform_filter() {
    let base = "# @raycast.schemaVersion 1\n# @raycast.title T\n# @raycast.mode compact\n";
    for p in ["macOS", "macos", "darwin", "linux", "[\"macOS\"]"] {
        assert!(matches!(parse("a.sh", &format!("{base}# @raycast.platform {p}\n")), ParseOutcome::Excluded(_)), "{p}");
    }
    for p in ["windows", "Windows", "macOS, windows", "[\"macOS\", \"Windows\"]", "win32"] {
        assert!(matches!(parse("a.sh", &format!("{base}# @raycast.platform {p}\n")), ParseOutcome::Command { .. }), "{p}");
    }
    // Excluded takes precedence over missing keys: a macOS-only script never warns.
    assert!(matches!(parse("a.sh", "# @raycast.platform macOS\n"), ParseOutcome::Excluded(_)));
}

#[test]
fn refresh_time_parsing() {
    assert_eq!(parse_refresh_time("10s"), Ok(Duration::from_secs(10)));
    assert_eq!(parse_refresh_time(" 5m "), Ok(Duration::from_secs(300)));
    assert_eq!(parse_refresh_time("1h"), Ok(Duration::from_secs(3600)));
    assert_eq!(parse_refresh_time("1d"), Ok(Duration::from_secs(86_400)));
    assert_eq!(parse_refresh_time("2H"), Ok(Duration::from_secs(7200)));
    assert!(parse_refresh_time("10").is_err());
    assert!(parse_refresh_time("abc").is_err());
    assert!(parse_refresh_time("0s").is_err());
    assert!(parse_refresh_time("-5s").is_err());
    assert!(parse_refresh_time("5 seconds").is_err());
    assert!(parse_refresh_time("").is_err());
}

#[test]
fn refresh_time_in_commands() {
    let inline = |extra: &str| command("a.ps1", &format!("# @raycast.schemaVersion 1\n# @raycast.title T\n# @raycast.mode inline\n{extra}"));
    let (cmd, warnings) = inline("# @raycast.refreshTime 10s\n");
    assert_eq!(cmd.refresh_time, Some(Duration::from_secs(10)));
    assert!(warnings.is_empty());

    let (cmd, warnings) = inline("# @raycast.refreshTime 5s\n");
    assert_eq!(cmd.refresh_time, Some(MIN_REFRESH_TIME));
    assert!(warnings[0].contains("below the 10s minimum"), "{warnings:?}");

    let (cmd, warnings) = inline("# @raycast.refreshTime soon\n");
    assert_eq!(cmd.refresh_time, None);
    assert!(warnings.iter().any(|w| w.starts_with("refreshTime:")), "{warnings:?}");
    assert!(warnings.iter().any(|w| w.contains("behaves like compact")), "{warnings:?}");
    assert_eq!(cmd.effective_mode(), OutputMode::Compact);
    assert!(!cmd.auto_refreshes());

    let (cmd, warnings) = inline("");
    assert_eq!(cmd.refresh_time, None);
    assert_eq!(warnings.len(), 1);

    let (cmd, warnings) =
        command("a.ps1", "# @raycast.schemaVersion 1\n# @raycast.title T\n# @raycast.mode compact\n# @raycast.refreshTime 1m\n");
    assert_eq!(cmd.refresh_time, None);
    assert!(warnings[0].contains("only used by inline"), "{warnings:?}");
}

#[test]
fn argument_json() {
    let a = parse_argument(r#"{ "type": "text", "placeholder": "Query" }"#).unwrap();
    assert_eq!(a, ScriptArgument {
        kind: ArgumentKind::Text,
        placeholder: "Query".into(),
        optional: false,
        percent_encoded: false,
        data: vec![],
    });
    let a = parse_argument(r#"{"type":"password","placeholder":"PIN","optional":"true","percentEncoded":true}"#).unwrap();
    assert_eq!(a.kind, ArgumentKind::Password);
    assert!(a.optional && a.percent_encoded);
    let a = parse_argument(r#"{ "type": "text", "secure": true }"#).unwrap();
    assert_eq!(a.kind, ArgumentKind::Password);
    assert_eq!(a.placeholder, "");
    let a = parse_argument(r#"{ "placeholder": "no type" }"#).unwrap();
    assert_eq!(a.kind, ArgumentKind::Text);
    let a = parse_argument(r#"{ "type": "Dropdown", "data": ["a", {"title": "B", "value": 2}, {"value": "c"}] }"#).unwrap();
    assert_eq!(a.data, vec![
        DropdownOption { title: "a".into(), value: "a".into() },
        DropdownOption { title: "B".into(), value: "2".into() },
        DropdownOption { title: "c".into(), value: "c".into() },
    ]);

    assert!(parse_argument("not json").unwrap_err().starts_with("invalid JSON"));
    assert_eq!(parse_argument("[1]").unwrap_err(), "expected a JSON object");
    assert!(parse_argument(r#"{ "type": "file" }"#).unwrap_err().contains("unknown type `file`"));
    assert!(parse_argument(r#"{ "type": 3 }"#).is_err());
    assert!(parse_argument(r#"{ "type": "dropdown" }"#).unwrap_err().contains("non-empty `data`"));
    assert!(parse_argument(r#"{ "type": "dropdown", "data": [] }"#).is_err());
    assert!(parse_argument(r#"{ "type": "dropdown", "data": [{}] }"#).is_err());
    assert!(parse_argument(r#"{ "optional": "maybe" }"#).unwrap_err().contains("`optional`"));
    assert!(parse_argument(r#"{ "placeholder": 1 }"#).unwrap_err().contains("`placeholder`"));
}

#[test]
fn argument_declarations_in_commands() {
    let base = "# @raycast.schemaVersion 1\n# @raycast.title T\n# @raycast.mode compact\n";
    let gap = format!("{base}# @raycast.argument2 {{ \"type\": \"text\" }}\n");
    assert_eq!(invalid("a.ps1", &gap), "argument2 is declared but argument1 is missing");
    let bad = format!("{base}# @raycast.argument1 {{ bad json\n");
    assert!(invalid("a.ps1", &bad).starts_with("argument1: invalid JSON"));
    let four = format!(
        "{base}# @raycast.argument1 {{}}\n# @raycast.argument2 {{}}\n# @raycast.argument3 {{}}\n# @raycast.argument4 {{}}\n"
    );
    let (cmd, warnings) = command("a.ps1", &four);
    assert_eq!(cmd.arguments.len(), 3);
    assert!(warnings.iter().any(|w| w.contains("argument4")), "{warnings:?}");
    let (cmd, _) = command("a.ps1", base);
    assert!(cmd.arguments.is_empty() && !cmd.has_required_arguments());
}

#[test]
fn needs_confirmation_values() {
    let with = |v: &str| command("a.ps1", &format!("# @raycast.schemaVersion 1\n# @raycast.title T\n# @raycast.mode compact\n# @raycast.needsConfirmation {v}\n"));
    assert!(with("true").0.needs_confirmation);
    assert!(with("YES").0.needs_confirmation);
    assert!(!with("false").0.needs_confirmation);
    let (cmd, warnings) = with("sometimes");
    assert!(!cmd.needs_confirmation);
    assert!(warnings[0].contains("needsConfirmation"));
}

#[test]
fn icons() {
    let dir = Path::new(r"C:\scripts\pkg");
    assert_eq!(icon_for_tests("🚀", dir), Some(ScriptIcon::Emoji("🚀".into())));
    assert_eq!(icon_for_tests("  💾  ", dir), Some(ScriptIcon::Emoji("💾".into())));
    assert_eq!(icon_for_tests("https://x.y/i.png", dir), Some(ScriptIcon::Url("https://x.y/i.png".into())));
    assert_eq!(icon_for_tests("images/icon.png", dir), Some(ScriptIcon::File(PathBuf::from(r"C:\scripts\pkg\images\icon.png"))));
    assert_eq!(icon_for_tests("icon.png", dir), Some(ScriptIcon::File(PathBuf::from(r"C:\scripts\pkg\icon.png"))));
    assert_eq!(icon_for_tests("../shared/i.ico", dir), Some(ScriptIcon::File(PathBuf::from(r"C:\scripts\shared\i.ico"))));
    assert_eq!(icon_for_tests(r"D:\icons\a.jpg", dir), Some(ScriptIcon::File(PathBuf::from(r"D:\icons\a.jpg"))));
    let home = std::env::var("USERPROFILE").unwrap();
    assert_eq!(icon_for_tests("~/i.png", dir), Some(ScriptIcon::File(PathBuf::from(format!("{home}\\i.png")))));
    assert_eq!(icon_for_tests("", dir), None);
}

#[test]
fn current_directory_expansion() {
    let with = |v: &str| {
        command("a.ps1", &format!("# @raycast.schemaVersion 1\n# @raycast.title T\n# @raycast.mode compact\n# @raycast.currentDirectoryPath {v}\n")).0
    };
    assert_eq!(with(r"D:\work").current_dir, Some(PathBuf::from(r"D:\work")));
    assert_eq!(with("sub/dir").current_dir, Some(PathBuf::from(r"C:\scripts\sub\dir")));
    assert_eq!(with("..").current_dir, Some(PathBuf::from(r"C:\")));
    let temp = std::env::var("TEMP").unwrap();
    assert_eq!(with("%TEMP%/x").current_dir, Some(PathBuf::from(format!("{temp}\\x"))));
    assert_eq!(with("$TEMP").current_dir, Some(PathBuf::from(temp)));
    // Missing directory falls back to the script's folder at run time.
    let cmd = with(r"C:\definitely\not\here");
    assert_eq!(cmd.working_dir(), PathBuf::from(r"C:\scripts"));
}

#[test]
fn ids_are_stable_and_case_insensitive() {
    let a = script_id(Path::new(r"C:\Scripts\Hello.ps1"));
    assert_eq!(a, script_id(Path::new(r"c:\scripts\hello.ps1")));
    assert_eq!(a, script_id(Path::new("C:/Scripts/Hello.ps1")));
    assert_ne!(a, script_id(Path::new(r"C:\Scripts\Hello2.ps1")));
    assert_eq!(a, "script:5b3776a9b9f14c5a", "id derivation must never change");
}

#[test]
fn output_mode_strings() {
    for mode in [OutputMode::FullOutput, OutputMode::Compact, OutputMode::Silent, OutputMode::Inline] {
        assert_eq!(OutputMode::parse(mode.as_str()), Some(mode));
        assert_eq!(OutputMode::parse(&mode.as_str().to_uppercase()), Some(mode));
    }
    assert_eq!(OutputMode::parse("full"), None);
}

// ---------------------------------------------------------------------------
// Discovery
// ---------------------------------------------------------------------------

#[test]
fn discovers_scripts_one_level_deep() {
    let dir = TempDir::new("discover");
    dir.write("zeta.ps1", "# @raycast.schemaVersion 1\n# @raycast.title Zeta\n# @raycast.mode compact\n");
    dir.write("pkg/alpha.bat", "@echo off\r\nREM @raycast.schemaVersion 1\r\nREM @raycast.title alpha\r\nREM @raycast.mode silent\r\n");
    dir.write("pkg/deep/gamma.py", "# @raycast.schemaVersion 1\n# @raycast.title Gamma\n# @raycast.mode compact\n");
    dir.write("notes.txt", "# @raycast.title Not A Script\n# @raycast.mode compact\n");
    dir.write("edit-me.template.ps1", "# @raycast.title Template\n# @raycast.mode compact\n");
    dir.write("broken.ps1", "# @raycast.schemaVersion 1\n# @raycast.mode compact\n");
    dir.write("helper.sh", "#!/bin/bash\necho helper\n");
    dir.write("mac.sh", "# @raycast.title Mac\n# @raycast.mode compact\n# @raycast.platform macOS\n");
    dir.write(".hidden.ps1", "# @raycast.title Hidden\n# @raycast.mode compact\n");
    dir.write("node_modules/dep.js", "// @raycast.title Dep\n// @raycast.mode compact\n");
    // UTF-16LE with BOM, as Windows PowerShell ISE saves files.
    let utf16: Vec<u8> = [0xFF, 0xFE]
        .into_iter()
        .chain("# @raycast.schemaVersion 1\n# @raycast.title Beta\n# @raycast.mode compact\n".encode_utf16().flat_map(u16::to_le_bytes))
        .collect();
    dir.write("beta.ps1", utf16);

    let found = discover(&[dir.path().to_path_buf(), PathBuf::from(r"C:\definitely\missing\folder")]);
    let titles: Vec<&str> = found.commands.iter().map(|c| c.title.as_str()).collect();
    assert_eq!(titles, ["alpha", "Beta", "Zeta"], "{titles:?}");
    assert!(found.commands.iter().all(|c| c.path.is_absolute()));

    let warn = |needle: &str| found.warnings.iter().any(|(p, w)| p.to_string_lossy().contains(needle) && w.contains("skipped: missing required key `title`"));
    assert!(warn("broken.ps1"), "{:?}", found.warnings);
    assert!(found.warnings.iter().any(|(p, w)| p.ends_with("folder") && w.contains("cannot read folder")), "{:?}", found.warnings);
    assert_eq!(found.warnings.len(), 2, "{:?}", found.warnings);

    // Same folder listed twice yields each script once; ids are stable across runs.
    let again = discover(&[dir.path().to_path_buf(), dir.path().to_path_buf()]);
    assert_eq!(again.commands.len(), 3);
    assert_eq!(
        again.commands.iter().map(|c| &c.id).collect::<Vec<_>>(),
        found.commands.iter().map(|c| &c.id).collect::<Vec<_>>()
    );
}

// ---------------------------------------------------------------------------
// Running
// ---------------------------------------------------------------------------

#[test]
fn marshals_arguments() {
    let (cmd, _) = command("hello.ps1", FULL_PS1);
    let s = |v: &[&str]| v.iter().map(|s| (*s).to_owned()).collect::<Vec<_>>();
    assert_eq!(marshal_args(&cmd, &s(&["a b&c"])).unwrap(), s(&["a%20b%26c"]));
    assert_eq!(marshal_args(&cmd, &s(&["x", "", "pw"])).unwrap(), s(&["x", "", "pw"]));
    assert_eq!(marshal_args(&cmd, &s(&["x", "f"])).unwrap(), s(&["x", "f"]));
    assert_eq!(marshal_args(&cmd, &s(&["x", "", ""])).unwrap(), s(&["x"]), "trailing empties dropped");
    assert_eq!(marshal_args(&cmd, &s(&["x", "f", "p", "extra"])).unwrap(), s(&["x", "f", "p", "extra"]));
    assert!(matches!(marshal_args(&cmd, &s(&[])), Err(RunError::MissingArgument(0))));
    assert!(matches!(marshal_args(&cmd, &s(&[""])), Err(RunError::MissingArgument(0))));
    assert_eq!(RunError::MissingArgument(0).to_string(), "argument 1 is required");
    let (plain, _) = command("p.bat", "REM @raycast.title P\nREM @raycast.mode compact\n");
    assert_eq!(marshal_args(&plain, &s(&["1", "2"])).unwrap(), s(&["1", "2"]));
}

#[test]
fn runs_a_batch_file_with_arguments() {
    let dir = TempDir::new("bat");
    let cmd = bat(&dir, "echo.bat", "echo first %1 %2\necho.\necho    \necho last line\n>&2 echo err line\ncd\nexit /b 3");
    let handle = run(&cmd, &["hello".into(), "wor ld".into()], RunOptions::new()).unwrap();
    assert!(handle.pid() > 0);
    let result = handle.wait_timeout(Duration::from_secs(30)).expect("finished");
    assert!(!handle.is_running());
    assert_eq!(handle.try_result().as_ref(), Some(&result));
    assert_eq!(result.exit_code, Some(3), "{result:?}");
    assert!(!result.success() && !result.timed_out && !result.cancelled);
    assert_eq!(result.first_line().as_deref(), Some("first hello \"wor ld\""));
    assert_eq!(result.last_line().as_deref(), Some(dir.path().to_str().unwrap()), "working dir is the script's folder");
    assert!(result.stdout.contains("last line"));
    assert_eq!(result.stderr.trim(), "err line");
    assert_eq!(result.error_line().as_deref(), Some("err line"));
    assert!(result.duration > Duration::ZERO && result.duration < Duration::from_secs(30));
    assert!(!result.stdout_truncated && !result.stderr_truncated);
}

#[test]
fn runs_powershell_with_arguments_env_and_unicode() {
    let dir = TempDir::new("ps1");
    let meta = "# @raycast.argument1 { \"type\": \"text\", \"percentEncoded\": true }\n# @raycast.argument2 { \"type\": \"text\", \"optional\": true }";
    let body = "param($a, $b)\nWrite-Output \"\u{1b}[32mfirst\u{1b}[0m $a|$b\"\nWrite-Output ''\nWrite-Output \"env=$env:SAURON_TEST_VAR id=$env:SAURON_SCRIPT_ID\"\nWrite-Output 'héllo'\n[Console]::Error.WriteLine('oops')\nexit 0";
    let cmd = ps1(&dir, "args.ps1", meta, body);
    let options = RunOptions::new().env("SAURON_TEST_VAR", "forty two");
    let result = run_to_end(&cmd, &["a b&c", "wor ld"], options);
    assert_eq!(result.exit_code, Some(0), "{result:?}");
    assert!(result.success());
    assert_eq!(result.first_line().as_deref(), Some("first a%20b%26c|wor ld"));
    assert!(result.first_raw_line().unwrap().contains("\u{1b}[32m"), "{:?}", result.first_raw_line());
    assert_eq!(result.last_line().as_deref(), Some("héllo"), "{result:?}");
    assert!(result.stdout.contains(&format!("env=forty two id={}", cmd.id)), "{}", result.stdout);
    assert_eq!(result.stderr.trim(), "oops");
    assert_eq!(result.error_line(), None);
}

#[test]
fn missing_required_argument_is_an_error_before_spawning() {
    let dir = TempDir::new("reqarg");
    let cmd = ps1(&dir, "req.ps1", "# @raycast.argument1 { \"type\": \"text\" }", "exit 0");
    match run(&cmd, &[], RunOptions::new()) {
        Err(RunError::MissingArgument(0)) => {}
        other => panic!("{other:?}"),
    }
}

#[test]
fn uses_current_directory_path_when_it_exists() {
    let dir = TempDir::new("cwd");
    std::fs::create_dir_all(dir.path().join("work")).unwrap();
    let cmd = bat(&dir, "cwd.bat", "cd");
    let mut cmd = cmd;
    cmd.current_dir = Some(dir.path().join("work"));
    let result = run_to_end(&cmd, &[], RunOptions::new());
    assert_eq!(result.last_line().as_deref(), Some(dir.path().join("work").to_str().unwrap()));
}

#[test]
fn timeout_kills_the_whole_tree() {
    let dir = TempDir::new("timeout");
    // ping is a grandchild of our cmd.exe; it would run for ~30 s on its own.
    let cmd = bat(&dir, "slow.bat", "echo started\nping -n 31 127.0.0.1 >nul\necho never");
    let handle = run(&cmd, &[], RunOptions::new().timeout(Duration::from_millis(700))).unwrap();
    let pid = handle.pid();
    assert!(wait_until(Duration::from_secs(5), || !child_process_names(pid).is_empty()), "ping never started");
    assert!(handle.is_running());
    let result = handle.wait_timeout(Duration::from_secs(20)).expect("finished");
    assert!(result.timed_out && !result.cancelled, "{result:?}");
    assert_eq!(result.exit_code, None);
    assert_eq!(result.first_line().as_deref(), Some("started"));
    assert!(!result.stdout.contains("never"));
    assert!(result.duration < Duration::from_secs(10), "{:?}", result.duration);
    assert_eq!(result.error_line().as_deref(), Some("timed out"));
    assert!(wait_until(Duration::from_secs(5), || child_process_names(pid).is_empty()), "grandchild survived the job kill");
}

#[test]
fn cancel_kills_the_whole_tree() {
    let dir = TempDir::new("cancel");
    let cmd = bat(&dir, "slow.bat", "echo started\nping -n 31 127.0.0.1 >nul\necho never");
    let handle = run(&cmd, &[], RunOptions::new().timeout(Duration::ZERO)).unwrap();
    let pid = handle.pid();
    assert!(wait_until(Duration::from_secs(5), || !child_process_names(pid).is_empty()), "ping never started");
    assert_eq!(handle.try_result(), None);
    assert_eq!(handle.wait_timeout(Duration::from_millis(50)), None);
    handle.cancel();
    handle.cancel(); // idempotent
    let result = handle.wait_timeout(Duration::from_secs(20)).expect("finished");
    assert!(result.cancelled && !result.timed_out, "{result:?}");
    assert_eq!(result.exit_code, None);
    assert_eq!(result.first_line().as_deref(), Some("started"));
    assert!(result.duration < Duration::from_secs(10));
    assert!(wait_until(Duration::from_secs(5), || child_process_names(pid).is_empty()), "grandchild survived the job kill");
    handle.cancel(); // after completion: no-op
    assert!(!handle.is_running());
}

#[test]
fn output_is_capped_at_one_megabyte() {
    let dir = TempDir::new("cap");
    let cmd = ps1(&dir, "big.ps1", "", "$line = 'x' * 65536\nfor ($i = 0; $i -lt 40; $i++) { Write-Output $line }\n[Console]::Error.Write('e' * 2000000)\nWrite-Output 'tail'");
    let result = run_to_end(&cmd, &[], RunOptions::new());
    assert_eq!(result.exit_code, Some(0), "{}", result.stderr.len());
    assert!(result.stdout_truncated && result.stderr_truncated, "{result:?}");
    assert!(result.stdout.len() <= OUTPUT_LIMIT, "{}", result.stdout.len());
    assert!(result.stderr.len() <= OUTPUT_LIMIT);
    assert!(result.stdout.len() >= OUTPUT_LIMIT - 4, "{}", result.stdout.len());
    assert!(!result.stdout.contains("tail"));
}

#[test]
fn notify_callback_fires_once() {
    let dir = TempDir::new("notify");
    let cmd = bat(&dir, "n.bat", "echo done");
    let count = Arc::new(AtomicUsize::new(0));
    let c = Arc::clone(&count);
    let options = RunOptions::new().notify(Arc::new(move || {
        c.fetch_add(1, Ordering::SeqCst);
    }));
    let handle = run(&cmd, &[], options).unwrap();
    let result = handle.wait_timeout(Duration::from_secs(30)).unwrap();
    assert!(result.success());
    assert!(wait_until(Duration::from_secs(2), || count.load(Ordering::SeqCst) == 1));
    assert_eq!(handle.wait(), result);
}

#[test]
fn detached_grandchild_does_not_hang_the_result_and_survives_normal_exit() {
    let dir = TempDir::new("detached");
    // `start /b` leaves a ping (holding our stdout pipe) running after cmd.exe exits,
    // like a script that opens an app on purpose. It must neither delay the result
    // nor be killed along with the job.
    let cmd = bat(&dir, "detach.bat", "start /b ping -n 6 127.0.0.1 >nul\necho parent done");
    let started = Instant::now();
    let handle = run(&cmd, &[], RunOptions::new()).unwrap();
    let pid = handle.pid();
    let result = handle.wait_timeout(Duration::from_secs(30)).expect("finished");
    assert!(result.success(), "{result:?}");
    assert_eq!(result.last_line().as_deref(), Some("parent done"));
    assert!(started.elapsed() < Duration::from_secs(4), "waited for the detached child: {:?}", started.elapsed());
    assert!(child_process_names(pid).iter().any(|n| n == "ping.exe"), "detached child was killed on normal exit");
    // Leave the machine clean: ping ends by itself after ~5 s.
    assert!(wait_until(Duration::from_secs(15), || child_process_names(pid).is_empty()));
}

#[test]
fn run_result_line_helpers() {
    let r = RunResult {
        exit_code: Some(0),
        stdout: "\n  \n\u{1b}[1mfirst\u{1b}[0m line\nmiddle\n\u{1b}[31m last \u{1b}[0m\n\n".into(),
        ..Default::default()
    };
    assert_eq!(r.first_line().as_deref(), Some("first line"));
    assert_eq!(r.first_raw_line(), Some("\u{1b}[1mfirst\u{1b}[0m line"));
    assert_eq!(r.last_line().as_deref(), Some("last"));
    assert!(r.success());
    let empty = RunResult { exit_code: Some(0), ..Default::default() };
    assert_eq!(empty.first_line(), None);
    assert_eq!(empty.last_line(), None);
    let failed = RunResult { exit_code: Some(7), stdout: "out".into(), ..Default::default() };
    assert_eq!(failed.error_line().as_deref(), Some("out"));
    let silent_fail = RunResult { exit_code: Some(7), ..Default::default() };
    assert_eq!(silent_fail.error_line().as_deref(), Some("exited with code 7"));
}

// ---------------------------------------------------------------------------
// InlineRefresher
// ---------------------------------------------------------------------------

#[test]
fn inline_refresher_runs_and_reruns() {
    let dir = TempDir::new("refresher");
    let mut tick = bat(&dir, "tick.bat", "echo tick %RANDOM%%TIME%\necho second line");
    tick.mode = OutputMode::Inline;
    tick.refresh_time = Some(Duration::from_millis(300));
    let mut failing = bat(&dir, "fail.bat", ">&2 echo boom\nexit /b 9");
    failing.mode = OutputMode::Inline;
    failing.refresh_time = Some(Duration::from_millis(300));
    let not_inline = bat(&dir, "plain.bat", "echo nope");

    let notified = Arc::new(AtomicUsize::new(0));
    let n = Arc::clone(&notified);
    let refresher = InlineRefresher::new(RefresherOptions {
        timeout: Duration::from_secs(10),
        notify: Some(Arc::new(move || {
            n.fetch_add(1, Ordering::SeqCst);
        })),
        min_interval: Duration::from_millis(100),
    });
    assert_eq!(refresher.generation(), 0);
    assert_eq!(refresher.get(&tick.id), None);

    refresher.set_commands(vec![tick.clone(), failing.clone(), not_inline.clone(), tick.clone()]);
    let mut tracked = refresher.tracked();
    tracked.sort();
    let mut expected = vec![tick.id.clone(), failing.id.clone()];
    expected.sort();
    assert_eq!(tracked, expected);

    assert!(wait_until(Duration::from_secs(20), || refresher.get(&tick.id).is_some() && refresher.get(&failing.id).is_some()));
    let first = refresher.get(&tick.id).unwrap();
    assert!(first.text.starts_with("tick "), "{first:?}");
    assert!(first.ok && first.exit_code == Some(0));
    assert_eq!(first.raw, first.text);
    let fail = refresher.get(&failing.id).unwrap();
    assert!(!fail.ok && fail.exit_code == Some(9), "{fail:?}");
    assert_eq!(fail.text, "boom");
    assert_eq!(refresher.get(&not_inline.id), None);
    let gen_after_first = refresher.generation();
    assert!(gen_after_first >= 2);
    assert!(notified.load(Ordering::SeqCst) >= 2);

    // A second run happens on the schedule and changes the line.
    assert!(wait_until(Duration::from_secs(20), || refresher.get(&tick.id).is_some_and(|o| o.updated_at != first.updated_at)));
    let second = refresher.get(&tick.id).unwrap();
    assert_ne!(second.text, first.text);
    assert!(refresher.generation() > gen_after_first);

    // Explicit refresh re-runs promptly.
    let before = refresher.get(&tick.id).unwrap().updated_at;
    refresher.refresh(&tick.id);
    assert!(wait_until(Duration::from_secs(20), || refresher.get(&tick.id).is_some_and(|o| o.updated_at != before)));

    // Removing a command drops its cache and bumps the generation.
    let g = refresher.generation();
    refresher.set_commands(vec![tick.clone()]);
    assert_eq!(refresher.get(&failing.id), None);
    assert!(refresher.generation() > g);
    assert_eq!(refresher.tracked(), vec![tick.id.clone()]);

    refresher.stop();
    refresher.stop();
    let g = refresher.generation();
    std::thread::sleep(Duration::from_millis(400));
    assert_eq!(refresher.generation(), g, "stopped refresher must not keep running scripts");
}

#[test]
fn inline_refresher_reports_start_failures() {
    let dir = TempDir::new("refresher-fail");
    let mut cmd = ps1(&dir, "needs-arg.ps1", "# @raycast.argument1 { \"type\": \"text\" }", "exit 0");
    cmd.mode = OutputMode::Inline;
    cmd.refresh_time = Some(Duration::from_secs(10));
    let refresher = InlineRefresher::new(RefresherOptions { min_interval: Duration::from_millis(100), ..Default::default() });
    refresher.set_commands(vec![cmd.clone()]);
    assert!(wait_until(Duration::from_secs(10), || refresher.get(&cmd.id).is_some()));
    let out = refresher.get(&cmd.id).unwrap();
    assert!(!out.ok);
    assert_eq!(out.text, "argument 1 is required");
    drop(refresher);
}
