//! The in-memory history: ordering, de-duplication, retention and search. No I/O.

use std::path::PathBuf;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use nucleo_matcher::pattern::{CaseMatching, Normalization, Pattern};
use nucleo_matcher::{Config, Matcher, Utf32Str};
use serde::{Deserialize, Serialize};

use crate::{ClipEntry, ClipKind, ImageMeta};

/// Characters of an entry's text that take part in search.
const SEARCH_TEXT_CHARS: usize = 4096;

pub(crate) fn to_ms(t: SystemTime) -> u64 {
    t.duration_since(UNIX_EPOCH).map(|d| d.as_millis() as u64).unwrap_or(0)
}

pub(crate) fn from_ms(ms: u64) -> SystemTime {
    UNIX_EPOCH + Duration::from_millis(ms)
}

/// One entry as persisted in the (encrypted) index.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub(crate) struct Record {
    pub id: u64,
    pub kind: ClipKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    pub preview: String,
    /// Text kinds: the first `INLINE_TEXT_CHARS` characters (the whole text unless `payload`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub files: Vec<PathBuf>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub image: Option<ImageMeta>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_app: Option<String>,
    pub copied_at_ms: u64,
    #[serde(default)]
    pub pinned: bool,
    #[serde(default)]
    pub char_count: usize,
    #[serde(default)]
    pub truncated: bool,
    /// Content hash for de-duplication (see `capture`).
    pub hash: u64,
    /// A payload blob holds the full text and/or HTML/RTF.
    #[serde(default)]
    pub payload: bool,
    /// The payload has HTML or RTF.
    #[serde(default)]
    pub rich: bool,
}

impl Record {
    pub fn to_entry(&self) -> ClipEntry {
        ClipEntry {
            id: self.id,
            kind: self.kind,
            title: self.title.clone(),
            preview: self.preview.clone(),
            text: self.text.clone(),
            files: self.files.clone(),
            image: self.image,
            source_app: self.source_app.clone(),
            copied_at: from_ms(self.copied_at_ms),
            pinned: self.pinned,
            char_count: self.char_count,
            truncated: self.truncated,
        }
    }

    /// True when `other` holds the same content (hash plus cheap exact checks against collisions).
    fn same_content(&self, other: &Record) -> bool {
        self.hash == other.hash
            && self.kind.is_text() == other.kind.is_text()
            && self.char_count == other.char_count
            && self.text == other.text
            && self.files == other.files
            && self.image == other.image
    }

    fn haystack(&self) -> String {
        let mut s = String::new();
        if let Some(t) = &self.title {
            s.push_str(t);
            s.push('\n');
        }
        if let Some(app) = &self.source_app {
            let app = app.strip_suffix(".exe").or_else(|| app.strip_suffix(".EXE")).unwrap_or(app);
            s.push_str(app);
            s.push('\n');
        }
        for f in &self.files {
            if let Some(name) = f.file_name() {
                s.push_str(&name.to_string_lossy());
                s.push('\n');
            }
        }
        match &self.text {
            Some(t) => s.extend(t.chars().take(SEARCH_TEXT_CHARS)),
            None => s.push_str(&self.preview),
        }
        s
    }
}

pub(crate) struct Item {
    pub rec: Record,
    hay: String,
}

impl Item {
    fn new(rec: Record) -> Self {
        let hay = rec.haystack();
        Self { rec, hay }
    }
}

/// Entries, newest first.
#[derive(Default)]
pub(crate) struct History {
    items: Vec<Item>,
    next_id: u64,
}

impl History {
    pub fn from_records(records: Vec<Record>, next_id: u64) -> Self {
        let max = records.iter().map(|r| r.id).max().unwrap_or(0);
        Self { items: records.into_iter().map(Item::new).collect(), next_id: next_id.max(max + 1).max(1) }
    }

    pub fn records(&self) -> impl Iterator<Item = &Record> {
        self.items.iter().map(|i| &i.rec)
    }

    pub fn next_id(&self) -> u64 {
        self.next_id.max(1)
    }

    pub fn len(&self) -> usize {
        self.items.len()
    }

