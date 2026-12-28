//! Power, session and appearance commands. Logging out, restarting, shutting down, the
//! Trash and dark mode go through System Events or Finder, so macOS asks once whether
//! Sauron may control them, and open apps get the chance to save.

use std::ffi::CStr;
use std::process::{Command, Stdio};
use std::time::Duration;

use sauron_mac::script::run_applescript;

use crate::platform::system::SystemCmd;

/// Long enough for the user to answer the permission question.
const SCRIPT_TIMEOUT: Duration = Duration::from_secs(120);

pub fn run_blocking(cmd: SystemCmd) -> Result<(), String> {
    match cmd {
        SystemCmd::Lock => lock(),
        SystemCmd::Sleep => pmset("sleepnow"),
        SystemCmd::Hibernate => Err("macOS decides by itself when to hibernate".into()),
        other => run_applescript(script(other).expect("scripted command"), SCRIPT_TIMEOUT).map(drop).map_err(|e| e.to_string()),
    }
}

fn script(cmd: SystemCmd) -> Option<&'static str> {
    Some(match cmd {
        SystemCmd::SignOut => r#"tell application "System Events" to log out"#,
        SystemCmd::Restart => r#"tell application "System Events" to restart"#,
        SystemCmd::ShutDown => r#"tell application "System Events" to shut down"#,
        // Emptying an empty Trash is an error in Finder.
        SystemCmd::EmptyRecycleBin => {
            r#"tell application "Finder"
    if (count of items of trash) > 0 then empty trash
end tell"#
        }
        SystemCmd::ToggleDarkMode => {
            r#"tell application "System Events" to tell appearance preferences to set dark mode to not dark mode"#
        }
        SystemCmd::Lock | SystemCmd::Sleep | SystemCmd::Hibernate => return None,
    })
}

fn pmset(verb: &str) -> Result<(), String> {
    let out = Command::new("/usr/bin/pmset").arg(verb).stdin(Stdio::null()).output().map_err(|e| e.to_string())?;
    if out.status.success() { Ok(()) } else { Err(String::from_utf8_lossy(&out.stderr).trim().to_owned()) }
}

const LOGIN_FRAMEWORK: &CStr = c"/System/Library/PrivateFrameworks/login.framework/Versions/Current/login";
type LockScreen = unsafe extern "C" fn() -> libc::c_int;

/// What the Apple menu's Lock Screen calls. macOS has no public API for it.
fn lock_function() -> Option<LockScreen> {
    // SAFETY: constant, NUL-terminated names; the handle stays open for the process's life.
    unsafe {
        let lib = libc::dlopen(LOGIN_FRAMEWORK.as_ptr(), libc::RTLD_LAZY);
        if lib.is_null() {
            return None;
        }
        let f = libc::dlsym(lib, c"SACLockScreenImmediate".as_ptr());
        (!f.is_null()).then(|| std::mem::transmute::<*mut libc::c_void, LockScreen>(f))
    }
}

fn lock() -> Result<(), String> {
    match lock_function() {
        // SAFETY: takes no arguments.
        Some(f) => match unsafe { f() } {
            0 => Ok(()),
            code => Err(format!("the lock screen refused ({code})")),
        },
        None => {
            // Locks as soon as macOS asks for the password after the display turns off.
            log::warn!("SACLockScreenImmediate is gone; turning the display off instead");
            pmset("displaysleepnow")
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Compiles every script without running it.
    #[test]
    fn scripts_compile() {
        for cmd in [SystemCmd::SignOut, SystemCmd::Restart, SystemCmd::ShutDown, SystemCmd::EmptyRecycleBin, SystemCmd::ToggleDarkMode] {
            let out = std::env::temp_dir().join(format!("sauron-{cmd:?}-{}.scpt", std::process::id()));
            let done = Command::new("/usr/bin/osacompile").arg("-o").arg(&out).arg("-e").arg(script(cmd).unwrap()).output().unwrap();
            let _ = std::fs::remove_file(&out);
            assert!(done.status.success(), "{cmd:?}: {}", String::from_utf8_lossy(&done.stderr));
        }
    }

    #[test]
    fn lock_function_exists() {
        assert!(lock_function().is_some());
    }
}
