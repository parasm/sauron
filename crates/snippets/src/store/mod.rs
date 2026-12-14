//! Snippet storage: a JSON file (`snippets.json`) in a directory of the caller's choosing.
//!
//! [`SnippetStore`] is a cheap `Clone` handle (`Arc<RwLock<…>>`) that can be shared with the UI, the
//! expander and the placeholder engine. Reads never touch the disk. Mutations bump
//! [`SnippetStore::generation`] and schedule a debounced save on a background thread (atomic
//! temp-file + rename); [`SnippetStore::flush`] saves synchronously and the last handle to go away
//! saves any pending changes.

mod espanso;

use std::cell::RefCell;
use std::fmt;
use std::fs;
use std::io::{self, Write as _};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{self, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex, RwLock, RwLockReadGuard, RwLockWriteGuard, Weak};
use std::time::Duration;

use chrono::{DateTime, Utc};
use nucleo_matcher::pattern::{CaseMatching, Normalization, Pattern};
use nucleo_matcher::{Config, Matcher, Utf32Str};
use serde::{Deserialize, Serialize};

use crate::placeholders::{self, TextFn};

/// File name used inside the store directory.
pub const FILE_NAME: &str = "snippets.json";

/// Maximum keyword length, in characters.
pub const MAX_KEYWORD_CHARS: usize = 64;

const FILE_VERSION: u32 = 1;
const SAVE_DEBOUNCE: Duration = Duration::from_millis(300);
/// Only this many characters of a snippet's text take part in fuzzy search.
const SEARCH_TEXT_CHARS: usize = 1000;

/// A saved snippet.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Snippet {
    /// Stable, store-unique id (never reused within a store file).
    pub id: u64,
    /// Display name.
    pub name: String,
    /// Template source (see [`crate::placeholders`]).
    pub text: String,
    /// Expansion keyword, e.g. `;;addr`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub keyword: Option<String>,
    /// Free-form tags.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tags: Vec<String>,
    /// Creation time.
    pub created: DateTime<Utc>,
    /// Last edit time.
    pub updated: DateTime<Utc>,
    /// Number of times the snippet was pasted or expanded.
    #[serde(default)]
    pub use_count: u64,
    /// Last paste/expansion time.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_used: Option<DateTime<Utc>>,
}

/// The user-editable fields of a snippet, for [`SnippetStore::create`] and [`SnippetStore::update`].
///
/// The name and keyword are trimmed, an empty keyword means "no keyword", tags are trimmed and
/// de-duplicated.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SnippetDraft {
    /// Display name (required).
    pub name: String,
    /// Template source (required, kept verbatim).
    pub text: String,
    /// Optional keyword.
    pub keyword: Option<String>,
    /// Tags.
    pub tags: Vec<String>,
}

impl SnippetDraft {
    /// A draft with a name and text, no keyword or tags.
    pub fn new(name: impl Into<String>, text: impl Into<String>) -> Self {
        Self { name: name.into(), text: text.into(), keyword: None, tags: Vec::new() }
    }

    /// Sets the keyword.
    pub fn keyword(mut self, keyword: impl Into<String>) -> Self {
        self.keyword = Some(keyword.into());
        self
    }

    /// Sets the tags.
    pub fn tags<I, S>(mut self, tags: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        self.tags = tags.into_iter().map(Into::into).collect();
        self
    }
}

/// Why a keyword is not acceptable on its own (see [`validate_keyword`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InvalidKeyword {
    /// Empty after trimming.
    Empty,
    /// Contains whitespace or a control character.
    Whitespace,
    /// Contains a straight or typographic quote.
    Quote,
    /// Contains a backtick.
    Backtick,
    /// Longer than [`MAX_KEYWORD_CHARS`].
    TooLong,
}

impl fmt::Display for InvalidKeyword {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Empty => "keyword is empty",
            Self::Whitespace => "keyword must not contain spaces",
            Self::Quote => "keyword must not contain quotes",
            Self::Backtick => "keyword must not contain backticks",
            Self::TooLong => "keyword is too long",
        })
    }
}

