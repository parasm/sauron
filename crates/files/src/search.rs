//! Fuzzy ranking over the store with `nucleo-matcher`, parallelised with rayon.
//!
//! Scoring runs over every live entry (name only, with a cheaper secondary pass on the
//! ancestor directory names for multi-word / path-ish queries); highlights are computed
//! only for the entries that make the cut.

use std::borrow::Cow;
use std::path::{MAIN_SEPARATOR, Path, PathBuf};
use std::time::SystemTime;

use nucleo_matcher::pattern::{Atom, AtomKind, CaseMatching, Normalization, Pattern};
use nucleo_matcher::{Config, Matcher, Utf32Str};
use rayon::prelude::*;

use crate::meta::from_unix_secs;
use crate::names::{compose, same_name};
use crate::store::{Entry, F_ASCII, F_DECOMPOSED, ROOT_BIT, Store, rel_components};

/// One search (or recent-files) result.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FileHit {
    /// Absolute path, exactly as it is on disk.
    pub path: PathBuf,
    /// File or folder name, for display. On macOS accents are always composed (one character for
    /// `é`), whatever the path has; macOS finds the file under either name.
    pub name: String,
    /// Parent folder for display, with the home folder shortened to `~` (e.g. `~\Documents\Work`,
    /// `~/Documents/Work`) and `iCloud Drive` for that folder on macOS.
    pub parent_display: String,
    /// A folder. macOS packages (apps, photo libraries) count as files, like in the Finder.
    pub is_dir: bool,
    /// Size in bytes; `None` for directories and macOS packages.
    pub size: Option<u64>,
    /// Last write time, if known.
    pub modified: Option<SystemTime>,
    /// Higher is better. Only comparable within one query.
    pub score: u32,
    /// Indices into `name.chars()` that matched the query, sorted and unique.
    pub highlights: Vec<u32>,
}

/// Bonus weights. Nucleo's own scores are roughly 16 per matched char plus boundary
/// bonuses, so a short query scores ~50..150 on a good name.
const BONUS_EXACT: u32 = 500;
const BONUS_PREFIX: u32 = 150;
const BONUS_WORD_PREFIX: u32 = 50;
const BONUS_EXT: u32 = 200;
const BONUS_DIR_BIAS: u32 = 400;
const BONUS_DEPTH_STEP: u32 = 5;
const MAX_DEPTH_BONUS_LEVELS: u32 = 12;

pub(crate) struct ParsedQuery {
    /// Every word, all of which must match the name (primary pass).
    name_pattern: Pattern,
    /// Secondary pass (multi-word / path-ish only): last word on the name...
    last_atom: Option<Atom>,
    /// ...and the other words on the name or any ancestor directory name.
    ancestor_atoms: Vec<Atom>,
    /// Query ended with `/` or `\`: favour directories.
    dir_bias: bool,
    /// Lowercase extension when the last word contains a dot (`report.pdf` -> `pdf`).
    ext: Option<String>,
    /// Lowercase first word, for prefix bonuses.
    first_lower: String,
    /// Lowercase words joined by a single space, for the exact-name bonus.
    full_lower: String,
}

impl ParsedQuery {
    pub(crate) fn parse(query: &str) -> Option<Self> {
        let query = compose(query);
        let raw = query.trim();
        let dir_bias = raw.ends_with(['/', '\\']);
        let parts: Vec<&str> =
            raw.split(|c: char| c.is_whitespace() || c == '/' || c == '\\').filter(|s| !s.is_empty()).collect();
        let (&last, rest) = parts.split_last()?;
        let mk = |s: &str| Atom::new(s, CaseMatching::Ignore, Normalization::Smart, AtomKind::Fuzzy, false);
        let joined = parts.join(" ");
        let name_pattern = Pattern::new(&joined, CaseMatching::Ignore, Normalization::Smart, AtomKind::Fuzzy);
        let (last_atom, ancestor_atoms) =
            if rest.is_empty() { (None, Vec::new()) } else { (Some(mk(last)), rest.iter().map(|s| mk(s)).collect()) };
        let ext = last.rsplit_once('.').map(|(_, e)| e).filter(|e| !e.is_empty()).map(str::to_lowercase);
        Some(Self {
            name_pattern,
            last_atom,
            ancestor_atoms,
            dir_bias,
            ext,
            first_lower: parts[0].to_lowercase(),
            full_lower: joined.to_lowercase(),
        })
    }
}

