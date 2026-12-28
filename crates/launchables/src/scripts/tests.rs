use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use super::metadata::{Platform, icon_for_tests, keys_for_tests};
use super::runner::marshal_args;
use super::*;
use crate::util::TempDir;

/// The scripts these tests run, as batch files and PowerShell or as shell scripts that do the
/// same, plus the tests that only make sense on one system.
#[cfg(target_os = "macos")]
#[path = "tests/mac.rs"]
mod os;
#[cfg(windows)]
#[path = "tests/win.rs"]
mod os;

use os::path;

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

fn parse(name: &str, source: &str) -> ParseOutcome {
    parse_script(&path("/scripts").join(name), source)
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

fn run_to_end(command: &ScriptCommand, args: &[&str], options: RunOptions) -> RunResult {
    let args: Vec<String> = args.iter().map(|s| (*s).to_owned()).collect();
    let handle = run(command, &args, options).unwrap();
    handle.wait_timeout(Duration::from_secs(60)).expect("script did not finish in time")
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
    assert_eq!(cmd.icon_dark, Some(ScriptIcon::File(path("/scripts/icons/dark.png"))));
    assert_eq!(cmd.description.as_deref(), Some("Says hello."));
    assert_eq!(cmd.author.as_deref(), Some("Frodo"));
    assert_eq!(cmd.author_url.as_deref(), Some("https://example.com/frodo"));
    assert!(cmd.needs_confirmation);
    assert_eq!(cmd.refresh_time, None);
    assert_eq!(cmd.interpreter, Interpreter::PowerShell);
    assert_eq!(cmd.path, path("/scripts/hello.ps1"));
    assert!(cmd.id.starts_with("script:") && cmd.id.len() == 7 + 16, "{}", cmd.id);
    let home = PathBuf::from(std::env::var(os::HOME).unwrap());
    assert_eq!(cmd.current_dir, Some(home.join("Desktop")));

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
    assert_eq!(keys_for_tests("d.applescript", dashes).len(), 3);
}

#[test]
fn sauron_prefix_overrides_raycast_and_first_occurrence_wins() {
    let src = "# @raycast.schemaVersion 1\n# @raycast.title Raycast Title\n# @sauron.title Sauron Title\n# @raycast.mode compact\n# @raycast.mode silent\n# @Raycast.Description case\n";
    let (cmd, _) = command("x.py", src);
    assert_eq!(cmd.title, "Sauron Title");
    assert_eq!(cmd.mode, OutputMode::Compact);
    assert_eq!(cmd.description.as_deref(), Some("case"));
    let keys = keys_for_tests("x.py", src);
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
fn applescript_block_comments() {
    let src = "(*\n * @raycast.schemaVersion 1\n@raycast.title Block *)\n(* @raycast.mode silent *)\n-- @raycast.packageName Foo (*)\n";
    let with_shebang = format!("#!/usr/bin/osascript\n{src}");
    for (name, src) in [("a.applescript", src), ("a.SCPT", src), ("tool", &with_shebang), ("a.sh", &with_shebang)] {
        let keys = keys_for_tests(name, src);
        let get = |key: &str| keys.iter().find(|(_, k, _)| k == key).map(|(_, _, v)| v.as_str());
        assert_eq!(get("schemaversion"), Some("1"), "{name}");
        assert_eq!(get("title"), Some("Block"), "{name}");
        assert_eq!(get("mode"), Some("silent"), "{name}");
        assert_eq!(get("packagename"), Some("Foo (*)"), "{name}: only blocks end with `*)`");
    }
    // The closing mark of one language doesn't end the block of another.
    let js = "/*\n * matches **(*)\n * @raycast.title Still In The Block\n */\n@raycast.mode silent\n";
    assert_eq!(keys_for_tests("a.js", js), [(false, "title".to_owned(), "Still In The Block".to_owned())]);
}

#[test]
fn other_languages_have_no_applescript_blocks() {
    // In a shell, `(*)` is a pattern that matches everything and not the start of a comment.
    let meta = "# @raycast.schemaVersion 1\n# @raycast.title After Code\n# @raycast.mode compact\n";
    let src = format!("#!/bin/bash\ncase \"$1\" in\n  (*) ;;\nesac\n{meta}");
    assert_eq!(command("case.sh", &src).0.title, "After Code");
    for name in ["a.sh", "a.ps1", "a.py", "a.js", "a.bat"] {
        assert_eq!(keys_for_tests(name, &format!("(*\n{meta}")).len(), 3, "{name}");
        assert!(keys_for_tests(name, "(* @raycast.title Code *)\n").is_empty(), "{name}");
    }
}

#[test]
fn text_after_an_at_sign_can_be_anything() {
    // Cutting these at the length of `raycast.` would end in the middle of a character.
    for line in ["# @ééééé", "# @日本語日本語", "# @raycasté.x", "# @", "# @sauron", "# @👁👁👁"] {
        assert_eq!(parse("a.sh", line), ParseOutcome::NotAScriptCommand, "{line}");
    }
}

#[test]
fn platform_values() {
    for value in ["windows", "Windows", "[\"Windows\"]", "win32"] {
        assert!(Platform::Windows.is_in(value) && !Platform::MacOs.is_in(value), "{value}");
    }
    for value in ["macOS", "macos", "darwin", "Mac OS", "[\"macOS\"]"] {
        assert!(Platform::MacOs.is_in(value) && !Platform::Windows.is_in(value), "{value}");
    }
    for value in ["macOS, windows", "[\"macOS\", \"Windows\"]", "windows/mac"] {
        assert!(Platform::MacOs.is_in(value) && Platform::Windows.is_in(value), "{value}");
    }
    for value in ["linux", "machine", "winter"] {
        assert!(!Platform::MacOs.is_in(value) && !Platform::Windows.is_in(value), "{value}");
    }
}

#[test]
fn platform_filter() {
    let base = "# @raycast.schemaVersion 1\n# @raycast.title T\n# @raycast.mode compact\n";
    let (ours, other, reason) =
        if cfg!(windows) { ("Windows", "macOS", "platform `macOS` excludes Windows") } else { ("macOS", "windows", "platform `windows` excludes macOS") };
    let with = |platform: &str| parse("a.sh", &format!("{base}# @raycast.platform {platform}\n"));
    assert_eq!(with(other), ParseOutcome::Excluded(reason.to_owned()));
    assert!(matches!(with("linux"), ParseOutcome::Excluded(_)));
    assert!(matches!(with(ours), ParseOutcome::Command { .. }));
    assert!(matches!(with("macOS, windows"), ParseOutcome::Command { .. }));
    assert!(matches!(parse("a.sh", base), ParseOutcome::Command { .. }), "no platform means every platform");
    // Excluded takes precedence over missing keys: a script for another system never warns.
    assert!(matches!(parse("a.sh", &format!("# @raycast.platform {other}\n")), ParseOutcome::Excluded(_)));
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
    let dir = path("/scripts/pkg");
    let icon = |value: &str| icon_for_tests(value, &dir);
    let file = |p: &str| Some(ScriptIcon::File(path(p)));
    assert_eq!(icon("🚀"), Some(ScriptIcon::Emoji("🚀".into())));
    assert_eq!(icon("  💾  "), Some(ScriptIcon::Emoji("💾".into())));
    assert_eq!(icon("https://x.y/i.png"), Some(ScriptIcon::Url("https://x.y/i.png".into())));
    assert_eq!(icon("images/icon.png"), file("/scripts/pkg/images/icon.png"));
    assert_eq!(icon("icon.png"), file("/scripts/pkg/icon.png"));
    // Windows resolves `..` in the text, macOS leaves it to the file system.
    assert_eq!(icon("../shared/i.ico"), file(if cfg!(windows) { "/scripts/shared/i.ico" } else { "/scripts/pkg/../shared/i.ico" }));
    let absolute = if cfg!(windows) { r"D:\icons\a.jpg" } else { "/icons/a.jpg" };
    assert_eq!(icon(absolute), Some(ScriptIcon::File(PathBuf::from(absolute))));
    let home = PathBuf::from(std::env::var(os::HOME).unwrap());
    assert_eq!(icon("~/i.png"), Some(ScriptIcon::File(home.join("i.png"))));
    assert_eq!(icon(""), None);
}

#[test]
fn current_directory_expansion() {
    let with = |v: &str| {
        command("a.ps1", &format!("# @raycast.schemaVersion 1\n# @raycast.title T\n# @raycast.mode compact\n# @raycast.currentDirectoryPath {v}\n")).0
    };
    let absolute = if cfg!(windows) { r"D:\work" } else { "/work" };
    assert_eq!(with(absolute).current_dir, Some(PathBuf::from(absolute)));
    assert_eq!(with("sub/dir").current_dir, Some(path("/scripts/sub/dir")));
    assert_eq!(with("..").current_dir, Some(path(if cfg!(windows) { "/" } else { "/scripts/.." })));
    let temp = PathBuf::from(std::env::var(os::TEMP).unwrap());
    assert_eq!(with(&format!("%{}%/x", os::TEMP)).current_dir, Some(temp.join("x")));
    assert_eq!(with(&format!("${}", os::TEMP)).current_dir, Some(temp));
    // Missing directory falls back to the script's folder at run time.
    let cmd = with(path("/definitely/not/here").to_str().unwrap());
    assert_eq!(cmd.working_dir(), path("/scripts"));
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
    let other_system = if cfg!(windows) { "macOS" } else { "Windows" };
    let dir = TempDir::new("discover");
    dir.write(&format!("zeta.{}", os::EXT), "# @raycast.schemaVersion 1\n# @raycast.title Zeta\n# @raycast.mode compact\n");
    dir.write(os::ALPHA.0, os::ALPHA.1);
    dir.write("pkg/deep/gamma.py", "# @raycast.schemaVersion 1\n# @raycast.title Gamma\n# @raycast.mode compact\n");
    dir.write("notes.txt", "# @raycast.title Not A Script\n# @raycast.mode compact\n");
    dir.write(&format!("edit-me.template.{}", os::EXT), "# @raycast.title Template\n# @raycast.mode compact\n");
    dir.write(&format!("broken.{}", os::EXT), "# @raycast.schemaVersion 1\n# @raycast.mode compact\n");
    dir.write("helper.sh", "#!/bin/bash\necho helper\n");
    dir.write("other.sh", format!("# @raycast.title Other\n# @raycast.mode compact\n# @raycast.platform {other_system}\n"));
    dir.write(&format!(".hidden.{}", os::EXT), "# @raycast.title Hidden\n# @raycast.mode compact\n");
    dir.write("node_modules/dep.js", "// @raycast.title Dep\n// @raycast.mode compact\n");
    // UTF-16LE with BOM, as Windows PowerShell ISE saves files.
    let utf16: Vec<u8> = [0xFF, 0xFE]
        .into_iter()
        .chain("# @raycast.schemaVersion 1\n# @raycast.title Beta\n# @raycast.mode compact\n".encode_utf16().flat_map(u16::to_le_bytes))
        .collect();
    dir.write(&format!("beta.{}", os::EXT), utf16);

    let found = discover(&[dir.path().to_path_buf(), path("/definitely/missing/folder")]);
    let titles: Vec<&str> = found.commands.iter().map(|c| c.title.as_str()).collect();
    assert_eq!(titles, ["alpha", "Beta", "Zeta"], "{titles:?}");
    assert!(found.commands.iter().all(|c| c.path.is_absolute()));

    let warn = |needle: &str| found.warnings.iter().any(|(p, w)| p.to_string_lossy().contains(needle) && w.contains("skipped: missing required key `title`"));
    assert!(warn("broken."), "{:?}", found.warnings);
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
fn runs_a_script_with_arguments() {
    let dir = TempDir::new("args");
    let cmd = os::shell(&dir, "echo", os::ECHO);
    let handle = run(&cmd, &["hello".into(), "wor ld".into()], RunOptions::new()).unwrap();
    assert!(handle.pid() > 0);
    let result = handle.wait_timeout(Duration::from_secs(30)).expect("finished");
    assert!(!handle.is_running());
    assert_eq!(handle.try_result().as_ref(), Some(&result));
    assert_eq!(result.exit_code, Some(3), "{result:?}");
    assert!(!result.success() && !result.timed_out && !result.cancelled);
    assert_eq!(result.first_line().as_deref(), Some(os::ECHO_FIRST_LINE));
    assert_eq!(result.last_line().as_deref(), Some(dir.path().to_str().unwrap()), "working dir is the script's folder");
    assert!(result.stdout.contains("last line"));
    assert_eq!(result.stderr.trim(), "err line");
    assert_eq!(result.error_line().as_deref(), Some("err line"));
    assert!(result.duration > Duration::ZERO && result.duration < Duration::from_secs(30));
    assert!(!result.stdout_truncated && !result.stderr_truncated);
}

#[test]
fn passes_arguments_env_and_unicode() {
    let dir = TempDir::new("unicode");
    let cmd = os::unicode(&dir);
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
    let cmd = os::needs_argument(&dir);
    match run(&cmd, &[], RunOptions::new()) {
        Err(RunError::MissingArgument(0)) => {}
        other => panic!("{other:?}"),
    }
}

#[test]
fn arguments_no_program_can_receive_are_an_error() {
    let dir = TempDir::new("nul");
    let cmd = os::shell(&dir, "nul", "echo never");
    match run(&cmd, &["a\0b".into()], RunOptions::new()) {
        Err(RunError::Spawn { source, .. }) => assert_eq!(source.kind(), std::io::ErrorKind::InvalidInput),
        other => panic!("{other:?}"),
    }
}

#[test]
fn uses_current_directory_path_when_it_exists() {
    let dir = TempDir::new("cwd");
    std::fs::create_dir_all(dir.path().join("work")).unwrap();
    let mut cmd = os::shell(&dir, "cwd", os::PRINT_FOLDER);
    cmd.current_dir = Some(dir.path().join("work"));
    let result = run_to_end(&cmd, &[], RunOptions::new());
    assert_eq!(result.last_line().as_deref(), Some(dir.path().join("work").to_str().unwrap()));
}

#[test]
fn timeout_kills_the_whole_tree() {
    let dir = TempDir::new("timeout");
    let cmd = os::shell(&dir, "slow", os::SLOW);
    let handle = run(&cmd, &[], RunOptions::new().timeout(Duration::from_millis(700))).unwrap();
    let pid = handle.pid();
    assert!(wait_until(Duration::from_secs(5), || !os::children(pid).is_empty()), "the grandchild never started");
    assert!(handle.is_running());
    let result = handle.wait_timeout(Duration::from_secs(20)).expect("finished");
    assert!(result.timed_out && !result.cancelled, "{result:?}");
    assert_eq!(result.exit_code, None);
    assert_eq!(result.first_line().as_deref(), Some("started"));
    assert!(!result.stdout.contains("never"));
    assert!(result.duration < Duration::from_secs(10), "{:?}", result.duration);
    assert_eq!(result.error_line().as_deref(), Some("timed out"));
    assert!(wait_until(Duration::from_secs(5), || os::children(pid).is_empty()), "grandchild survived the kill");
}

#[test]
fn cancel_kills_the_whole_tree() {
    let dir = TempDir::new("cancel");
    let cmd = os::shell(&dir, "slow", os::SLOW);
    let handle = run(&cmd, &[], RunOptions::new().timeout(Duration::ZERO)).unwrap();
    let pid = handle.pid();
    assert!(wait_until(Duration::from_secs(5), || !os::children(pid).is_empty()), "the grandchild never started");
    assert_eq!(handle.try_result(), None);
    assert_eq!(handle.wait_timeout(Duration::from_millis(50)), None);
    handle.cancel();
    handle.cancel(); // idempotent
    let result = handle.wait_timeout(Duration::from_secs(20)).expect("finished");
    assert!(result.cancelled && !result.timed_out, "{result:?}");
    assert_eq!(result.exit_code, None);
    assert_eq!(result.first_line().as_deref(), Some("started"));
    assert!(result.duration < Duration::from_secs(10));
    assert!(wait_until(Duration::from_secs(5), || os::children(pid).is_empty()), "grandchild survived the kill");
    handle.cancel(); // after completion: no-op
    assert!(!handle.is_running());
}

#[test]
fn output_is_capped_at_one_megabyte() {
    let dir = TempDir::new("cap");
    let cmd = os::big_output(&dir);
    let result = run_to_end(&cmd, &[], RunOptions::new());
    assert_eq!(result.exit_code, Some(0), "{}", result.stderr.len());
    assert!(result.stdout_truncated && result.stderr_truncated, "{} {}", result.stdout.len(), result.stderr.len());
    assert!(result.stdout.len() <= OUTPUT_LIMIT, "{}", result.stdout.len());
    assert!(result.stderr.len() <= OUTPUT_LIMIT);
    assert!(result.stdout.len() >= OUTPUT_LIMIT - 4, "{}", result.stdout.len());
    assert!(!result.stdout.contains("tail"));
}

#[test]
fn notify_callback_fires_once() {
    let dir = TempDir::new("notify");
    let cmd = os::shell(&dir, "n", "echo done");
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
    // Leaves a process (holding our stdout pipe) running after the interpreter exits,
    // like a script that opens an app on purpose. It must neither delay the result
    // nor be killed along with the script.
    let cmd = os::shell(&dir, "detach", os::DETACH);
    let started = Instant::now();
    let handle = run(&cmd, &[], RunOptions::new()).unwrap();
    let pid = handle.pid();
    let result = handle.wait_timeout(Duration::from_secs(30)).expect("finished");
    assert!(result.success(), "{result:?}");
    assert_eq!(result.last_line().as_deref(), Some("parent done"));
    // It holds both pipes, but they are waited for together. Counted from the interpreter's end.
    let waited = started.elapsed().saturating_sub(result.duration);
    assert!(waited < Duration::from_millis(2500), "waited for the detached child: {waited:?}");
    assert!(os::children(pid).iter().any(|n| n == os::DETACHED), "detached child was killed on normal exit");
    // Leave the machine clean: it ends by itself after ~5 s.
    assert!(wait_until(Duration::from_secs(15), || os::children(pid).is_empty()));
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
    let mut tick = os::shell(&dir, "tick", os::TICK);
    tick.mode = OutputMode::Inline;
    tick.refresh_time = Some(Duration::from_millis(300));
    let mut failing = os::shell(&dir, "fail", os::FAIL);
    failing.mode = OutputMode::Inline;
    failing.refresh_time = Some(Duration::from_millis(300));
    let not_inline = os::shell(&dir, "plain", "echo nope");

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
    let mut cmd = os::needs_argument(&dir);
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