/// Errors from store operations.
#[derive(Debug)]
pub enum StoreError {
    /// The name is empty.
    EmptyName,
    /// The text is empty.
    EmptyText,
    /// The keyword is malformed.
    InvalidKeyword(InvalidKeyword),
    /// Another snippet already uses the keyword (case-sensitive).
    KeywordTaken {
        /// The keyword.
        keyword: String,
        /// The snippet that has it.
        by: u64,
    },
    /// No snippet with this id.
    NotFound(u64),
    /// Import data could not be parsed.
    Parse(String),
}

impl fmt::Display for StoreError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::EmptyName => f.write_str("snippet name is empty"),
            Self::EmptyText => f.write_str("snippet text is empty"),
            Self::InvalidKeyword(e) => e.fmt(f),
            Self::KeywordTaken { keyword, .. } => write!(f, "keyword \"{keyword}\" is already used by another snippet"),
            Self::NotFound(id) => write!(f, "no snippet with id {id}"),
            Self::Parse(e) => write!(f, "could not parse import data: {e}"),
        }
    }
}

impl std::error::Error for StoreError {}

/// Checks a keyword's shape (not its uniqueness): no whitespace/control characters, quotes or
/// backticks, at most [`MAX_KEYWORD_CHARS`] characters. Pass the trimmed keyword.
pub fn validate_keyword(keyword: &str) -> Result<(), InvalidKeyword> {
    if keyword.is_empty() {
        return Err(InvalidKeyword::Empty);
    }
    if keyword.chars().count() > MAX_KEYWORD_CHARS {
        return Err(InvalidKeyword::TooLong);
    }
    for c in keyword.chars() {
        if c.is_whitespace() || c.is_control() {
            return Err(InvalidKeyword::Whitespace);
        }
        if matches!(c, '"' | '\'' | '\u{2018}' | '\u{2019}' | '\u{201C}' | '\u{201D}' | '\u{00AB}' | '\u{00BB}') {
            return Err(InvalidKeyword::Quote);
        }
        if c == '`' {
            return Err(InvalidKeyword::Backtick);
        }
    }
    Ok(())
}

/// One search result.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SearchHit {
    /// The snippet.
    pub snippet: Snippet,
    /// Relevance; higher is better. 0 for the empty query.
    pub score: u32,
}

/// What an import did.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ImportReport {
    /// Snippets added.
    pub imported: usize,
    /// Entries skipped because a snippet with the same name and text already exists.
    pub skipped_duplicates: usize,
    /// Entries skipped because they had no text (or used an unsupported feature).
    pub skipped_invalid: usize,
    /// Entries imported *without* their keyword (collision or invalid keyword).
    pub keywords_dropped: Vec<DroppedKeyword>,
    /// Human-readable notes (e.g. Espanso features that were not converted).
    pub notes: Vec<String>,
}

/// A keyword that was dropped during import.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DroppedKeyword {
    /// Name of the imported snippet.
    pub name: String,
    /// The keyword it asked for.
    pub keyword: String,
    /// Why it was dropped.
    pub reason: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct ImportItem {
    pub name: String,
    pub text: String,
    pub keyword: Option<String>,
    pub tags: Vec<String>,
}

#[derive(Serialize, Deserialize)]
struct FileData {
    version: u32,
    next_id: u64,
    snippets: Vec<Snippet>,
}

#[derive(Default)]
struct State {
    snippets: Vec<Snippet>,
    next_id: u64,
}

impl State {
    fn alloc_id(&mut self) -> u64 {
        let id = self.next_id.max(1);
        self.next_id = id + 1;
        id
    }

    fn keyword_owner(&self, keyword: &str, except: Option<u64>) -> Option<u64> {
        self.snippets.iter().find(|s| Some(s.id) != except && s.keyword.as_deref() == Some(keyword)).map(|s| s.id)
    }

