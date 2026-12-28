//! Power, session and appearance commands.

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SystemCmd {
    Lock,
    Sleep,
    #[cfg_attr(target_os = "macos", allow(dead_code))] // not a choice there
    Hibernate,
    SignOut,
    Restart,
    ShutDown,
    EmptyRecycleBin,
    ToggleDarkMode,
}

/// Runs a system command on a worker thread after a short delay, so the Eye
/// has closed before the screen locks or the machine sleeps.
pub fn run(cmd: SystemCmd) {
    let _ = std::thread::Builder::new().name("sauron-system".into()).spawn(move || {
        std::thread::sleep(std::time::Duration::from_millis(220));
        if let Err(e) = super::os::system::run_blocking(cmd) {
            log::warn!("{cmd:?} failed: {e}");
            #[cfg(target_os = "macos")]
            super::os::report(super::os::Problem::Failed(e));
        }
    });
}
