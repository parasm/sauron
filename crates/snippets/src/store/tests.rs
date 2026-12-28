use super::*;

fn store() -> SnippetStore {
    SnippetStore::in_memory()
}

fn temp_dir(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "sauron-snippets-test-{tag}-{}-{}",
        std::process::id(),
        std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()
    ));
    let _ = fs::remove_dir_all(&dir);
    dir
}

// --------------------------------------------------------------------------------------- CRUD

#[test]
fn create_get_update_delete() {
    let s = store();
    assert!(s.is_empty());
    let gen0 = s.generation();
    let a =
        s.create(SnippetDraft::new("Sig", "Best,\nParas").keyword(";sig").tags(["mail", " mail ", "", "x"])).unwrap();
    assert_eq!(a.id, 1);
    assert_eq!(a.keyword.as_deref(), Some(";sig"));
    assert_eq!(a.tags, ["mail", "x"]);
    assert_eq!(a.use_count, 0);
    assert!(a.last_used.is_none());
    assert_eq!(a.created, a.updated);
    assert!(s.generation() > gen0);
    assert_eq!(s.len(), 1);
    assert_eq!(s.get(1), Some(a.clone()));
    assert_eq!(s.get(2), None);

    let b = s.create(SnippetDraft::new("Addr", "1 Main St")).unwrap();
    assert_eq!(b.id, 2);
    assert_eq!(s.all().iter().map(|x| x.id).collect::<Vec<_>>(), [1, 2]);

    let updated = s.update(1, SnippetDraft::new("  Signature ", "Regards").keyword("")).unwrap();
    assert_eq!(updated.name, "Signature");
    assert_eq!(updated.text, "Regards");
    assert_eq!(updated.keyword, None);
    assert_eq!(updated.created, a.created);
    assert!(updated.updated >= a.updated);
    assert_eq!(s.get(1).unwrap().name, "Signature");

    assert!(matches!(s.update(99, SnippetDraft::new("x", "y")), Err(StoreError::NotFound(99))));
    assert_eq!(s.delete(2).unwrap().name, "Addr");
    assert!(matches!(s.delete(2), Err(StoreError::NotFound(2))));
    assert_eq!(s.len(), 1);

    // Ids are never reused.
    let c = s.create(SnippetDraft::new("C", "c")).unwrap();
    assert_eq!(c.id, 3);
}

#[test]
fn empty_name_or_text_rejected() {
    let s = store();
    assert!(matches!(s.create(SnippetDraft::new("  ", "x")), Err(StoreError::EmptyName)));
    assert!(matches!(s.create(SnippetDraft::new("n", "")), Err(StoreError::EmptyText)));
    let a = s.create(SnippetDraft::new("n", "x")).unwrap();
    assert!(matches!(s.update(a.id, SnippetDraft::new("", "x")), Err(StoreError::EmptyName)));
    assert_eq!(s.get(a.id).unwrap().name, "n");
}

#[test]
fn text_is_kept_verbatim() {
    let s = store();
    let a = s.create(SnippetDraft::new("n", "  spaced \n\n{cursor}\t")).unwrap();
    assert_eq!(a.text, "  spaced \n\n{cursor}\t");
}

#[test]
fn record_use() {
    let s = store();
    let a = s.create(SnippetDraft::new("n", "x")).unwrap();
    let g = s.generation();
    assert!(s.record_use(a.id));
    assert!(s.record_use(a.id));
    assert!(!s.record_use(42));
    let a = s.get(a.id).unwrap();
    assert_eq!(a.use_count, 2);
    assert!(a.last_used.is_some());
    assert_eq!(s.generation(), g + 2);
}

#[test]
fn clones_share_state() {
    let s = store();
    let s2 = s.clone();
    s.create(SnippetDraft::new("n", "x")).unwrap();
    assert_eq!(s2.len(), 1);
    assert_eq!(s2.generation(), s.generation());
}

// ----------------------------------------------------------------------------------- keywords