    /// Repairs duplicate ids and keywords in data loaded from disk.
    fn sanitize(&mut self) {
        let mut seen_ids = std::collections::HashSet::new();
        let mut seen_keywords = std::collections::HashSet::new();
        let max_id = self.snippets.iter().map(|s| s.id).max().unwrap_or(0);
        self.next_id = self.next_id.max(max_id + 1).max(1);
        for i in 0..self.snippets.len() {
            if !seen_ids.insert(self.snippets[i].id) || self.snippets[i].id == 0 {
                let id = self.alloc_id();
                log::warn!("snippets: duplicate id repaired (now {id})");
                self.snippets[i].id = id;
                seen_ids.insert(id);
            }
            if let Some(k) = self.snippets[i].keyword.clone()
                && !seen_keywords.insert(k)
            {
                log::warn!("snippets: duplicate keyword removed from snippet {}", self.snippets[i].id);
                self.snippets[i].keyword = None;
            }
        }
    }
}

struct Persist {
    path: PathBuf,
    saved_generation: AtomicU64,
    write_lock: Mutex<()>,
    saver: Mutex<Option<Sender<()>>>,
}

struct Inner {
    state: RwLock<State>,
    generation: AtomicU64,
    persist: Option<Persist>,
}

impl Inner {
    fn read(&self) -> RwLockReadGuard<'_, State> {
        self.state.read().unwrap_or_else(|e| e.into_inner())
    }

    fn write(&self) -> RwLockWriteGuard<'_, State> {
        self.state.write().unwrap_or_else(|e| e.into_inner())
    }

    /// Call with the write lock held, after changing state.
    fn touch(&self) {
        self.generation.fetch_add(1, Ordering::SeqCst);
        if let Some(p) = &self.persist
            && let Some(tx) = p.saver.lock().unwrap_or_else(|e| e.into_inner()).as_ref()
        {
            let _ = tx.send(());
        }
    }

    fn save(&self) -> io::Result<()> {
        let Some(p) = &self.persist else { return Ok(()) };
        let _guard = p.write_lock.lock().unwrap_or_else(|e| e.into_inner());
        let (bytes, generation) = {
            let st = self.read();
            let generation = self.generation.load(Ordering::SeqCst);
            if generation == p.saved_generation.load(Ordering::SeqCst) {
                return Ok(());
            }
            let data = FileDataRef { version: FILE_VERSION, next_id: st.next_id, snippets: &st.snippets };
            (serde_json::to_vec_pretty(&data).map_err(io::Error::other)?, generation)
        };
        write_atomic(&p.path, &bytes)?;
        p.saved_generation.store(generation, Ordering::SeqCst);
        Ok(())
    }
}

impl Drop for Inner {
    fn drop(&mut self) {
        if let Err(e) = self.save() {
            log::warn!("snippets: final save failed: {e}");
        }
    }
}

#[derive(Serialize)]
struct FileDataRef<'a> {
    version: u32,
    next_id: u64,
    snippets: &'a [Snippet],
}

fn write_atomic(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let tmp = path.with_extension("json.tmp");
    {
        let mut f = fs::File::create(&tmp)?;
        f.write_all(bytes)?;
        f.sync_all()?;
    }
    // On Windows `rename` replaces the destination (MoveFileExW + MOVEFILE_REPLACE_EXISTING).
    fs::rename(&tmp, path)
}

thread_local! {
    static MATCHER: RefCell<Matcher> = RefCell::new(Matcher::new(Config::DEFAULT));
}

/// Thread-safe snippet collection. Clones share the same data.
#[derive(Clone)]
pub struct SnippetStore {
    inner: Arc<Inner>,
}

impl fmt::Debug for SnippetStore {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SnippetStore")
            .field("path", &self.inner.persist.as_ref().map(|p| &p.path))
            .field("snippets", &self.len())
            .field("generation", &self.generation())
            .finish()
    }
}