    pub fn alloc_id(&mut self) -> u64 {
        let id = self.next_id();
        self.next_id = id + 1;
        id
    }

    pub fn get(&self, id: u64) -> Option<&Record> {
        self.items.iter().find(|i| i.rec.id == id).map(|i| &i.rec)
    }

    fn position(&self, id: u64) -> Option<usize> {
        self.items.iter().position(|i| i.rec.id == id)
    }

    /// The id of an existing entry with the same content as `rec`.
    pub fn find_duplicate(&self, rec: &Record) -> Option<u64> {
        self.items.iter().find(|i| i.rec.same_content(rec)).map(|i| i.rec.id)
    }

    /// Inserts a new entry as the newest.
    pub fn push_front(&mut self, rec: Record) {
        self.next_id = self.next_id().max(rec.id + 1);
        self.items.insert(0, Item::new(rec));
    }

    /// Makes `id` the newest entry, stamped `at_ms`; optionally updates its source app.
    pub fn touch(&mut self, id: u64, at_ms: u64, source_app: Option<String>) -> bool {
        let Some(pos) = self.position(id) else { return false };
        let mut item = self.items.remove(pos);
        item.rec.copied_at_ms = at_ms;
        if source_app.is_some() && source_app != item.rec.source_app {
            item.rec.source_app = source_app;
            item.hay = item.rec.haystack();
        }
        self.items.insert(0, item);
        true
    }

    pub fn set_pinned(&mut self, id: u64, pinned: bool) -> bool {
        match self.position(id) {
            Some(pos) => {
                self.items[pos].rec.pinned = pinned;
                true
            }
            None => false,
        }
    }

    pub fn set_title(&mut self, id: u64, title: Option<String>) -> bool {
        let Some(pos) = self.position(id) else { return false };
        let title = title.map(|t| t.trim().to_string()).filter(|t| !t.is_empty());
        let item = &mut self.items[pos];
        item.rec.title = title;
        item.hay = item.rec.haystack();
        true
    }

    pub fn remove(&mut self, id: u64) -> Option<Record> {
        self.position(id).map(|pos| self.items.remove(pos).rec)
    }

    /// Removes every entry matching `pred`, returning them.
    pub fn remove_where(&mut self, mut pred: impl FnMut(&Record) -> bool) -> Vec<Record> {
        let mut removed = Vec::new();
        let mut kept = Vec::with_capacity(self.items.len());
        for item in self.items.drain(..) {
            if pred(&item.rec) {
                removed.push(item.rec);
            } else {
                kept.push(item);
            }
        }
        self.items = kept;
        removed
    }

    /// Applies retention: unpinned entries older than `max_age` go, then the oldest unpinned
    /// ones until at most `max_entries` remain (pinned entries are never removed).
    pub fn prune(&mut self, now_ms: u64, max_age: Option<Duration>, max_entries: usize) -> Vec<Record> {
        let mut removed = match max_age {
            Some(age) => {
                let age_ms = age.as_millis().min(u64::MAX as u128) as u64;
                let cutoff = now_ms.saturating_sub(age_ms);
                self.remove_where(|r| !r.pinned && r.copied_at_ms < cutoff)
            }
            None => Vec::new(),
        };
        while self.items.len() > max_entries {
            match self.items.iter().rposition(|i| !i.rec.pinned) {
                Some(pos) => removed.push(self.items.remove(pos).rec),
                None => break,
            }
        }
        removed
    }

    /// Entries, newest first, optionally of one kind; `limit == 0` means no limit.
    pub fn newest(&self, kind: Option<ClipKind>, limit: usize) -> Vec<ClipEntry> {
        let limit = if limit == 0 { usize::MAX } else { limit };
        self.items
            .iter()
            .filter(|i| kind.is_none_or(|k| i.rec.kind == k))
            .take(limit)
            .map(|i| i.rec.to_entry())
            .collect()
    }