fn matcher_config() -> Config {
    let mut cfg = Config::DEFAULT;
    cfg.prefer_prefix = true;
    cfg
}

/// The name of an entry as it is matched and shown.
fn display_name<'a>(store: &'a Store, e: &Entry) -> Cow<'a, str> {
    let name = store.name(e);
    if e.flags & F_DECOMPOSED != 0 { compose(name) } else { Cow::Borrowed(name) }
}

/// A `Utf32Str` view of an entry's display name, one unit per `char` (so match indices are char
/// indices).
fn utf32<'a>(store: &'a Store, e: &Entry, buf: &'a mut Vec<char>) -> Utf32Str<'a> {
    if e.flags & F_ASCII != 0 {
        Utf32Str::Ascii(store.name(e).as_bytes())
    } else {
        buf.clear();
        buf.extend(display_name(store, e).chars());
        Utf32Str::Unicode(buf.as_slice())
    }
}

/// Case-insensitive `starts_with` for file names.
fn starts_with_ci(name: &str, prefix_lower: &str) -> bool {
    if name.is_ascii() && prefix_lower.is_ascii() {
        name.len() >= prefix_lower.len() && name.as_bytes()[..prefix_lower.len()].eq_ignore_ascii_case(prefix_lower.as_bytes())
    } else {
        let mut n = name.chars().flat_map(char::to_lowercase);
        prefix_lower.chars().all(|p| n.next() == Some(p))
    }
}

/// `prefix_lower` starts some word of `name` (after a non-alphanumeric character).
fn word_starts_with_ci(name: &str, prefix_lower: &str) -> bool {
    let mut prev_boundary = false;
    for (i, c) in name.char_indices() {
        if prev_boundary && starts_with_ci(&name[i..], prefix_lower) {
            return true;
        }
        prev_boundary = !c.is_alphanumeric();
    }
    false
}

fn extension(name: &str) -> Option<&str> {
    name.rsplit_once('.').map(|(_, e)| e).filter(|e| !e.is_empty())
}

fn recency_bonus(now: u32, mtime: u32) -> u32 {
    if mtime == 0 {
        return 0;
    }
    match now.saturating_sub(mtime) {
        a if a < 3_600 => 80,
        a if a < 86_400 => 60,
        a if a < 7 * 86_400 => 40,
        a if a < 30 * 86_400 => 20,
        _ => 0,
    }
}

/// Bonuses that do not depend on the fuzzy score.
fn static_bonus(store: &Store, e: &Entry, q: &ParsedQuery, now: u32) -> u32 {
    let name = &*display_name(store, e);
    let mut b = 0;
    if same_name(name, &q.full_lower) {
        b += BONUS_EXACT;
    }
    if starts_with_ci(name, &q.first_lower) {
        b += BONUS_PREFIX;
    } else if word_starts_with_ci(name, &q.first_lower) {
        b += BONUS_WORD_PREFIX;
    }
    if let Some(qe) = &q.ext
        && extension(name).is_some_and(|ne| same_name(ne, qe))
    {
        b += BONUS_EXT;
    }
    b += MAX_DEPTH_BONUS_LEVELS.saturating_sub(e.depth as u32) * BONUS_DEPTH_STEP;
    b += recency_bonus(now, e.mtime);
    if q.dir_bias && e.is_dir() {
        b += BONUS_DIR_BIAS;
    }
    b
}