impl SnippetStore {
    /// Opens (or creates) the store in `dir`, loading `snippets.json` if present.
    ///
    /// A corrupt file is renamed to `snippets.corrupt-<unix time>.json` (and logged) rather than
    /// overwritten, and the store starts empty. Fails only on I/O errors (e.g. the directory
    /// cannot be created or the file cannot be read).
    pub fn open(dir: impl AsRef<Path>) -> io::Result<Self> {
        let dir = dir.as_ref();
        fs::create_dir_all(dir)?;
        let path = dir.join(FILE_NAME);
        let mut state = match fs::read(&path) {
            Ok(bytes) => match serde_json::from_slice::<FileData>(&bytes) {
                Ok(data) => State { snippets: data.snippets, next_id: data.next_id },
                Err(e) => {
                    let backup = dir.join(format!("snippets.corrupt-{}.json", Utc::now().timestamp()));
                    log::warn!("snippets: {} is unreadable ({e}); moved to {}", path.display(), backup.display());
                    fs::rename(&path, &backup)?;
                    State::default()
                }
            },
            Err(e) if e.kind() == io::ErrorKind::NotFound => State::default(),
            Err(e) => return Err(e),
        };
        state.sanitize();

        let (tx, rx) = mpsc::channel::<()>();
        let inner = Arc::new(Inner {
            state: RwLock::new(state),
            generation: AtomicU64::new(0),
            persist: Some(Persist {
                path,
                saved_generation: AtomicU64::new(0),
                write_lock: Mutex::new(()),
                saver: Mutex::new(Some(tx)),
            }),
        });
        let weak: Weak<Inner> = Arc::downgrade(&inner);
        std::thread::Builder::new().name("sauron-snippets-save".into()).spawn(move || {
            while rx.recv().is_ok() {
                // Debounce bursts of edits (imports, rapid use counts).
                loop {
                    match rx.recv_timeout(SAVE_DEBOUNCE) {
                        Ok(()) => continue,
                        Err(RecvTimeoutError::Timeout) => break,
                        Err(RecvTimeoutError::Disconnected) => return,
                    }
                }
                let Some(inner) = weak.upgrade() else { return };
                if let Err(e) = inner.save() {
                    log::warn!("snippets: save failed: {e}");
                }
            }
        })?;
        Ok(Self { inner })
    }

    /// A store that is never written to disk (tests, previews).
    pub fn in_memory() -> Self {
        Self {
            inner: Arc::new(Inner {
                state: RwLock::new(State { snippets: Vec::new(), next_id: 1 }),
                generation: AtomicU64::new(0),
                persist: None,
            }),
        }
    }

    /// The file backing this store, if any.
    pub fn path(&self) -> Option<&Path> {
        self.inner.persist.as_ref().map(|p| p.path.as_path())
    }

    /// Increases on every change; compare to detect that cached data is stale.
    pub fn generation(&self) -> u64 {
        self.inner.generation.load(Ordering::SeqCst)
    }

    /// Writes pending changes now (normally done in the background ~300 ms after a change).
    pub fn flush(&self) -> io::Result<()> {
        self.inner.save()
    }

    /// Number of snippets.
    pub fn len(&self) -> usize {
        self.inner.read().snippets.len()
    }

    /// True if there are no snippets.
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// All snippets, in creation order.
    pub fn all(&self) -> Vec<Snippet> {
        self.inner.read().snippets.clone()
    }

    /// A snippet by id.
    pub fn get(&self, id: u64) -> Option<Snippet> {
        self.inner.read().snippets.iter().find(|s| s.id == id).cloned()
    }

    /// The snippet with exactly this keyword (case-sensitive).
    pub fn by_keyword(&self, keyword: &str) -> Option<Snippet> {
        self.inner.read().snippets.iter().find(|s| s.keyword.as_deref() == Some(keyword)).cloned()
    }

    /// The snippet with this name: an exact match first, then a case-insensitive one.
    pub fn by_name(&self, name: &str) -> Option<Snippet> {
        let st = self.inner.read();
        st.snippets
            .iter()
            .find(|s| s.name == name)
            .or_else(|| st.snippets.iter().find(|s| s.name.to_lowercase() == name.to_lowercase()))
            .cloned()
    }

