//! AppleScript, run by the system's `osascript` in a process of its own.
//!
//! A separate process is slower than `NSAppleScript` (some 50 ms to start) but can't block
//! or crash Sauron, works from any thread, and can be stopped when it takes too long. macOS counts
//! what it does as Sauron's: the user sees "Sauron wants to control Music" the first time. That
//! question needs `NSAppleEventsUsageDescription` in the app's `Info.plist`, or macOS refuses
//! without asking.

use std::io::{Read, Write};
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::{self, Receiver};
use std::time::{Duration, Instant};

use crate::{Error, Result};

/// The message of the [`Error::Script`] returned when the user hasn't allowed Sauron to control an
/// app.
pub const NOT_AUTHORIZED: &str =
    "Allow Sauron to control this app under System Settings → Privacy & Security → Automation";

/// Runs an AppleScript and returns what it returns, as text without the final line break.
///
/// The script is ended when it takes longer than `timeout` ([`Error::Timeout`]). A question macOS
/// puts to the user the first time counts towards that; [`crate::permissions::automation`] tells
/// beforehand whether there will be one. Blocks, so call it from a worker thread.
///
/// Put text into scripts with [`quote`] only.
pub fn run_applescript(source: &str, timeout: Duration) -> Result<String> {
    let mut child = Command::new("/usr/bin/osascript")
        .arg("-")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| Error::Os(e.raw_os_error().unwrap_or(libc::EIO), "starting osascript"))?;

    // The pipes are served by threads: with full pipes on both sides everyone would wait forever.
    let stdin = child.stdin.take();
    let source = source.to_owned();
    std::thread::spawn(move || {
        if let Some(mut stdin) = stdin {
            // Fails if osascript ends early; its own error message is then the better one.
            let _ = stdin.write_all(source.as_bytes());
        }
    });
    let output = read_all(child.stdout.take());
    let errors = read_all(child.stderr.take());

    let finished = wait(&mut child, timeout);
    if finished.is_none() {
        let _ = child.kill();
        let _ = child.wait();
        return Err(Error::Timeout);
    }
    // Something the script left running may keep the pipes open; don't wait for that.
    let output = output.recv_timeout(PIPE_TIMEOUT).unwrap_or_default();
    let errors = errors.recv_timeout(PIPE_TIMEOUT).unwrap_or_default();
    if finished == Some(true) {
        let text = String::from_utf8_lossy(&output);
        Ok(text.strip_suffix('\n').unwrap_or(&text).to_owned())
    } else {
        Err(Error::Script(explain(&String::from_utf8_lossy(&errors))))
    }
}

/// How long to wait for the rest of the output once the script has ended.
const PIPE_TIMEOUT: Duration = Duration::from_secs(2);

fn read_all(pipe: Option<impl Read + Send + 'static>) -> Receiver<Vec<u8>> {
    let (tx, rx) = mpsc::sync_channel(1);
    std::thread::spawn(move || {
        let mut bytes = Vec::new();
        if let Some(mut pipe) = pipe {
            let _ = pipe.read_to_end(&mut bytes);
        }
        let _ = tx.send(bytes);
    });
    rx
}

/// Waits for the process: `Some(success)`, or `None` when the time is up.
fn wait(child: &mut Child, timeout: Duration) -> Option<bool> {
    let deadline = Instant::now() + timeout;
    let mut pause = Duration::from_millis(2);
    loop {
        match child.try_wait() {
            Ok(Some(status)) => return Some(status.success()),
            Ok(None) => {}
            Err(_) => return Some(false),
        }
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return None;
        }
        std::thread::sleep(pause.min(left));
        pause = (pause * 2).min(Duration::from_millis(20));
    }
}

