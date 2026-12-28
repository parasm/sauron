use std::path::PathBuf;

/// `%APPDATA%\Sauron`, created on demand.
#[cfg(windows)]
pub fn data_dir() -> PathBuf {
    let dir = std::env::var_os("APPDATA").map(PathBuf::from).unwrap_or_else(|| PathBuf::from(".")).join("Sauron");
    let _ = std::fs::create_dir_all(&dir);
    dir
}

/// `~/Library/Application Support/Sauron`, created on demand and private to the user
/// (`SAURON_DATA_DIR` overrides it, for development).
#[cfg(target_os = "macos")]
pub fn data_dir() -> PathBuf {
    use std::os::unix::fs::DirBuilderExt;
    let dir = match std::env::var_os("SAURON_DATA_DIR").filter(|d| !d.is_empty()) {
        Some(d) => PathBuf::from(d),
        None => std::env::var_os("HOME").map(PathBuf::from).unwrap_or_else(|| PathBuf::from(".")).join("Library/Application Support/Sauron"),
    };
    let _ = std::fs::DirBuilder::new().recursive(true).mode(0o700).create(&dir);
    dir
}

pub fn config_file() -> PathBuf {
    data_dir().join("config.toml")
}

pub fn frecency_file() -> PathBuf {
    data_dir().join("frecency.json")
}

pub fn log_file() -> PathBuf {
    data_dir().join("sauron.log")
}

/// Folders searched for Eye artwork, in priority order.
pub fn eye_asset_dirs() -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    if let Some(exe_dir) = std::env::current_exe().ok().and_then(|p| p.parent().map(|p| p.to_path_buf())) {
        dirs.push(exe_dir.join("assets").join("eye"));
        // In the app bundle: Contents/MacOS/sauron → Contents/Resources/eye.
        #[cfg(target_os = "macos")]
        dirs.push(exe_dir.join("../Resources/eye"));
    }
    dirs.push(data_dir().join("assets").join("eye"));
    dirs
}
