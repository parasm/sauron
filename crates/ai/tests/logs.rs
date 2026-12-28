//! The log never contains prompts or chats, not even when a file is damaged. In a file of its own,
//! because a process has only one logger.

use std::path::PathBuf;
use std::sync::Mutex;

use sauron_ai::{COMMANDS_FILE, ChatStore, CommandStore};

/// Keeps every message, at every level.
struct Capture(Mutex<Vec<String>>);

impl log::Log for Capture {
    fn enabled(&self, _: &log::Metadata) -> bool {
        true
    }

    fn log(&self, record: &log::Record) {
        self.0.lock().unwrap().push(record.args().to_string());
    }

    fn flush(&self) {}
}

static LOG: Capture = Capture(Mutex::new(Vec::new()));

/// A fresh temp directory, removed on drop.
struct TempDir(PathBuf);

impl TempDir {
    fn new() -> Self {
        let dir = std::env::temp_dir().join(format!("sauron-ai-logs-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[test]
fn damaged_files_are_logged_without_their_contents() {
    log::set_logger(&LOG).unwrap();
    log::set_max_level(log::LevelFilter::Trace);
    let dir = TempDir::new();

    // Valid JSON of the wrong shape: serde's messages quote these values.
    for damaged in [
        r#"{"commands":["my secret prompt"]}"#,
        r#"{"commands":[{"id":"a","name":"A","prompt_template":"x","output":"my secret prompt"}]}"#,
        r#"{"commands":"my secret prompt"}"#,
        r#"{"commands":["my secret prompt"#,
    ] {
        std::fs::write(dir.0.join(COMMANDS_FILE), damaged).unwrap();
        CommandStore::open(&dir.0).unwrap();
        let logged = std::mem::take(&mut *LOG.0.lock().unwrap());
        assert_eq!(logged.len(), 1, "{logged:?}");
        assert!(logged[0].contains("is corrupt") && logged[0].contains("line 1, column"), "{logged:?}");
        assert!(!logged[0].contains("secret"), "{logged:?}");
    }

    let chats = ChatStore::open(&dir.0).unwrap();
    std::fs::write(dir.0.join("chats").join("c1.json"), r#"{"id":"c1","messages":["my secret prompt"]}"#).unwrap();
    assert!(chats.list().unwrap().is_empty());
    let logged = std::mem::take(&mut *LOG.0.lock().unwrap());
    assert_eq!(logged.len(), 1, "{logged:?}");
    assert!(logged[0].contains("c1.json") && !logged[0].contains("secret"), "{logged:?}");
}