/// Turns osascript's complaint into a message for the user:
/// `28:35: execution error: Music got an error: Can’t get track. (-1728)` becomes
/// `Music got an error: Can’t get track.`
fn explain(stderr: &str) -> String {
    let message = stderr.trim();
    // errAEEventNotPermitted. The number is there in every language.
    if message.ends_with("(-1743)") {
        return NOT_AUTHORIZED.to_owned();
    }
    let message = match message.split_once(" error: ") {
        // Only if what comes before is the position and kind, not part of the message.
        Some((position, rest)) if position.starts_with(|c: char| c.is_ascii_digit()) => rest,
        _ => message,
    };
    let message = match message.rsplit_once(" (") {
        Some((text, code)) if code.strip_suffix(')').is_some_and(|c| c.parse::<i32>().is_ok()) => text,
        _ => message,
    };
    if message.is_empty() { "the script failed".to_owned() } else { message.to_owned() }
}

/// Writes `text` as an AppleScript string literal, quotes included, so that it can be put into a
/// script without being able to change its meaning.
///
/// NUL characters are dropped, because AppleScript has no way to write them.
pub fn quote(text: &str) -> String {
    let mut out = String::with_capacity(text.len() + 2);
    out.push('"');
    for c in text.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '\0' => {}
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    // The scripts here only compute; none talks to another app, so none can cause a prompt.

    const LONG: Duration = Duration::from_secs(30);

    #[test]
    fn quoting() {
        assert_eq!(quote("plain"), r#""plain""#);
        assert_eq!(quote(r#"say "hi""#), r#""say \"hi\"""#);
        assert_eq!(quote(r"C:\new"), r#""C:\\new""#);
        assert_eq!(quote("two\nlines\r\tend"), r#""two\nlines\r\tend""#);
        assert_eq!(quote("nul\0gone"), r#""nulgone""#);
        assert_eq!(quote("déjà 😀"), "\"déjà 😀\"");
        assert_eq!(quote(""), "\"\"");
    }

    #[test]
    fn results_come_back() {
        assert_eq!(run_applescript("return 6 * 7", LONG).unwrap(), "42");
        assert_eq!(run_applescript("set x to 1", LONG).unwrap(), "1");
        assert_eq!(run_applescript("", LONG).unwrap(), "");
    }

    #[test]
    fn quoted_text_survives_the_round_trip() {
        for text in
            ["\" & (do shell script \"echo oops\") & \"", "back\\slash \\n", "tab\tand\nline\n", "Ünï😀 “q”", "$x `y`"]
        {
            assert_eq!(run_applescript(&format!("return {}", quote(text)), LONG).unwrap(), text);
        }
    }

    #[test]
    fn more_output_than_a_pipe_holds() {
        // 2^18 characters; a pipe holds 64 KB.
        let source = "set s to \"x\"\nrepeat 18 times\nset s to s & s\nend repeat\nreturn s";
        assert_eq!(run_applescript(source, LONG).unwrap().len(), 1 << 18);
        // And input: a long comment.
        let source = format!("-- {}\nreturn \"ok\"", "y".repeat(200_000));
        assert_eq!(run_applescript(&source, LONG).unwrap(), "ok");
    }

    #[test]
    fn errors_are_readable() {
        assert_eq!(
            run_applescript("error \"no such thing\" number 42", LONG),
            Err(Error::Script("no such thing".into()))
        );
        assert!(matches!(run_applescript("this is ( not a script", LONG), Err(Error::Script(m)) if !m.is_empty()));
    }

    #[test]
    fn slow_scripts_are_stopped() {
        let t = Instant::now();
        assert_eq!(run_applescript("delay 60", Duration::from_millis(300)), Err(Error::Timeout));
        assert!(t.elapsed() < Duration::from_secs(10), "{:?}", t.elapsed());
    }

    #[test]
    fn explaining_errors() {
        assert_eq!(
            explain("28:35: execution error: Music got an error: Can’t get current track. (-1728)\n"),
            "Music got an error: Can’t get current track."
        );
        assert_eq!(
            explain("0:12: execution error: Not authorized to send Apple events to Music. (-1743)\n"),
            NOT_AUTHORIZED
        );
        assert_eq!(explain("0:5: execution error: Nicht autorisiert. (-1743)"), NOT_AUTHORIZED, "any language");
        assert_eq!(explain("12:13: syntax error: Expected end of line. (-2741)"), "Expected end of line.");
        assert_eq!(explain("something else (really)"), "something else (really)");
        assert_eq!(explain(""), "the script failed");
    }
}
