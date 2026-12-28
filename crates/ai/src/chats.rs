//! AI Chat persistence: one JSON file per chat in `<dir>/chats/<id>.json`, written atomically and
//! readable only by the user.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use serde::{Deserialize, Serialize};

use crate::error::{Error, Result};
use crate::fsutil::{create_private_dir, new_id, now_ms, valid_id, write_json};
use crate::types::{ChatRequest, Message, Role};

/// Title of a chat that hasn't been titled yet.
pub const NEW_CHAT_TITLE: &str = "New Chat";

/// Longest first message (in chars) sent to the model when generating a title.
const TITLE_INPUT_CHARS: usize = 2000;

/// A saved conversation.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Chat {
    /// Unique, file-name-safe id.
    pub id: String,
    /// Shown in the sidebar; [`NEW_CHAT_TITLE`] until renamed or auto-titled.
    pub title: String,
    /// Provider used for new messages.
    pub provider_id: String,
    /// Model used for new messages (empty = provider default).
    pub model: String,
    /// The conversation, oldest first.
    #[serde(default)]
    pub messages: Vec<Message>,
    /// Creation time, Unix milliseconds.
    pub created: u64,
    /// Last change, Unix milliseconds.
    pub updated: u64,
    /// Pinned chats sort first.
    #[serde(default)]
    pub pinned: bool,
}

impl Chat {
    /// The request that continues this conversation (send after appending the user message).
    pub fn request(&self, system: Option<String>, max_tokens: u32) -> ChatRequest {
        ChatRequest {
            provider_id: self.provider_id.clone(),
            model: Some(self.model.clone()).filter(|m| !m.trim().is_empty()),
            system,
            messages: self.messages.clone(),
            max_tokens,
            temperature: None,
        }
    }

    /// First user message, if any.
    pub fn first_user_message(&self) -> Option<&str> {
        self.messages.iter().find(|m| m.role == Role::User).map(|m| m.content.as_str())
    }

    /// [`title_prompt`] for this chat's first user message, using the chat's provider and model.
    pub fn title_request(&self) -> Option<ChatRequest> {
        let mut req = title_prompt(self.first_user_message()?);
        req.provider_id = self.provider_id.clone();
        req.model = Some(self.model.clone()).filter(|m| !m.trim().is_empty());
        Some(req)
    }
}

/// A request asking the model for a chat title of at most 6 words.
///
/// `provider_id` is left empty: set it (and optionally `model`, ideally a fast one) before
/// sending, or use [`Chat::title_request`]. Pass the reply through [`clean_title`].
pub fn title_prompt(first_user_message: &str) -> ChatRequest {
    let mut message: String = first_user_message.trim().chars().take(TITLE_INPUT_CHARS).collect();
    if first_user_message.trim().chars().count() > TITLE_INPUT_CHARS {
        message.push('…');
    }
    ChatRequest {
        system: Some("You name chat conversations. You reply with a title and nothing else.".into()),
        messages: vec![Message::user(format!(
            "Write a short title (at most 6 words) for a conversation that starts with the message below. \
             Use the message's language. Reply with only the title: no quotes, no emoji, no trailing punctuation.\n\n\
             <message>\n{message}\n</message>"
        ))],
        // Generous because reasoning models think before answering, even for a title.
        max_tokens: 512,
        ..ChatRequest::default()
    }
}