#[test]
fn keyword_validation() {
    assert_eq!(validate_keyword(";sig"), Ok(()));
    assert_eq!(validate_keyword("!email"), Ok(()));
    assert_eq!(validate_keyword("/sig"), Ok(()));
    assert_eq!(validate_keyword("$price"), Ok(()));
    assert_eq!(validate_keyword("日本"), Ok(()));
    assert_eq!(validate_keyword(""), Err(InvalidKeyword::Empty));
    assert_eq!(validate_keyword("a b"), Err(InvalidKeyword::Whitespace));
    assert_eq!(validate_keyword("a\tb"), Err(InvalidKeyword::Whitespace));
    assert_eq!(validate_keyword("a\nb"), Err(InvalidKeyword::Whitespace));
    assert_eq!(validate_keyword("a\u{a0}b"), Err(InvalidKeyword::Whitespace));
    assert_eq!(validate_keyword("a\"b"), Err(InvalidKeyword::Quote));
    assert_eq!(validate_keyword("a'b"), Err(InvalidKeyword::Quote));
    assert_eq!(validate_keyword("a\u{201c}b"), Err(InvalidKeyword::Quote));
    assert_eq!(validate_keyword("a`b"), Err(InvalidKeyword::Backtick));
    assert_eq!(validate_keyword(&"x".repeat(MAX_KEYWORD_CHARS)), Ok(()));
    assert_eq!(validate_keyword(&"x".repeat(MAX_KEYWORD_CHARS + 1)), Err(InvalidKeyword::TooLong));
}

#[test]
fn keyword_rules_enforced_by_store() {
    let s = store();
    assert!(matches!(
        s.create(SnippetDraft::new("n", "x").keyword("has space")),
        Err(StoreError::InvalidKeyword(InvalidKeyword::Whitespace))
    ));
    assert!(matches!(
        s.create(SnippetDraft::new("n", "x").keyword("q\"")),
        Err(StoreError::InvalidKeyword(InvalidKeyword::Quote))
    ));
    assert!(s.is_empty());
    // Keyword is trimmed; whitespace-only means none.
    let a = s.create(SnippetDraft::new("n", "x").keyword("  ;a  ")).unwrap();
    assert_eq!(a.keyword.as_deref(), Some(";a"));
    let b = s.create(SnippetDraft::new("m", "y").keyword("   ")).unwrap();
    assert_eq!(b.keyword, None);
}

#[test]
fn keywords_are_unique_case_sensitively() {
    let s = store();
    let a = s.create(SnippetDraft::new("a", "x").keyword(";sig")).unwrap();
    match s.create(SnippetDraft::new("b", "y").keyword(";sig")) {
        Err(StoreError::KeywordTaken { keyword, by }) => {
            assert_eq!(keyword, ";sig");
            assert_eq!(by, a.id);
        }
        other => panic!("{other:?}"),
    }
    // Different case is a different keyword.
    let b = s.create(SnippetDraft::new("b", "y").keyword(";SIG")).unwrap();
    assert_eq!(b.keyword.as_deref(), Some(";SIG"));
    // Updating to a taken keyword fails, keeping your own is fine.
    assert!(matches!(
        s.update(b.id, SnippetDraft::new("b", "y").keyword(";sig")),
        Err(StoreError::KeywordTaken { .. })
    ));
    assert!(s.update(b.id, SnippetDraft::new("b2", "y").keyword(";SIG")).is_ok());
    assert!(s.check_keyword(";sig", None).is_err());
    assert!(s.check_keyword(";sig", Some(a.id)).is_ok());
    assert!(s.check_keyword(";new", None).is_ok());
    assert!(matches!(s.check_keyword("bad kw", None), Err(StoreError::InvalidKeyword(_))));
    // Deleting frees the keyword.
    s.delete(a.id).unwrap();
    assert!(s.create(SnippetDraft::new("c", "z").keyword(";sig")).is_ok());
}

#[test]
fn lookups() {
    let s = store();
    let a = s.create(SnippetDraft::new("Email", "me@x.com").keyword("!email")).unwrap();
    s.create(SnippetDraft::new("Other", "o")).unwrap();
    assert_eq!(s.by_keyword("!email").map(|x| x.id), Some(a.id));
    assert_eq!(s.by_keyword("!EMAIL"), None);
    assert_eq!(s.by_keyword(""), None);
    assert_eq!(s.by_name("Email").map(|x| x.id), Some(a.id));
    assert_eq!(s.by_name("email").map(|x| x.id), Some(a.id));
    assert_eq!(s.by_name("nope"), None);
    assert_eq!(s.keywords(), [("!email".to_owned(), a.id)]);
    let lookup = s.snippet_lookup();
    assert_eq!(lookup("Email").as_deref(), Some("me@x.com"));
    assert_eq!(lookup("zzz"), None);
}