/// Secondary pass: every ancestor atom must fuzzy-match the name or some ancestor
/// directory name. Returns the summed best scores.
fn ancestors_score(store: &Store, e: &Entry, q: &ParsedQuery, m: &mut Matcher, buf: &mut Vec<char>) -> Option<u32> {
    let mut total = 0u32;
    for atom in &q.ancestor_atoms {
        let mut best: Option<u16> = atom.score(utf32(store, e, buf), m);
        let mut p = e.parent;
        while p & ROOT_BIT == 0 {
            let pe = store.entry(p);
            if let Some(s) = atom.score(utf32(store, pe, buf), m) {
                best = Some(best.map_or(s, |b| b.max(s)));
            }
            p = pe.parent;
        }
        total += best? as u32;
    }
    Some(total)
}

fn score_entry(store: &Store, e: &Entry, q: &ParsedQuery, m: &mut Matcher, buf: &mut Vec<char>, now: u32) -> Option<u32> {
    let base = match q.name_pattern.score(utf32(store, e, buf), m) {
        Some(s) => s,
        None => {
            let last = q.last_atom.as_ref()?;
            let s_name = last.score(utf32(store, e, buf), m)? as u32;
            let anc = ancestors_score(store, e, q, m, buf)?;
            (s_name + anc / 2) * 3 / 4
        }
    };
    Some(base + static_bonus(store, e, q, now))
}

/// Match indices (char indices into the name) for a scored entry.
fn highlights(store: &Store, e: &Entry, q: &ParsedQuery, m: &mut Matcher, buf: &mut Vec<char>) -> Vec<u32> {
    let mut idx = Vec::new();
    let hay = utf32(store, e, buf);
    if q.name_pattern.indices(hay, m, &mut idx).is_none() {
        idx.clear();
        if let Some(last) = &q.last_atom {
            last.indices(hay, m, &mut idx);
        }
    }
    idx.sort_unstable();
    idx.dedup();
    idx
}

/// `parent` for display: `~` for the home folder.
pub(crate) fn display_parent(parent: &Path, home: Option<&Path>) -> String {
    #[cfg(target_os = "macos")]
    if let Some(name) = home.and_then(|home| crate::sys::places::icloud_display(home, parent)) {
        return compose(&name).into_owned();
    }
    if let Some(home) = home
        && let Some(rel) = rel_components(home, parent)
    {
        let mut s = String::from("~");
        for c in rel {
            s.push(MAIN_SEPARATOR);
            s.push_str(&compose(c));
        }
        return s;
    }
    compose(&parent.to_string_lossy()).into_owned()
}

pub(crate) fn hit_from_entry(store: &Store, idx: u32, home: Option<&Path>, score: u32, highlights: Vec<u32>) -> FileHit {
    let e = store.entry(idx);
    let path = store.full_path(idx);
    let parent_display = path.parent().map(|p| display_parent(p, home)).unwrap_or_default();
    FileHit {
        name: display_name(store, e).into_owned(),
        parent_display,
        is_dir: e.is_dir(),
        size: e.known_size(),
        modified: from_unix_secs(e.mtime),
        score,
        highlights,
        path,
    }
}