/// Normalises a model-written title: first line, no quotes/markdown/"Title:" prefix,
/// no trailing punctuation, at most 6 words. Falls back to [`NEW_CHAT_TITLE`].
pub fn clean_title(raw: &str) -> String {
    let line = raw.lines().map(str::trim).find(|l| !l.is_empty()).unwrap_or("");
    let line = line.trim_start_matches('#').trim();
    let line = match line.split_once(':') {
        Some((prefix, rest)) if prefix.trim().eq_ignore_ascii_case("title") => rest.trim(),
        _ => line,
    };
    let strip: &[char] = &['"', '\'', '`', '*', '_', '“', '”', '‘', '’', '«', '»'];
    let words: Vec<&str> =
        line.split_whitespace().map(|w| w.trim_matches(strip)).filter(|w| !w.is_empty()).take(6).collect();
    let joined = words.join(" ");
    let is_quote = |c: char| strip.contains(&c);
    let mut title = joined
        .trim_start_matches(is_quote)
        .trim_end_matches(|c: char| is_quote(c) || ".!?:;,…".contains(c))
        .trim()
        .to_owned();
    if title.chars().count() > 80 {
        title = title.chars().take(80).collect();
    }
    if title.trim().is_empty() { NEW_CHAT_TITLE.to_owned() } else { title }
}

/// Stores chats as JSON files. Cheap to clone; clones share a lock so concurrent
/// read-modify-write calls from different threads don't lose updates.
#[derive(Clone, Debug)]
pub struct ChatStore {
    dir: PathBuf,
    lock: Arc<Mutex<()>>,
}

impl ChatStore {
    /// Opens (creating if needed) the store under `dir`, the app's data directory (typically
    /// `%APPDATA%\Sauron`, or `~/Library/Application Support/Sauron` on macOS); chats live in its
    /// `chats` subdirectory.
    pub fn open(dir: impl AsRef<Path>) -> Result<Self> {
        let dir = dir.as_ref().join("chats");
        create_private_dir(&dir)?;
        Ok(Self { dir, lock: Arc::new(Mutex::new(())) })
    }

    /// The `chats` directory.
    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// Creates and saves an empty chat.
    pub fn create(&self, provider_id: &str, model: &str) -> Result<Chat> {
        let now = now_ms();
        let chat = Chat {
            id: new_id(),
            title: NEW_CHAT_TITLE.to_owned(),
            provider_id: provider_id.to_owned(),
            model: model.to_owned(),
            messages: Vec::new(),
            created: now,
            updated: now,
            pinned: false,
        };
        let _guard = self.guard();
        self.write(&chat)?;
        Ok(chat)
    }

    /// Saves a chat as-is (creating or replacing its file).
    pub fn save(&self, chat: &Chat) -> Result<()> {
        let _guard = self.guard();
        self.write(chat)
    }

    /// All chats: pinned first, then most recently updated. Unreadable files are skipped
    /// (and logged by file name only).
    pub fn list(&self) -> Result<Vec<Chat>> {
        let _guard = self.guard();
        let entries = std::fs::read_dir(&self.dir)
            .map_err(|e| Error::Store(format!("Couldn't read {}: {e}", self.dir.display())))?;
        let mut chats = Vec::new();
        for entry in entries.flatten() {
            let path = entry.path();
            let is_chat = path.extension().is_some_and(|e| e == "json")
                && path.file_stem().and_then(|s| s.to_str()).is_some_and(valid_id);
            if !is_chat {
                continue;
            }
            match Self::load(&path) {
                Ok(chat) => chats.push(chat),
                Err(_) => log::warn!("ai: skipping unreadable chat file {:?}", path.file_name().unwrap_or_default()),
            }
        }
        chats.sort_by(|a, b| {
            b.pinned
                .cmp(&a.pinned)
                .then(b.updated.cmp(&a.updated))
                .then(b.created.cmp(&a.created))
                .then(a.id.cmp(&b.id))
        });
        Ok(chats)
    }

    /// One chat.
    pub fn get(&self, id: &str) -> Result<Chat> {
        let _guard = self.guard();
        self.read(id)
    }

    /// Appends a message and returns the updated chat.
    pub fn append(&self, id: &str, message: Message) -> Result<Chat> {
        self.modify(id, |c| c.messages.push(message))
    }

    /// Sets the text of the trailing assistant message, adding one if the chat ends with a
    /// user message. Call when a stream finishes (or throttled while streaming), not per delta.
    pub fn update_last_assistant(&self, id: &str, content: &str) -> Result<Chat> {
        self.modify(id, |c| match c.messages.last_mut() {
            Some(last) if last.role == Role::Assistant => last.content = content.to_owned(),
            _ => c.messages.push(Message::assistant(content)),
        })
    }