#[test]
fn by_name_prefers_exact_match() {
    let s = store();
    let lower = s.create(SnippetDraft::new("sig", "lower")).unwrap();
    let upper = s.create(SnippetDraft::new("SIG", "upper")).unwrap();
    assert_eq!(s.by_name("SIG").map(|x| x.id), Some(upper.id));
    assert_eq!(s.by_name("sig").map(|x| x.id), Some(lower.id));
    assert_eq!(s.by_name("Sig").map(|x| x.id), Some(lower.id));
}

// ------------------------------------------------------------------------------------- search

fn names(hits: &[SearchHit]) -> Vec<&str> {
    hits.iter().map(|h| h.snippet.name.as_str()).collect()
}

/// Lets the clock move on, for tests about what came last. macOS only counts microseconds, and a
/// snippet takes less than that to create.
fn tick() {
    let before = Utc::now();
    while Utc::now() <= before {
        std::hint::spin_loop();
    }
}

#[test]
fn search_empty_query_orders_by_usage_then_recency() {
    let s = store();
    let a = s.create(SnippetDraft::new("A", "a")).unwrap();
    let b = s.create(SnippetDraft::new("B", "b")).unwrap();
    let c = s.create(SnippetDraft::new("C", "c")).unwrap();
    s.record_use(b.id);
    s.record_use(b.id);
    s.record_use(c.id);
    tick();
    let hits = s.search("", 10);
    assert_eq!(names(&hits), ["B", "C", "A"]);
    assert!(hits.iter().all(|h| h.score == 0));
    assert_eq!(s.search("   ", 2).len(), 2);
    assert_eq!(s.search("", 0).len(), 0);
    // Same usage: most recently used first, then most recently updated, then name.
    s.record_use(a.id);
    let hits = s.search("", 10);
    assert_eq!(hits[0].snippet.name, "B");
    assert_eq!(hits[1].snippet.name, "A");
}

#[test]
fn search_matches_name_keyword_tags_and_text() {
    let s = store();
    s.create(SnippetDraft::new("Email signature", "Best regards,\nParas").keyword(";sig").tags(["work"])).unwrap();
    s.create(SnippetDraft::new("Home address", "221B Baker Street").keyword(";addr")).unwrap();
    s.create(SnippetDraft::new("Lorem", "lorem ipsum dolor sit amet").tags(["filler", "latin"])).unwrap();

    assert_eq!(names(&s.search("email", 10)), ["Email signature"]);
    assert_eq!(names(&s.search(";addr", 10)), ["Home address"]);
    assert_eq!(names(&s.search("baker", 10)), ["Home address"]);
    assert_eq!(names(&s.search("latin", 10)), ["Lorem"]);
    assert_eq!(names(&s.search("emsig", 10)), ["Email signature"]);
    assert_eq!(names(&s.search("zzzz", 10)), Vec::<&str>::new());
    assert!(s.search("e", 10).iter().all(|h| h.score > 0));
    assert_eq!(s.search("e", 1).len(), 1);
}

#[test]
fn search_ranks_exact_keyword_first_and_prefers_names() {
    let s = store();
    s.create(SnippetDraft::new("Mentions sig in text", "the sig is here")).unwrap();
    tick();
    s.create(SnippetDraft::new("Signature", "Best")).unwrap();
    let kw = s.create(SnippetDraft::new("Zzz", "zzz").keyword("sig")).unwrap();
    let hits = s.search("sig", 10);
    assert_eq!(hits[0].snippet.id, kw.id);
    assert_eq!(hits[1].snippet.name, "Signature");
    assert_eq!(hits[2].snippet.name, "Mentions sig in text");
}

#[test]
fn search_usage_breaks_ties() {
    let s = store();
    let a = s.create(SnippetDraft::new("Note one", "x")).unwrap();
    tick();
    let b = s.create(SnippetDraft::new("Note two", "y")).unwrap();
    // Equal score and usage: the most recently updated snippet comes first.
    assert_eq!(names(&s.search("note", 10)), ["Note two", "Note one"]);
    s.record_use(a.id);
    assert_eq!(names(&s.search("note", 10)), ["Note one", "Note two"]);
    s.record_use(b.id);
    s.record_use(b.id);
    assert_eq!(names(&s.search("note", 10)), ["Note two", "Note one"]);
}

#[test]
fn search_only_scans_the_start_of_long_text() {
    let s = store();
    let mut text = "x".repeat(SEARCH_TEXT_CHARS);
    text.push_str(" needle");
    s.create(SnippetDraft::new("Long", text)).unwrap();
    assert!(s.search("needle", 10).is_empty());
    // Multi-byte characters near the cut must not panic.
    let mut text = "é".repeat(SEARCH_TEXT_CHARS - 1);
    text.push_str("日本語 tail");
    s.create(SnippetDraft::new("Wide", text)).unwrap();
    let _ = s.search("tail", 10);
}