    /// All `(keyword, id)` pairs.
    pub fn keywords(&self) -> Vec<(String, u64)> {
        self.inner.read().snippets.iter().filter_map(|s| Some((s.keyword.clone()?, s.id))).collect()
    }

    /// A `{snippet name="…"}` resolver for [`placeholders::Context::snippet_lookup`].
    pub fn snippet_lookup(&self) -> TextFn {
        let store = self.clone();
        Box::new(move |name| store.by_name(name).map(|s| s.text))
    }

    /// Checks that `keyword` is well-formed and not used by a snippet other than `except`.
    pub fn check_keyword(&self, keyword: &str, except: Option<u64>) -> Result<(), StoreError> {
        validate_keyword(keyword).map_err(StoreError::InvalidKeyword)?;
        match self.inner.read().keyword_owner(keyword, except) {
            Some(by) => Err(StoreError::KeywordTaken { keyword: keyword.to_owned(), by }),
            None => Ok(()),
        }
    }

    /// Adds a snippet.
    pub fn create(&self, draft: SnippetDraft) -> Result<Snippet, StoreError> {
        let draft = normalize(draft)?;
        let mut st = self.inner.write();
        if let Some(k) = &draft.keyword
            && let Some(by) = st.keyword_owner(k, None)
        {
            return Err(StoreError::KeywordTaken { keyword: k.clone(), by });
        }
        let now = Utc::now();
        let snippet = Snippet {
            id: st.alloc_id(),
            name: draft.name,
            text: draft.text,
            keyword: draft.keyword,
            tags: draft.tags,
            created: now,
            updated: now,
            use_count: 0,
            last_used: None,
        };
        st.snippets.push(snippet.clone());
        self.inner.touch();
        Ok(snippet)
    }

    /// Replaces the editable fields of snippet `id`.
    pub fn update(&self, id: u64, draft: SnippetDraft) -> Result<Snippet, StoreError> {
        let draft = normalize(draft)?;
        let mut st = self.inner.write();
        if let Some(k) = &draft.keyword
            && let Some(by) = st.keyword_owner(k, Some(id))
        {
            return Err(StoreError::KeywordTaken { keyword: k.clone(), by });
        }
        let s = st.snippets.iter_mut().find(|s| s.id == id).ok_or(StoreError::NotFound(id))?;
        s.name = draft.name;
        s.text = draft.text;
        s.keyword = draft.keyword;
        s.tags = draft.tags;
        s.updated = Utc::now();
        let s = s.clone();
        self.inner.touch();
        Ok(s)
    }

    /// Removes snippet `id` and returns it.
    pub fn delete(&self, id: u64) -> Result<Snippet, StoreError> {
        let mut st = self.inner.write();
        let idx = st.snippets.iter().position(|s| s.id == id).ok_or(StoreError::NotFound(id))?;
        let s = st.snippets.remove(idx);
        self.inner.touch();
        Ok(s)
    }

    /// Bumps the use count and last-used time (call after pasting or expanding). Returns false if
    /// the snippet no longer exists.
    pub fn record_use(&self, id: u64) -> bool {
        let mut st = self.inner.write();
        let Some(s) = st.snippets.iter_mut().find(|s| s.id == id) else { return false };
        s.use_count += 1;
        s.last_used = Some(Utc::now());
        self.inner.touch();
        true
    }

