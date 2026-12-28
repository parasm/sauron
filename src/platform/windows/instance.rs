//! Single-instance guard. Launching `sauron.exe` again summons the running Eye.
//!
//! The lock is scoped to the data directory, so a dev build pointed at a sandbox
//! `%APPDATA%` runs independently of the installed copy.

use std::sync::OnceLock;

use windows::Win32::Foundation::{ERROR_ALREADY_EXISTS, GetLastError, HANDLE};
use windows::Win32::System::Threading::{
    CreateEventW, CreateMutexW, EVENT_MODIFY_STATE, INFINITE, OpenEventW, SetEvent, WaitForSingleObject,
};
use windows::Win32::UI::WindowsAndMessaging::{ASFW_ANY, AllowSetForegroundWindow};
use windows::core::PCWSTR;

use crate::platform::{paths, wide};

pub struct InstanceGuard {
    _mutex: HANDLE,
}

fn names() -> &'static (Vec<u16>, Vec<u16>) {
    static NAMES: OnceLock<(Vec<u16>, Vec<u16>)> = OnceLock::new();
    NAMES.get_or_init(|| {
        let dir = paths::data_dir().to_string_lossy().to_lowercase();
        // FNV-1a: short, stable, and good enough to separate data folders.
        let hash = dir.bytes().fold(0xcbf2_9ce4_8422_2325u64, |h, b| (h ^ b as u64).wrapping_mul(0x0100_0000_01b3));
        (wide(&format!("Local\\Sauron.Instance.{hash:016x}")), wide(&format!("Local\\Sauron.Summon.{hash:016x}")))
    })
}

/// Returns `None` when another Sauron (using the same data folder) is already running.
pub fn acquire() -> Option<InstanceGuard> {
    unsafe {
        let mutex = CreateMutexW(None, true, PCWSTR(names().0.as_ptr())).ok()?;
        if GetLastError() == ERROR_ALREADY_EXISTS {
            return None;
        }
        Some(InstanceGuard { _mutex: mutex })
    }
}

/// Asks the running instance to show itself (and lets it take the foreground).
pub fn summon_existing() {
    unsafe {
        let _ = AllowSetForegroundWindow(ASFW_ANY);
        if let Ok(event) = OpenEventW(EVENT_MODIFY_STATE, false, PCWSTR(names().1.as_ptr())) {
            let _ = SetEvent(event);
        }
    }
}

/// Waits (on a background thread) for other instances to ask us to show.
pub fn listen_for_summon(on_summon: impl Fn() + Send + 'static) {
    let _ = std::thread::Builder::new().name("sauron-instance".into()).spawn(move || unsafe {
        let Ok(event) = CreateEventW(None, false, false, PCWSTR(names().1.as_ptr())) else {
            log::warn!("could not create summon event");
            return;
        };
        loop {
            WaitForSingleObject(event, INFINITE);
            on_summon();
        }
    });
}