    /// Renames a chat (trimmed; empty becomes [`NEW_CHAT_TITLE`]).
    pub fn rename(&self, id: &str, title: &str) -> Result<Chat> {
        let title = if title.trim().is_empty() { NEW_CHAT_TITLE } else { title.trim() };
        self.modify(id, |c| c.title = title.to_owned())
    }

    /// Pins or unpins a chat.
    pub fn pin(&self, id: &str, pinned: bool) -> Result<Chat> {
        self.modify(id, |c| c.pinned = pinned)
    }

    /// Switches the provider/model used for future messages.
    pub fn set_model(&self, id: &str, provider_id: &str, model: &str) -> Result<Chat> {
        self.modify(id, |c| {
            c.provider_id = provider_id.to_owned();
            c.model = model.to_owned();
        })
    }

    /// Deletes a chat. Fails with [`Error::Missing`] if it doesn't exist.
    pub fn delete(&self, id: &str) -> Result<()> {
        let _guard = self.guard();
        let path = self.path(id)?;
        match std::fs::remove_file(&path) {
            Ok(()) => Ok(()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Err(Error::Missing(id.to_owned())),
            Err(e) => Err(Error::Store(format!("Couldn't delete chat {id}: {e}"))),
        }
    }

    fn modify(&self, id: &str, f: impl FnOnce(&mut Chat)) -> Result<Chat> {
        let _guard = self.guard();
        let mut chat = self.read(id)?;
        f(&mut chat);
        chat.updated = now_ms().max(chat.updated);
        self.write(&chat)?;
        Ok(chat)
    }

    fn guard(&self) -> std::sync::MutexGuard<'_, ()> {
        self.lock.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn path(&self, id: &str) -> Result<PathBuf> {
        if !valid_id(id) {
            return Err(Error::Missing(id.to_owned()));
        }
        Ok(self.dir.join(format!("{id}.json")))
    }

    fn read(&self, id: &str) -> Result<Chat> {
        let path = self.path(id)?;
        if !path.exists() {
            return Err(Error::Missing(id.to_owned()));
        }
        Self::load(&path)
    }

    fn load(path: &Path) -> Result<Chat> {
        let bytes = std::fs::read(path).map_err(|e| Error::Store(format!("Couldn't read {}: {e}", path.display())))?;
        serde_json::from_slice(&bytes).map_err(|e| Error::Store(format!("{} is corrupt: {e}", path.display())))
    }

    fn write(&self, chat: &Chat) -> Result<()> {
        let path = self.path(&chat.id)?;
        write_json(&path, chat)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fsutil::tests::TempDir;

    #[test]
    fn round_trip_and_mutations() {
        let tmp = TempDir::new("chats");
        let store = ChatStore::open(&tmp.0).unwrap();
        assert!(store.dir().ends_with("chats"));
        let chat = store.create("anthropic", "claude-haiku-5-5").unwrap();
        assert_eq!(chat.title, NEW_CHAT_TITLE);
        assert!(store.dir().join(format!("{}.json", chat.id)).exists());

        store.append(&chat.id, Message::user("What's a monad?")).unwrap();
        store.update_last_assistant(&chat.id, "A monad is").unwrap();
        let c = store.update_last_assistant(&chat.id, "A monad is a burrito.").unwrap();
        assert_eq!(c.messages, vec![Message::user("What's a monad?"), Message::assistant("A monad is a burrito.")]);
        assert!(c.updated >= chat.updated);

        store.rename(&chat.id, "  Monads  ").unwrap();
        store.pin(&chat.id, true).unwrap();
        store.set_model(&chat.id, "ollama", "llama3.2").unwrap();
        let reopened = ChatStore::open(&tmp.0).unwrap();
        let c = reopened.get(&chat.id).unwrap();
        assert_eq!(
            (c.title.as_str(), c.pinned, c.provider_id.as_str(), c.model.as_str()),
            ("Monads", true, "ollama", "llama3.2")
        );
        assert_eq!(c.messages.len(), 2);
        assert_eq!(reopened.rename(&chat.id, " ").unwrap().title, NEW_CHAT_TITLE);

        store.delete(&chat.id).unwrap();
        assert!(matches!(store.get(&chat.id), Err(Error::Missing(_))));
        assert!(matches!(store.delete(&chat.id), Err(Error::Missing(_))));
        assert!(matches!(store.append("../evil", Message::user("x")), Err(Error::Missing(_))));
    }

    #[test]
    fn list_order_and_corrupt_files() {
        let tmp = TempDir::new("chat-order");
        let store = ChatStore::open(&tmp.0).unwrap();
        let mk = |title: &str, updated: u64, pinned: bool| {
            let mut c = store.create("p", "m").unwrap();
            c.title = title.into();
            c.updated = updated;
            c.pinned = pinned;
            store.save(&c).unwrap();
            c
        };
        mk("old", 1_000, false);
        mk("new", 3_000, false);
        mk("pinned-old", 500, true);
        mk("mid", 2_000, false);
        std::fs::write(store.dir().join("garbage.json"), b"{not json").unwrap();
        std::fs::write(store.dir().join("notes.txt"), b"ignored").unwrap();
        // What macOS leaves next to a file on some external and network drives.
        let chat_file = |id: &str| store.dir().join(format!("{id}.json"));
        let id = store.list().unwrap()[0].id.clone();
        std::fs::copy(chat_file(&id), chat_file(&format!("._{id}"))).unwrap();
        let titles: Vec<String> = store.list().unwrap().into_iter().map(|c| c.title).collect();
        assert_eq!(titles, ["pinned-old", "new", "mid", "old"]);
    }

    #[test]
    fn chat_requests() {
        let mut chat = Chat {
            id: "x".into(),
            title: NEW_CHAT_TITLE.into(),
            provider_id: "openai".into(),
            model: String::new(),
            messages: vec![Message::user("Plan a trip to Lisbon in May"), Message::assistant("Sure")],
            created: 0,
            updated: 0,
            pinned: false,
        };
        let req = chat.request(Some("sys".into()), 1000);
        assert_eq!((req.provider_id.as_str(), req.model.clone(), req.max_tokens), ("openai", None, 1000));
        assert_eq!(req.messages.len(), 2);
        chat.model = "gpt-5-mini".into();
        let t = chat.title_request().unwrap();
        assert_eq!((t.provider_id.as_str(), t.model.as_deref()), ("openai", Some("gpt-5-mini")));
        assert!(t.messages[0].content.contains("Plan a trip to Lisbon in May"));
        chat.messages.clear();
        assert!(chat.title_request().is_none());
    }

    #[test]
    fn title_prompt_shape() {
        let req = title_prompt(&"a".repeat(5000));
        assert!(req.provider_id.is_empty());
        assert_eq!(req.messages.len(), 1);
        assert!(req.messages[0].content.contains("at most 6 words"));
        assert!(req.messages[0].content.contains('…'));
        assert!(req.messages[0].content.len() < 2600);
    }

    #[test]
    fn title_cleaning() {
        assert_eq!(clean_title("\"Trip Planning for Lisbon.\""), "Trip Planning for Lisbon");
        assert_eq!(clean_title("Title: **Rust Borrow Checker Help**\nextra"), "Rust Borrow Checker Help");
        assert_eq!(clean_title("# One two three four five six seven eight"), "One two three four five six");
        assert_eq!(clean_title("  \n\n“Résumé tips”!"), "Résumé tips");
        assert_eq!(clean_title(""), NEW_CHAT_TITLE);
        assert_eq!(clean_title("\"\"..."), NEW_CHAT_TITLE);
    }
}