    /// Fuzzy search over name, keyword, tags and (the start of) the text, best first.
    ///
    /// An exact keyword match always ranks first; ties are broken by use count, recency and name.
    /// The empty query returns the most used / most recently used snippets.
    pub fn search(&self, query: &str, limit: usize) -> Vec<SearchHit> {
        let st = self.inner.read();
        let query = query.trim();
        let mut hits: Vec<(u32, &Snippet)> = if query.is_empty() {
            st.snippets.iter().map(|s| (0, s)).collect()
        } else {
            let pattern = Pattern::parse(query, CaseMatching::Smart, Normalization::Smart);
            MATCHER.with(|m| {
                let m = &mut *m.borrow_mut();
                let mut buf = Vec::new();
                st.snippets
                    .iter()
                    .filter_map(|s| {
                        let mut score = |hay: &str, weight: u32| {
                            pattern.score(Utf32Str::new(hay, &mut buf), m).map(|x| x.saturating_mul(weight))
                        };
                        let text_end = s.text.char_indices().nth(SEARCH_TEXT_CHARS).map_or(s.text.len(), |(i, _)| i);
                        let best = [
                            score(&s.name, 3),
                            s.keyword.as_deref().and_then(|k| score(k, 3)),
                            s.tags.iter().filter_map(|t| score(t, 2)).max(),
                            score(&s.text[..text_end], 1),
                        ]
                        .into_iter()
                        .flatten()
                        .max()?;
                        let exact_keyword = s.keyword.as_deref() == Some(query);
                        let bonus = u32::try_from(s.use_count.min(50)).unwrap_or(50);
                        Some((if exact_keyword { u32::MAX / 2 } else { best.saturating_add(bonus) }, s))
                    })
                    .collect()
            })
        };
        hits.sort_by(|(sa, a), (sb, b)| {
            sb.cmp(sa)
                .then(b.use_count.cmp(&a.use_count))
                .then(b.last_used.cmp(&a.last_used))
                .then(b.updated.cmp(&a.updated))
                .then(a.name.cmp(&b.name))
        });
        hits.into_iter().take(limit).map(|(score, s)| SearchHit { snippet: s.clone(), score }).collect()
    }

    /// Imports Raycast's snippet JSON: `[{"name": …, "text": …, "keyword": …}]` (an object with a
    /// `snippets` array is accepted too). Exact duplicates (same name and text) are skipped and
    /// keywords that collide or are malformed are dropped, keeping the snippet.
    pub fn import_raycast_json(&self, json: &str) -> Result<ImportReport, StoreError> {
        #[derive(Deserialize)]
        struct Item {
            #[serde(default)]
            name: Option<String>,
            #[serde(default)]
            text: Option<String>,
            #[serde(default)]
            keyword: Option<String>,
        }
        #[derive(Deserialize)]
        #[serde(untagged)]
        enum Doc {
            List(Vec<Item>),
            Wrapped { snippets: Vec<Item> },
        }
        let doc: Doc =
            serde_json::from_str(json.trim_start_matches('\u{feff}')).map_err(|e| StoreError::Parse(e.to_string()))?;
        let items = match doc {
            Doc::List(v) | Doc::Wrapped { snippets: v } => v,
        };
        let items = items
            .into_iter()
            .map(|i| ImportItem {
                name: i.name.unwrap_or_default(),
                text: i.text.unwrap_or_default(),
                keyword: i.keyword,
                tags: Vec::new(),
            })
            .collect();
        Ok(self.import_items(items, ImportReport::default()))
    }

    /// Imports an Espanso match file (basic `matches:` entries with `trigger`/`triggers` and
    /// `replace`, including block scalars). The first trigger becomes the keyword, `label` the name,
    /// `$|$` becomes `{cursor}` and literal braces are escaped. Entries using forms, images, HTML or
    /// regex triggers are skipped; `{{variables}}` are kept as plain text (noted in the report).
    pub fn import_espanso_yaml(&self, yaml: &str) -> Result<ImportReport, StoreError> {
        let matches = espanso::parse(yaml).map_err(StoreError::Parse)?;
        let mut report = ImportReport::default();
        let mut items = Vec::new();
        for m in matches {
            let label = m.label.clone().or_else(|| m.triggers.first().cloned()).unwrap_or_default();
            if let Some(feature) = m.unsupported {
                report.skipped_invalid += 1;
                report.notes.push(format!("\"{label}\": skipped, uses Espanso {feature}"));
                continue;
            }
            let Some(replace) = m.replace else {
                report.skipped_invalid += 1;
                continue;
            };
            if m.triggers.len() > 1 {
                report.notes.push(format!("\"{label}\": only the first trigger was kept as keyword"));
            }
            if m.has_vars {
                report.notes.push(format!("\"{label}\": Espanso variables were imported as plain text"));
            }
            let mut text = placeholders::escape(&replace);
            if let Some(pos) = text.find("$|$") {
                text.replace_range(pos..pos + 3, "{cursor}");
                text = text.replace("$|$", "");
            }
            items.push(ImportItem { name: label, text, keyword: m.triggers.into_iter().next(), tags: Vec::new() });
        }
        Ok(self.import_items(items, report))
    }

