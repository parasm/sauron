use std::path::PathBuf;

/// `%APPDATA%\Sauron`, created on demand.
pub fn data_dir() -> PathBuf {
    let dir = std::env::var_os("APPDATA").map(PathBuf::from).unwrap_or_else(|| PathBuf::from(".")).join("Sauron");
    let _ = std::fs::create_dir_all(&dir);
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
    }
    dirs.push(data_dir().join("assets").join("eye"));
    dirs
}