// ------------------------------------------------------------------------------------- import

#[test]
fn import_raycast_json() {
    let s = store();
    s.create(SnippetDraft::new("Existing", "dup text").keyword(";taken")).unwrap();
    let json = r#"[
        {"name": "Existing", "text": "dup text", "keyword": ";dup"},
        {"name": "Existing", "text": "different text"},
        {"name": "Collides", "text": "c", "keyword": ";taken"},
        {"name": "Bad kw", "text": "b", "keyword": "has space"},
        {"name": "Fine", "text": "f", "keyword": ";fine"},
        {"name": "No text", "text": ""},
        {"name": "Missing text"},
        {"text": "No name here\nsecond line"},
        {"name": "Same kw twice", "text": "1", "keyword": ";twice"},
        {"name": "Same kw twice 2", "text": "2", "keyword": ";twice"}
    ]"#;
    let report = s.import_raycast_json(json).unwrap();
    assert_eq!(report.imported, 7);
    assert_eq!(report.skipped_duplicates, 1);
    assert_eq!(report.skipped_invalid, 2);
    let dropped: Vec<(&str, &str)> =
        report.keywords_dropped.iter().map(|d| (d.name.as_str(), d.keyword.as_str())).collect();
    assert_eq!(dropped, [("Collides", ";taken"), ("Bad kw", "has space"), ("Same kw twice 2", ";twice")]);
    assert_eq!(s.len(), 8);
    assert_eq!(s.by_keyword(";taken").unwrap().name, "Existing");
    assert_eq!(s.by_keyword(";fine").unwrap().name, "Fine");
    assert_eq!(s.by_keyword(";twice").unwrap().name, "Same kw twice");
    assert_eq!(s.by_name("Collides").unwrap().keyword, None);
    assert_eq!(s.by_name("No name here").unwrap().text, "No name here\nsecond line");
    assert_eq!(s.all().iter().filter(|x| x.name == "Existing").count(), 2);
    // Importing again skips everything as duplicates.
    let again = s.import_raycast_json(json).unwrap();
    assert_eq!(again.imported, 0);
    // The 7 just imported plus the pre-existing "Existing"/"dup text".
    assert_eq!(again.skipped_duplicates, 8);
}