/// Ranks every live entry against `query` and returns the best `limit` hits.
pub(crate) fn search(store: &Store, query: &str, limit: usize, home: Option<&Path>) -> Vec<FileHit> {
    let Some(q) = ParsedQuery::parse(query) else { return Vec::new() };
    if limit == 0 || store.live() == 0 {
        return Vec::new();
    }
    let now = crate::meta::unix_secs(SystemTime::now());
    let entries = store.entries();
    let chunk = (entries.len() / (rayon::current_num_threads() * 4)).clamp(1024, 1 << 16);
    let cfg = matcher_config();

    let chunks: Vec<Vec<(u32, u32)>> = entries
        .par_chunks(chunk)
        .enumerate()
        .map_init(
            || (Matcher::new(cfg.clone()), Vec::<char>::new()),
            |(m, buf), (ci, es)| {
                let base = ci * chunk;
                let mut out = Vec::new();
                for (i, e) in es.iter().enumerate() {
                    if e.is_live()
                        && let Some(s) = score_entry(store, e, &q, m, buf, now)
                    {
                        out.push((s, (base + i) as u32));
                    }
                }
                out
            },
        )
        .collect();
    let mut hits: Vec<(u32, u32)> = chunks.into_iter().flatten().collect();

    let cmp = |a: &(u32, u32), b: &(u32, u32)| {
        b.0.cmp(&a.0).then_with(|| {
            let (ea, eb) = (store.entry(a.1), store.entry(b.1));
            ea.name_len.cmp(&eb.name_len).then(ea.depth.cmp(&eb.depth)).then(a.1.cmp(&b.1))
        })
    };
    if hits.len() > limit {
        hits.select_nth_unstable_by(limit, cmp);
        hits.truncate(limit);
    }
    hits.sort_unstable_by(cmp);

    let mut m = Matcher::new(cfg);
    let mut buf = Vec::new();
    hits.into_iter()
        .map(|(score, idx)| {
            let hl = highlights(store, store.entry(idx), &q, &mut m, &mut buf);
            hit_from_entry(store, idx, home, score, hl)
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::meta::unix_secs;
    use crate::store::tests::{dir, file, store_from};
    use crate::store::{ROOT_BIT, Store};
    use crate::testutil::abs;
    use std::time::Instant;

    fn names(hits: &[FileHit]) -> Vec<&str> {
        hits.iter().map(|h| h.name.as_str()).collect()
    }

    /// How [`abs`] of the same path looks in `parent_display`, without a home folder.
    fn shown(path: &str) -> String {
        abs(path).to_string_lossy().into_owned()
    }

    #[test]
    fn query_parsing() {
        let q = ParsedQuery::parse("  Docs/design\\  ").unwrap();
        assert!(q.dir_bias);
        assert_eq!(q.ancestor_atoms.len(), 1);
        assert!(q.last_atom.is_some());
        assert_eq!(q.first_lower, "docs");
        assert_eq!(q.full_lower, "docs design");
        assert_eq!(q.ext, None);
        let q = ParsedQuery::parse("Report.PDF").unwrap();
        assert_eq!(q.ext.as_deref(), Some("pdf"));
        assert!(q.last_atom.is_none());
        assert!(ParsedQuery::parse("  / ").is_none());
        assert!(ParsedQuery::parse("").is_none());
    }

    #[test]
    fn prefix_beats_scattered_and_exact_wins() {
        let s = store_from("u", &["Documents/Report.pdf", "Documents/Repair notes.txt", "x/rep.pdf", "x/preparation.docx"]);
        let hits = search(&s, "rep", 10, None);
        assert_eq!(names(&hits)[0], "rep.pdf", "{:?}", names(&hits));
        assert!(names(&hits).contains(&"preparation.docx"));
        assert!(hits.iter().position(|h| h.name == "Report.pdf") < hits.iter().position(|h| h.name == "preparation.docx"));
        let hits = search(&s, "report.pdf", 10, None);
        assert_eq!(names(&hits)[0], "Report.pdf");
        assert_eq!(hits[0].highlights, (0..10).collect::<Vec<u32>>());
        assert_eq!(hits[0].size, Some(100));
        assert!(hits[0].modified.is_some());
        assert_eq!(hits[0].parent_display, shown("u/Documents"));
    }

    #[test]
    fn extension_bonus_when_query_has_a_dot() {
        let s = store_from("u", &["notes.txt", "notes.md", "notes.pdf"]);
        assert_eq!(names(&search(&s, "notes.md", 10, None))[0], "notes.md");
        assert_eq!(names(&search(&s, "notes.pdf", 10, None))[0], "notes.pdf");
        assert_eq!(names(&search(&s, "n.txt", 10, None))[0], "notes.txt");
    }

    #[test]
    fn shallower_and_more_recent_rank_higher() {
        let mut s = Store::new(vec![abs("u")]);
        let d1 = s.upsert(ROOT_BIT, "a", &dir(), 1).0;
        let d2 = s.upsert(d1, "b", &dir(), 2).0;
        let d3 = s.upsert(d2, "c", &dir(), 3).0;
        s.upsert(d3, "todo.txt", &file(1, 1_600_000_000), 4);
        s.upsert(ROOT_BIT, "todo.txt", &file(1, 1_600_000_000), 1);
        let hits = search(&s, "todo", 10, None);
        assert_eq!(hits.len(), 2);
        assert_eq!(hits[0].path, abs("u/todo.txt"));

        let now = unix_secs(SystemTime::now());
        let mut s = store_from("u", &["old/plan.md", "new/plan.md"]);
        s.upsert_path(&abs("u/new/plan.md"), &file(1, now - 60)).then_some(()).unwrap();
        let hits = search(&s, "plan", 10, None);
        assert_eq!(hits[0].parent_display, shown("u/new"));
    }

    #[test]
    fn trailing_separator_prefers_directories() {
        // A file and a directory with the same name; the file is shallower.
        let s = store_from("u", &["src", "proj/src/"]);
        let hits = search(&s, "src", 10, None);
        assert!(!hits[0].is_dir, "shallower wins without bias");
        let hits = search(&s, "src/", 10, None);
        assert!(hits[0].is_dir, "trailing separator favours directories");
        assert_eq!(hits[0].size, None);
        assert_eq!(hits[0].path, abs("u/proj/src"));
    }

    #[test]
    fn multi_word_and_path_queries_match_ancestors() {
        let s = store_from(
            "u",
            &["proj/sauron/src/main.rs", "proj/other/src/main.rs", "docs/design.md", "design/docs.md", "Final Report.docx"],
        );
        let hits = search(&s, "proj sauron src", 10, None);
        assert_eq!(hits.len(), 1, "{:?}", names(&hits));
        assert_eq!(hits[0].path, abs("u/proj/sauron/src"));
        let hits = search(&s, "docs/design", 10, None);
        assert_eq!(hits[0].path, abs("u/docs/design.md"), "{:?}", names(&hits));
        assert_eq!(hits[0].highlights, vec![0, 1, 2, 3, 4, 5]);
        let hits = search(&s, "sauron main", 10, None);
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].path, abs("u/proj/sauron/src/main.rs"));
        // Both words in the name: primary pass, outranks the path pass.
        let hits = search(&s, "final report", 10, None);
        assert_eq!(names(&hits)[0], "Final Report.docx");
        assert!(hits[0].highlights.contains(&6));
    }

    #[test]
    fn unicode_names_get_char_indices() {
        let s = store_from("u", &["Übersicht Café.txt"]);
        let hits = search(&s, "cafe", 10, None);
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].highlights, vec![10, 11, 12, 13]);
    }

    /// Both encodings of an accent are the same letter to macOS, whether in the name or typed.
    #[test]
    #[cfg(target_os = "macos")]
    fn accents_match_in_both_encodings() {
        let composed = "R\u{e9}sum\u{e9} \u{dc}ber.pdf";
        let decomposed = "Re\u{301}sume\u{301} U\u{308}ber.pdf";
        let s = store_from("u", &[&format!("a/{composed}"), &format!("b/{decomposed}"), "a/Resume plain.pdf"]);
        for query in ["r\u{e9}sum\u{e9}", "re\u{301}sume\u{301}"] {
            let hits = search(&s, query, 10, None);
            assert_eq!(names(&hits), vec![composed, composed], "shown composed, and é only matches é");
            for h in &hits {
                assert_eq!(h.highlights, vec![0, 1, 2, 3, 4, 5], "char indices into the shown name");
            }
            let mut paths: Vec<_> = hits.iter().map(|h| h.path.clone()).collect();
            paths.sort();
            assert_eq!(paths, vec![abs("u/a").join(composed), abs("u/b").join(decomposed)], "exact names on disk");
        }
        assert_eq!(search(&s, "resume", 10, None).len(), 3, "a plain e matches all of them");
        let exact = search(&s, composed, 10, None);
        assert_eq!(exact.len(), 2);
        assert_eq!(exact[0].score, exact[1].score, "no form is second class");
        // Folder names too.
        let s = store_from("u", &["Cafe\u{301}/menu.txt"]);
        let hits = search(&s, "caf\u{e9} menu", 10, None);
        assert_eq!(hits[0].parent_display, "/u/Caf\u{e9}");
    }

    #[test]
    #[cfg(target_os = "macos")]
    fn packages_look_like_files() {
        let mut s = Store::new(vec![abs("u")]);
        let package = crate::meta::Meta { package: true, mtime: 1, ..Default::default() };
        s.upsert(ROOT_BIT, "Tool.app", &package, 1);
        let hits = search(&s, "tool", 10, None);
        assert_eq!((hits[0].is_dir, hits[0].size), (false, None));
    }

    #[test]
    fn home_is_shortened_to_tilde() {
        let home = abs("Users/Me");
        assert_eq!(display_parent(&abs("users/me/Documents/Work"), Some(&home)), if cfg!(windows) { r"~\Documents\Work" } else { "~/Documents/Work" });
        assert_eq!(display_parent(&home, Some(&home)), "~");
        assert_eq!(display_parent(&abs("Data"), Some(&home)), shown("Data"));
        assert_eq!(display_parent(&abs("Data"), None), shown("Data"));
    }

    #[test]
    fn limit_and_empty_cases() {
        let s = store_from("u", &["a1.txt", "a2.txt", "a3.txt"]);
        assert_eq!(search(&s, "a", 2, None).len(), 2);
        assert_eq!(search(&s, "a", 0, None).len(), 0);
        assert_eq!(search(&s, "   ", 5, None).len(), 0);
        assert_eq!(search(&s, "zzz", 5, None).len(), 0);
        assert_eq!(search(&Store::new(vec![abs("u")]), "a", 5, None).len(), 0);
    }

    /// Builds a realistic ~300k-entry synthetic tree.
    pub(crate) fn synthetic_store(n: usize) -> Store {
        let mut s = Store::new(vec![abs("Users/me")]);
        let words = ["report", "invoice", "photo", "notes", "main", "index", "config", "readme", "design", "budget",
            "summary", "draft", "final", "backup", "screenshot", "lib", "test", "utils", "model", "plan"];
        let exts = ["pdf", "txt", "rs", "md", "png", "jpg", "docx", "xlsx", "json", "toml"];
        let mut dirs = vec![ROOT_BIT];
        let mut i = 0usize;
        while s.live() < n {
            let parent = dirs[(i * 7919) % dirs.len()];
            let depth = if parent & ROOT_BIT != 0 { 1 } else { s.entry(parent).depth + 1 };
            if i.is_multiple_of(9) && depth < 9 {
                let name = format!("{}-{}", words[(i / 9) % words.len()], i % 97);
                dirs.push(s.upsert(parent, &name, &dir(), depth).0);
            } else {
                let name = format!("{}_{}.{}", words[i % words.len()], i, exts[(i / 3) % exts.len()]);
                s.upsert(parent, &name, &file((i as u64) * 1000, 1_700_000_000 + (i as u32 % 100_000)), depth);
            }
            i += 1;
        }
        s.shrink_to_fit();
        s
    }

    /// Run with: cargo test --release -- --ignored search_300k_entries_under_30ms
    #[test]
    #[ignore = "release-mode performance budget; run explicitly"]
    fn search_300k_entries_under_30ms() {
        let s = synthetic_store(300_000);
        assert!(s.live() >= 300_000);
        // Warm the rayon pool.
        search(&s, "warmup", 20, None);
        let queries = ["r", "rep", "report", "report.pdf", "inv 42", "design/notes", "final budget", "scr/", "Übersicht"];
        let mut worst = 0u128;
        let mut total = 0u128;
        for q in queries {
            let mut best = u128::MAX;
            for _ in 0..5 {
                let t = Instant::now();
                let hits = search(&s, q, 20, None);
                let us = t.elapsed().as_micros();
                best = best.min(us);
                assert!(hits.len() <= 20);
            }
            println!("{q:>14}: {:.2} ms", best as f64 / 1000.0);
            worst = worst.max(best);
            total += best;
        }
        println!("worst {:.2} ms, mean {:.2} ms, heap ~{} MB", worst as f64 / 1000.0,
            total as f64 / 1000.0 / queries.len() as f64, s.heap_bytes() / (1024 * 1024));
        assert!(worst < 30_000, "worst query took {worst} us");
    }
}