    /// Fuzzy search over title, source app, file names and text; best match first, newer first on ties.
    pub fn search(&self, query: &str, kind: Option<ClipKind>, limit: usize) -> Vec<ClipEntry> {
        if query.trim().is_empty() {
            return self.newest(kind, limit);
        }
        let limit = if limit == 0 { usize::MAX } else { limit };
        let pattern = Pattern::parse(query, CaseMatching::Smart, Normalization::Smart);
        let mut matcher = Matcher::new(Config::DEFAULT);
        let mut buf = Vec::new();
        let mut hits: Vec<(u32, usize)> = self
            .items
            .iter()
            .enumerate()
            .filter(|(_, i)| kind.is_none_or(|k| i.rec.kind == k))
            .filter_map(|(pos, i)| pattern.score(Utf32Str::new(&i.hay, &mut buf), &mut matcher).map(|s| (s, pos)))
            .collect();
        hits.sort_by(|a, b| b.0.cmp(&a.0).then(a.1.cmp(&b.1)));
        hits.into_iter().take(limit).map(|(_, pos)| self.items[pos].rec.to_entry()).collect()
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    pub fn text_rec(id: u64, text: &str, at_ms: u64) -> Record {
        Record {
            id,
            kind: crate::classify::classify(text),
            title: None,
            preview: crate::classify::preview(text),
            text: Some(text.to_string()),
            files: Vec::new(),
            image: None,
            source_app: Some("notepad.exe".into()),
            copied_at_ms: at_ms,
            pinned: false,
            char_count: text.chars().count(),
            truncated: false,
            hash: crate::imaging::Fnv::new().update(text.as_bytes()).finish(),
            payload: false,
            rich: false,
        }
    }

    fn ids(entries: &[ClipEntry]) -> Vec<u64> {
        entries.iter().map(|e| e.id).collect()
    }

    fn history(texts: &[&str]) -> History {
        // texts[0] is the oldest.
        let mut h = History::default();
        for (i, t) in texts.iter().enumerate() {
            let id = h.alloc_id();
            h.push_front(text_rec(id, t, 1_000 * (i as u64 + 1)));
        }
        h
    }

    #[test]
    fn newest_first_and_ids() {
        let h = history(&["one", "two", "three"]);
        assert_eq!(ids(&h.newest(None, 0)), vec![3, 2, 1]);
        assert_eq!(ids(&h.newest(None, 2)), vec![3, 2]);
        assert_eq!(h.next_id(), 4);
    }

    #[test]
    fn duplicate_moves_to_top_keeping_identity() {
        let mut h = history(&["alpha", "beta", "gamma"]);
        h.set_pinned(1, true);
        h.set_title(1, Some("  First  ".into()));
        let again = text_rec(99, "alpha", 50_000);
        let dup = h.find_duplicate(&again).unwrap();
        assert_eq!(dup, 1);
        assert!(h.touch(dup, again.copied_at_ms, Some("code.exe".into())));
        let all = h.newest(None, 0);
        assert_eq!(ids(&all), vec![1, 3, 2]);
        assert!(all[0].pinned);
        assert_eq!(all[0].title.as_deref(), Some("First"));
        assert_eq!(all[0].source_app.as_deref(), Some("code.exe"));
        assert_eq!(all[0].copied_at, from_ms(50_000));
        assert!(h.find_duplicate(&text_rec(100, "delta", 1)).is_none());
    }

    #[test]
    fn hash_collision_is_not_a_duplicate() {
        let h = history(&["alpha"]);
        let mut other = text_rec(5, "omega", 1);
        other.hash = h.get(1).unwrap().hash;
        assert!(h.find_duplicate(&other).is_none());
    }

    #[test]
    fn prune_by_age_keeps_pinned() {
        let day = 86_400_000u64;
        let mut h = History::default();
        for (id, age_days) in [(1u64, 100u64), (2, 95), (3, 10), (4, 0)] {
            h.push_front(text_rec(id, &format!("t{id}"), 200 * day - age_days * day));
        }
        h.set_pinned(1, true);
        let removed = h.prune(200 * day, Some(Duration::from_secs(90 * 86_400)), 1000);
        assert_eq!(removed.iter().map(|r| r.id).collect::<Vec<_>>(), vec![2]);
        assert_eq!(ids(&h.newest(None, 0)), vec![4, 3, 1]);
        // No max age: nothing expires.
        assert!(h.prune(10_000 * day, None, 1000).is_empty());
    }

    #[test]
    fn prune_by_count_evicts_oldest_unpinned() {
        let mut h = history(&["a", "b", "c", "d", "e"]); // ids 1..=5, 1 oldest
        h.set_pinned(1, true);
        h.set_pinned(3, true);
        let removed = h.prune(10_000, None, 3);
        assert_eq!(removed.iter().map(|r| r.id).collect::<Vec<_>>(), vec![2, 4]);
        assert_eq!(ids(&h.newest(None, 0)), vec![5, 3, 1]);
        // Only pinned entries left above the cap: nothing more is removed.
        h.set_pinned(5, true);
        assert!(h.prune(10_000, None, 1).is_empty());
        assert_eq!(h.len(), 3);
    }

    #[test]
    fn remove_where_and_remove() {
        let mut h = history(&["a", "b", "c"]);
        assert_eq!(h.remove(2).map(|r| r.id), Some(2));
        assert!(h.remove(2).is_none());
        let gone = h.remove_where(|r| r.copied_at_ms >= 3_000);
        assert_eq!(gone.len(), 1);
        assert_eq!(ids(&h.newest(None, 0)), vec![1]);
        // Ids are never reused.
        assert_eq!(h.alloc_id(), 4);
    }

    #[test]
    fn search_ranks_and_filters() {
        let mut h = history(&[
            "https://github.com/rust-lang/rust",
            "meeting notes about the roadmap",
            "#ff8800",
            "someone@example.com",
            "rust is fun",
        ]);
        let r = ids(&h.search("rust", None, 0));
        assert_eq!(r.len(), 2);
        assert!(r.contains(&1) && r.contains(&5));
        assert_eq!(ids(&h.search("rust", Some(ClipKind::Link), 0)), vec![1]);
        assert_eq!(ids(&h.search("", Some(ClipKind::Color), 0)), vec![3]);
        assert_eq!(ids(&h.search("  ", None, 2)), vec![5, 4]);
        assert!(h.search("zzzzqqq", None, 0).is_empty());
        // Title and source app are searchable.
        h.set_title(2, Some("Quarterly plan".into()));
        assert_eq!(ids(&h.search("quarterly", None, 0)), vec![2]);
        assert_eq!(h.search("notepad", None, 0).len(), 5);
        assert_eq!(h.search("notepad", None, 3).len(), 3);
    }

    #[test]
    fn search_prefers_newer_on_equal_scores() {
        let h = history(&["same text", "other", "same text!"]);
        let r = h.search("same text", None, 0);
        assert_eq!(ids(&r)[0], 3);
    }

    #[test]
    fn search_finds_file_names() {
        let mut h = History::default();
        let mut rec = text_rec(1, "x", 1);
        rec.kind = ClipKind::Files;
        rec.text = None;
        rec.files = vec![PathBuf::from(r"C:\Reports\budget-2026.xlsx"), PathBuf::from(r"C:\Reports\notes.md")];
        rec.preview = "budget-2026.xlsx, notes.md".into();
        h.push_front(rec);
        h.push_front(text_rec(2, "unrelated", 2));
        assert_eq!(ids(&h.search("budget", None, 0)), vec![1]);
        assert_eq!(ids(&h.search("budget", Some(ClipKind::Text), 0)), Vec::<u64>::new());
        // Folder names in the path are not part of the haystack.
        assert!(h.search("reports", None, 0).is_empty());
    }

    #[test]
    fn rename_clears_blank_titles() {
        let mut h = history(&["a"]);
        assert!(h.set_title(1, Some("   ".into())));
        assert_eq!(h.get(1).unwrap().title, None);
        assert!(!h.set_title(42, None));
        assert!(!h.set_pinned(42, true));
    }

    #[test]
    fn from_records_repairs_next_id() {
        let h = History::from_records(vec![text_rec(7, "a", 1), text_rec(3, "b", 0)], 2);
        assert_eq!(h.next_id(), 8);
        assert_eq!(ids(&h.newest(None, 0)), vec![7, 3]);
    }
}