#[test]
fn import_raycast_json_variants_and_errors() {
    let s = store();
    assert_eq!(s.import_raycast_json("\u{feff}[]").unwrap(), ImportReport::default());
    let wrapped = r#"{"snippets": [{"name": "A", "text": "a"}]}"#;
    assert_eq!(s.import_raycast_json(wrapped).unwrap().imported, 1);
    assert!(matches!(s.import_raycast_json("not json"), Err(StoreError::Parse(_))));
    assert!(matches!(s.import_raycast_json(r#"{"foo": 1}"#), Err(StoreError::Parse(_))));
    assert_eq!(s.len(), 1);
    let g = s.generation();
    assert_eq!(s.import_raycast_json("[]").unwrap().imported, 0);
    assert_eq!(s.generation(), g, "no change, no generation bump");
}

#[test]
fn import_derives_long_names() {
    let s = store();
    let long = "a".repeat(60);
    s.import_raycast_json(&format!(r#"[{{"text": "\n\n  {long}"}}]"#)).unwrap();
    let name = &s.all()[0].name;
    assert_eq!(name.chars().count(), 41);
    assert!(name.ends_with('…'));
    s.import_raycast_json(r#"[{"text": "   \n  "}]"#).unwrap();
    assert_eq!(s.all()[1].name, "Untitled");
}

#[test]
fn import_espanso_yaml() {
    let s = store();
    s.create(SnippetDraft::new("x", "x").keyword(":taken")).unwrap();
    let yaml = r#"
matches:
  - trigger: ":sig"
    label: Signature
    replace: |
      Best,
      Paras $|$ {literal}
  - triggers: [":a", ":b"]
    replace: "two triggers"
  - trigger: ":date"
    replace: "Today is {{mydate}}"
    vars:
      - name: mydate
        type: date
  - trigger: ":taken"
    replace: collides
  - trigger: ":img"
    image_path: "$CONFIG/x.png"
  - trigger: ":noreplace"
"#;
    let report = s.import_espanso_yaml(yaml).unwrap();
    assert_eq!(report.imported, 4);
    assert_eq!(report.skipped_invalid, 2);
    assert_eq!(report.keywords_dropped.len(), 1);
    assert_eq!(report.keywords_dropped[0].keyword, ":taken");
    assert!(report.notes.iter().any(|n| n.contains("first trigger")));
    assert!(report.notes.iter().any(|n| n.contains("variables")));
    assert!(report.notes.iter().any(|n| n.contains("images")));
    let sig = s.by_keyword(":sig").unwrap();
    assert_eq!(sig.name, "Signature");
    assert_eq!(sig.text, "Best,\nParas {cursor} \\{literal}\n");
    let ab = s.by_keyword(":a").unwrap();
    assert_eq!(ab.name, ":a");
    assert_eq!(ab.text, "two triggers");
    assert!(s.by_keyword(":b").is_none());
    assert_eq!(s.by_keyword(":date").unwrap().text, "Today is \\{\\{mydate}}");
    assert!(matches!(s.import_espanso_yaml("nothing: here"), Err(StoreError::Parse(_))));
}

// ------------------------------------------------------------------------------------- export

#[test]
fn export_json_round_trips() {
    let s = store();
    s.create(SnippetDraft::new("A", "a \"quoted\"\nline").keyword(";a").tags(["t"])).unwrap();
    s.create(SnippetDraft::new("B", "b")).unwrap();
    let json = s.export_json();
    let parsed: serde_json::Value = serde_json::from_str(&json).unwrap();
    assert_eq!(parsed[0]["name"], "A");
    assert_eq!(parsed[0]["text"], "a \"quoted\"\nline");
    assert_eq!(parsed[0]["keyword"], ";a");
    assert!(parsed[0].get("tags").is_none());
    assert!(parsed[1].get("keyword").is_none());
    let other = store();
    let report = other.import_raycast_json(&json).unwrap();
    assert_eq!(report.imported, 2);
    assert_eq!(other.by_keyword(";a").unwrap().text, "a \"quoted\"\nline");
    assert_eq!(store().export_json(), "[]");
}

// -------------------------------------------------------------------------------- persistence

#[test]
fn open_creates_dir_and_persists_across_reopen() {
    let dir = temp_dir("persist");
    let path = dir.join(FILE_NAME);
    {
        let s = SnippetStore::open(&dir).unwrap();
        assert!(dir.is_dir());
        assert!(s.is_empty());
        assert_eq!(s.path(), Some(path.as_path()));
        let a = s.create(SnippetDraft::new("A", "a").keyword(";a").tags(["t"])).unwrap();
        s.record_use(a.id);
        s.create(SnippetDraft::new("B", "b")).unwrap();
        s.delete(2).unwrap();
        s.flush().unwrap();
        assert!(path.is_file());
        assert!(!dir.join("snippets.json.tmp").exists());
    }
    let s = SnippetStore::open(&dir).unwrap();
    assert_eq!(s.len(), 1);
    let a = s.get(1).unwrap();
    assert_eq!(a.name, "A");
    assert_eq!(a.keyword.as_deref(), Some(";a"));
    assert_eq!(a.tags, ["t"]);
    assert_eq!(a.use_count, 1);
    assert!(a.last_used.is_some());
    // next_id survives, so deleted ids are not reused.
    let c = s.create(SnippetDraft::new("C", "c")).unwrap();
    assert_eq!(c.id, 3);
    drop(s);
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn drop_saves_pending_changes() {
    let dir = temp_dir("drop");
    {
        let s = SnippetStore::open(&dir).unwrap();
        s.create(SnippetDraft::new("A", "a")).unwrap();
        // No flush: the last handle saves on drop.
    }
    let s = SnippetStore::open(&dir).unwrap();
    assert_eq!(s.len(), 1);
    drop(s);
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn background_save_happens_without_flush() {
    let dir = temp_dir("bg");
    let s = SnippetStore::open(&dir).unwrap();
    s.create(SnippetDraft::new("A", "a")).unwrap();
    let path = dir.join(FILE_NAME);
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    while !path.exists() && std::time::Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(path.exists(), "background save did not happen");
    drop(s);
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn flush_is_a_no_op_when_nothing_changed() {
    let dir = temp_dir("noop");
    let s = SnippetStore::open(&dir).unwrap();
    s.flush().unwrap();
    assert!(!dir.join(FILE_NAME).exists(), "nothing to save, no file written");
    s.create(SnippetDraft::new("A", "a")).unwrap();
    s.flush().unwrap();
    let first = fs::metadata(dir.join(FILE_NAME)).unwrap().modified().unwrap();
    std::thread::sleep(Duration::from_millis(30));
    s.flush().unwrap();
    assert_eq!(fs::metadata(dir.join(FILE_NAME)).unwrap().modified().unwrap(), first);
    drop(s);
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn corrupt_file_is_moved_aside() {
    let dir = temp_dir("corrupt");
    fs::create_dir_all(&dir).unwrap();
    fs::write(dir.join(FILE_NAME), b"{ not json").unwrap();
    let s = SnippetStore::open(&dir).unwrap();
    assert!(s.is_empty());
    let backups: Vec<_> = fs::read_dir(&dir)
        .unwrap()
        .filter_map(|e| e.ok())
        .filter(|e| e.file_name().to_string_lossy().starts_with("snippets.corrupt-"))
        .collect();
    assert_eq!(backups.len(), 1);
    assert_eq!(fs::read(backups[0].path()).unwrap(), b"{ not json");
    s.create(SnippetDraft::new("A", "a")).unwrap();
    s.flush().unwrap();
    drop(s);
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn loading_repairs_duplicate_ids_and_keywords() {
    let dir = temp_dir("repair");
    fs::create_dir_all(&dir).unwrap();
    let now = Utc::now();
    let mk = |id: u64, kw: &str| Snippet {
        id,
        name: format!("n{id}"),
        text: "t".into(),
        keyword: Some(kw.into()),
        tags: vec![],
        created: now,
        updated: now,
        use_count: 0,
        last_used: None,
    };
    let data = FileData { version: FILE_VERSION, next_id: 1, snippets: vec![mk(7, ";a"), mk(7, ";a"), mk(0, ";b")] };
    fs::write(dir.join(FILE_NAME), serde_json::to_vec(&data).unwrap()).unwrap();
    let s = SnippetStore::open(&dir).unwrap();
    let all = s.all();
    let ids: std::collections::HashSet<u64> = all.iter().map(|x| x.id).collect();
    assert_eq!(ids.len(), 3);
    assert!(!ids.contains(&0));
    assert_eq!(all.iter().filter(|x| x.keyword.as_deref() == Some(";a")).count(), 1);
    assert_eq!(all.iter().filter(|x| x.keyword.as_deref() == Some(";b")).count(), 1);
    let next = s.create(SnippetDraft::new("new", "x")).unwrap();
    assert!(!ids.contains(&next.id));
    drop(s);
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn file_format_is_stable_json() {
    let dir = temp_dir("format");
    let s = SnippetStore::open(&dir).unwrap();
    s.create(SnippetDraft::new("A", "a")).unwrap();
    s.flush().unwrap();
    let v: serde_json::Value = serde_json::from_slice(&fs::read(dir.join(FILE_NAME)).unwrap()).unwrap();
    assert_eq!(v["version"], FILE_VERSION);
    assert_eq!(v["next_id"], 2);
    assert_eq!(v["snippets"][0]["name"], "A");
    assert!(v["snippets"][0].get("keyword").is_none());
    assert!(v["snippets"][0].get("tags").is_none());
    assert_eq!(v["snippets"][0]["use_count"], 0);
    drop(s);
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn snippet_serde_defaults_for_missing_fields() {
    let json =
        r#"{"id": 1, "name": "n", "text": "t", "created": "2024-01-01T00:00:00Z", "updated": "2024-01-01T00:00:00Z"}"#;
    let s: Snippet = serde_json::from_str(json).unwrap();
    assert_eq!(s.keyword, None);
    assert!(s.tags.is_empty());
    assert_eq!(s.use_count, 0);
    assert_eq!(s.last_used, None);
}

#[test]
fn debug_output_has_no_contents() {
    let s = store();
    s.create(SnippetDraft::new("secret name", "secret text")).unwrap();
    let dbg = format!("{s:?}");
    assert!(!dbg.contains("secret"));
    assert!(dbg.contains("snippets: 1"));
}

#[test]
fn error_display() {
    assert_eq!(StoreError::EmptyName.to_string(), "snippet name is empty");
    assert_eq!(
        StoreError::KeywordTaken { keyword: ";x".into(), by: 3 }.to_string(),
        "keyword \";x\" is already used by another snippet"
    );
    assert_eq!(StoreError::InvalidKeyword(InvalidKeyword::Backtick).to_string(), "keyword must not contain backticks");
    assert_eq!(StoreError::NotFound(5).to_string(), "no snippet with id 5");
}