    fn import_items(&self, items: Vec<ImportItem>, mut report: ImportReport) -> ImportReport {
        let mut st = self.inner.write();
        let now = Utc::now();
        for item in items {
            if item.text.is_empty() {
                report.skipped_invalid += 1;
                continue;
            }
            let mut name = item.name.trim().to_owned();
            if name.is_empty() {
                name = derive_name(&item.text);
            }
            if st.snippets.iter().any(|s| s.name == name && s.text == item.text) {
                report.skipped_duplicates += 1;
                continue;
            }
            let mut keyword = item.keyword.map(|k| k.trim().to_owned()).filter(|k| !k.is_empty());
            if let Some(k) = keyword.clone() {
                let problem = match validate_keyword(&k) {
                    Err(e) => Some(e.to_string()),
                    Ok(()) => st.keyword_owner(&k, None).map(|_| "keyword already in use".to_owned()),
                };
                if let Some(reason) = problem {
                    report.keywords_dropped.push(DroppedKeyword { name: name.clone(), keyword: k, reason });
                    keyword = None;
                }
            }
            let id = st.alloc_id();
            st.snippets.push(Snippet {
                id,
                name,
                text: item.text,
                keyword,
                tags: normalize_tags(item.tags),
                created: now,
                updated: now,
                use_count: 0,
                last_used: None,
            });
            report.imported += 1;
        }
        if report.imported > 0 {
            self.inner.touch();
        }
        report
    }

    /// Exports all snippets as Raycast-compatible JSON (`[{"name", "text", "keyword"?}]`), pretty
    /// printed and unencrypted. Tags and usage data are not part of that format.
    pub fn export_json(&self) -> String {
        #[derive(Serialize)]
        struct Item<'a> {
            name: &'a str,
            text: &'a str,
            #[serde(skip_serializing_if = "Option::is_none")]
            keyword: Option<&'a str>,
        }
        let st = self.inner.read();
        let items: Vec<Item<'_>> =
            st.snippets.iter().map(|s| Item { name: &s.name, text: &s.text, keyword: s.keyword.as_deref() }).collect();
        serde_json::to_string_pretty(&items).unwrap_or_else(|_| "[]".to_owned())
    }
}

fn normalize(draft: SnippetDraft) -> Result<SnippetDraft, StoreError> {
    let name = draft.name.trim().to_owned();
    if name.is_empty() {
        return Err(StoreError::EmptyName);
    }
    if draft.text.is_empty() {
        return Err(StoreError::EmptyText);
    }
    let keyword = draft.keyword.map(|k| k.trim().to_owned()).filter(|k| !k.is_empty());
    if let Some(k) = &keyword {
        validate_keyword(k).map_err(StoreError::InvalidKeyword)?;
    }
    Ok(SnippetDraft { name, text: draft.text, keyword, tags: normalize_tags(draft.tags) })
}

fn normalize_tags(tags: Vec<String>) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for t in tags {
        let t = t.trim();
        if !t.is_empty() && !out.iter().any(|o| o == t) {
            out.push(t.to_owned());
        }
    }
    out
}

/// A name for an imported snippet that has none: its first non-empty line, shortened.
fn derive_name(text: &str) -> String {
    let line = text.lines().map(str::trim).find(|l| !l.is_empty()).unwrap_or("Untitled");
    let mut name: String = line.chars().take(40).collect();
    if line.chars().count() > 40 {
        name.push('…');
    }
    name
}

#[cfg(test)]
mod tests;
