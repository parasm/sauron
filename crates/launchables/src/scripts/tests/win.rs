//! Batch files and PowerShell scripts for the shared tests.

use super::*;

pub const HOME: &str = "USERPROFILE";
pub const TEMP: &str = "TEMP";
/// The usual kind of script here.
pub const EXT: &str = "ps1";

pub const ECHO: &str = "echo first %1 %2\necho.\necho    \necho last line\n>&2 echo err line\ncd\nexit /b 3";
/// `cmd.exe` keeps the quotes.
pub const ECHO_FIRST_LINE: &str = "first hello \"wor ld\"";
pub const PRINT_FOLDER: &str = "cd";
/// ping is a grandchild of our cmd.exe; it would run for ~30 s on its own.
pub const SLOW: &str = "echo started\nping -n 31 127.0.0.1 >nul\necho never";
/// `start /b` leaves a ping running after cmd.exe exits.
pub const DETACH: &str = "start /b ping -n 6 127.0.0.1 >nul\necho parent done";
pub const DETACHED: &str = "ping.exe";
pub const TICK: &str = "echo tick %RANDOM%%TIME%\necho second line";
pub const FAIL: &str = ">&2 echo boom\nexit /b 9";

/// A script in a subfolder, for the discovery test.
pub const ALPHA: (&str, &str) =
    ("pkg/alpha.bat", "@echo off\r\nREM @raycast.schemaVersion 1\r\nREM @raycast.title alpha\r\nREM @raycast.mode silent\r\n");

/// `/scripts/a.png` as `C:\scripts\a.png`.
pub fn path(p: &str) -> PathBuf {
    PathBuf::from(format!("C:{}", p.replace('/', "\\")))
}

/// A batch file on disk.
pub fn shell(dir: &TempDir, name: &str, body: &str) -> ScriptCommand {
    let header = "@echo off\r\nREM @raycast.schemaVersion 1\r\nREM @raycast.title Test\r\nREM @raycast.mode fullOutput\r\n";
    script_at(&dir.write(&format!("{name}.bat"), format!("{header}{}\r\n", body.replace('\n', "\r\n"))))
}

fn ps1(dir: &TempDir, name: &str, meta: &str, body: &str) -> ScriptCommand {
    // UTF-8 BOM: Windows PowerShell 5.1 reads BOM-less files as ANSI.
    let header = "\u{FEFF}# @raycast.schemaVersion 1\n# @raycast.title Test\n# @raycast.mode fullOutput\n";
    script_at(&dir.write(name, format!("{header}{meta}\n{body}\n")))
}

pub fn unicode(dir: &TempDir) -> ScriptCommand {
    let meta = "# @raycast.argument1 { \"type\": \"text\", \"percentEncoded\": true }\n# @raycast.argument2 { \"type\": \"text\", \"optional\": true }";
    let body = "param($a, $b)\nWrite-Output \"\u{1b}[32mfirst\u{1b}[0m $a|$b\"\nWrite-Output ''\nWrite-Output \"env=$env:SAURON_TEST_VAR id=$env:SAURON_SCRIPT_ID\"\nWrite-Output 'héllo'\n[Console]::Error.WriteLine('oops')\nexit 0";
    ps1(dir, "args.ps1", meta, body)
}

pub fn needs_argument(dir: &TempDir) -> ScriptCommand {
    ps1(dir, "req.ps1", "# @raycast.argument1 { \"type\": \"text\" }", "exit 0")
}

pub fn big_output(dir: &TempDir) -> ScriptCommand {
    ps1(dir, "big.ps1", "", "$line = 'x' * 65536\nfor ($i = 0; $i -lt 40; $i++) { Write-Output $line }\n[Console]::Error.Write('e' * 2000000)\nWrite-Output 'tail'")
}

/// Names of processes whose parent is `pid` (Toolhelp snapshot).
pub fn children(pid: u32) -> Vec<String> {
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

#[test]
fn ids_are_stable_and_case_insensitive() {
    let a = script_id(Path::new(r"C:\Scripts\Hello.ps1"));
    assert_eq!(a, script_id(Path::new(r"c:\scripts\hello.ps1")));
    assert_eq!(a, script_id(Path::new("C:/Scripts/Hello.ps1")));
    assert_ne!(a, script_id(Path::new(r"C:\Scripts\Hello2.ps1")));
    assert_eq!(a, "script:5b3776a9b9f14c5a", "id derivation must never change");
}

#[test]
fn mac_scripts_are_not_picked_up() {
    let dir = TempDir::new("mac-scripts");
    for name in ["a.rb", "b.swift", "c.applescript", "d.scpt", "e"] {
        dir.write(name, "#!/bin/sh\n# @raycast.title Mac\n# @raycast.mode compact\n");
    }
    let found = discover(&[dir.path().to_path_buf()]);
    assert!(found.commands.is_empty() && found.warnings.is_empty(), "{found:?}");
}
