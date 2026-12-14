# sauron-snippets

Snippets for [Sauron](../../README.md): Raycast-compatible **dynamic placeholders**, a JSON
**snippet store** with fuzzy search and import/export, and a system-wide **keyword expander**
built on a low-level keyboard hook. Standalone crate (not a workspace member); UI-agnostic; no
async runtime; Windows 10 21H2+ / 11, per-user, no admin.

```powershell
$env:Path = "$HOME\.cargo\bin;" + $env:Path
cargo test --manifest-path crates\snippets\Cargo.toml
cargo clippy --manifest-path crates\snippets\Cargo.toml --all-targets
cargo doc --manifest-path crates\snippets\Cargo.toml --no-deps
```

Tests never install hooks, inject input, touch the clipboard or show UI. The three tests that do
are `#[ignore]`d; run one with `-- --ignored --nocapture` and follow the printed instructions
(`manual_expander_smoke`, `manual_clipboard_roundtrip`, `manual_paste_text`).

## Modules

### `placeholders` — the template engine

Shared by snippets, quicklinks and (later) AI commands.

```rust
use sauron_snippets::placeholders::{Context, Encoding, Template};

let t = Template::parse("Hi {argument name=\"who\" default=\"there\"}, it is {date format=\"EEEE\"}.{cursor}");
let specs = t.arguments();                 // Vec<ArgumentSpec { name, default, options }>
let req = t.requirements();                // what the context needs (clipboard depth, selection, …)
let ctx = Context::new()                   // local time now; Context::at(datetime) for tests
    .with_clipboard(["latest", "older"])   // index 0 = most recent
    .with_selection("selected text")
    .with_argument("who", "Paras")
    .with_snippet_lookup(|name| None)      // {snippet name="…"}
    .with_calculator(|expr| None)          // {calculator "…"}
    .with_encoding(Encoding::None);        // Encoding::Percent for quicklinks
let out = t.render(&ctx);                  // Rendered { text, cursor: Option<usize /* chars */> }
```

| Placeholder | Output |
|---|---|
| `{clipboard}`, `{clipboard offset=N}` | N-th most recent clipboard text (0 = latest); empty if none |
| `{selection}` | the selected text, if the caller captured it |
| `{cursor}` | nothing; sets `Rendered::cursor` (first occurrence wins) |
| `{date}` `{time}` `{datetime}` `{day}` | `1 Jun 2022`, `3:05 pm`, `1 Jun 2022 at 6:45 pm`, `Monday` |
| `{uuid}` | upper-case v4 UUID |
| `{argument}`, `{argument name="x" default="y" options="a, b"}` | user input; same name ⇒ same value; unnamed ones are positional (`argument1`, `argument2`, …) |
| `{snippet name="…"}` | another snippet, via the lookup callback; no nesting |
| `{calculator "expr"}` / `{calculator expression="…"}` | the callback's result; the expression is itself a template |
| `{browser-tab format="…" selector="…"}` | unresolved hook (renders empty unless `Context::browser_tab` is set) |

* **Offsets:** `offset="+2y +5M -3d +1h +30m"`; units `m h d M y` (case-sensitive), no space after
  the sign; month arithmetic clamps to the month end (31 Jan `+1M` → 28/29 Feb); larger units first.
* **Formats:** `format="yyyy-MM-dd'T'HH:mm:ssZ"`. LDML letters implemented: `G y Y u Q q M L w d D F
  E e c a h H K k m s S A Z O X x z v V`, quoted literals, `''`. English names only.
* **Locale:** `locale="…"` is accepted; `en-US*` switches to `Jun 1, 2022` / `3:05 PM`, a `-hc-h23`
  extension forces 24-hour time, other locales fall back to the Raycast defaults. `format` wins.
* **Modifiers**, pipe-chained, left to right: `uppercase`, `lowercase`, `trim`, `percent-encode`,
  `json-stringify` (includes the quotes, like Raycast), `raw`.
* **Default encoding:** with `Encoding::Percent` every placeholder *value* is percent-encoded unless
  the chain has `raw` (or already `percent-encode`). Literal text is never encoded.
* **Escapes:** `\{` is a literal brace (`placeholders::escape(text)` escapes plain text). Unknown or
  malformed placeholders stay literal, so JSON/CSS/code in a snippet survives untouched.

### `store` — persistence, search, import/export

```rust
use sauron_snippets::store::{SnippetDraft, SnippetStore};

let store = SnippetStore::open(data_dir)?;            // <dir>\snippets.json, created on demand
let s = store.create(SnippetDraft::new("Signature", "Best,\nParas").keyword(";sig").tags(["mail"]))?;
store.update(s.id, SnippetDraft::new("Signature", "Regards,\nParas"))?;
store.record_use(s.id);                               // use_count + last_used
let hits = store.search("sig", 10);                   // Vec<SearchHit { snippet, score }>
let s = store.by_keyword(";sig");                     // exact, case-sensitive
let report = store.import_raycast_json(json)?;        // ImportReport { imported, skipped_*, keywords_dropped, notes }
let report = store.import_espanso_yaml(yaml)?;        // basic trigger/replace; $|$ → {cursor}
let json = store.export_json();                       // [{"name","text","keyword"?}]
store.generation();                                   // bumps on every change
store.flush()?;                                       // normally saved ~300 ms after a change, and on drop
```

* `SnippetStore` is a cheap `Clone` (`Arc<RwLock>`); share it between the UI, the expander and the
  placeholder engine (`store.snippet_lookup()` gives a `{snippet}` resolver).
* `Snippet { id: u64, name, text, keyword: Option<String>, tags, created, updated, use_count, last_used }`.
* Keywords: no whitespace, quotes or backticks, ≤ 64 chars, unique case-sensitively
  (`validate_keyword`, `store.check_keyword(kw, except_id)` for live validation in a form).
* Search: nucleo fuzzy over name (×3), keyword (×3), tags (×2) and the first 1000 chars of the text;
  an exact keyword match ranks first; ties by use count, recency, name. Empty query = most used /
  most recent.
* Saves are atomic (`snippets.json.tmp` + rename) on a background thread. A corrupt file is moved to
  `snippets.corrupt-<unix time>.json` and the store starts empty.
* Import skips exact duplicates (same name and text); colliding or malformed keywords are dropped
  but the snippet is kept (listed in `ImportReport::keywords_dropped`).

### `expander` — keyword expansion in any app

```rust
use sauron_snippets::expander::{Expander, ExpanderConfig, ExpansionMode};

let config = ExpanderConfig { mode: ExpansionMode::AfterDelimiterKeep, ..ExpanderConfig::default() };
let expander = Expander::spawn(config, store.clone(), move || {
    Context::new().with_clipboard(clipboard_history.latest_texts(5))
})?;
expander.set_enabled(false);
expander.set_config(new_config);
let diag = expander.last_expansion();   // Option<LastExpansion { at, keyword, snippet_id, app, outcome }>
expander.stop();                        // also on drop
```

`ExpanderConfig` (serde, all fields defaulted): `enabled`, `mode` (`immediately` |
`after_delimiter_keep` | `after_delimiter_discard`), `expand_within_words` (false),
`disabled_apps` (1Password, KeePass, KeePassXC, Bitwarden), `injection_delay_ms` (0),
`key_delay_ms` (5), `unicode_limit` (200), `clipboard_restore_delay_ms` (400).

**Threading.** `spawn` starts `sauron-snippets-hook` (installs `WH_KEYBOARD_LL` + `WH_MOUSE_LL`,
runs a message loop; the callbacks translate keys with `ToUnicodeEx` using the foreground thread's
layout and `wFlags = 4`, feed the pure `Matcher`, and post matches to a channel) and
`sauron-snippets-inject` (renders the snippet with a fresh `Context` from your provider, then
`SendInput`s Backspaces, the text as `KEYEVENTF_UNICODE` events or via clipboard + Ctrl+V, the kept
delimiter and Left × chars after `{cursor}`). Hook callbacks never block or do I/O. `set_config` /
`set_enabled` are lock-free for the hook (generation counters). Keyword changes are picked up
automatically via `SnippetStore::generation()`.

**Skipped:** snippets containing `{argument}` (the UI should expand those), disabled apps, elevated
foreground windows when Sauron is not elevated (UIPI), a foreground change between match and
injection. All recorded in `last_expansion()`; nothing typed is ever logged.

The pure state machine is public for tests and tooling: `Matcher::new(MatcherConfig)`,
`set_keywords`, `feed(Input) -> Option<Expansion { keyword, delete_chars, restore_delimiter }>`.

`expander::paste_text(&rendered, &InjectOptions)` reuses the injection path for "Paste to active
app" from the launcher (blocking; call on a worker after the Eye has hidden and focus returned).

## Integration notes for the app

* **Startup:** `SnippetStore::open(%APPDATA%\Sauron)`; keep one clone in the UI state, one in the
  expander. Spawn the expander when `config.snippets.expansion_enabled` and keep the handle in app
  state; `set_config` from the Settings panel; drop/stop on quit.
* **Context provider:** build a `Context` with the clipboard crate's recent text entries (index 0 =
  latest). Leave `snippet_lookup` unset (the expander fills it from the store). `{clipboard}` falls
  back to the live clipboard if the history is empty.
* **Search Snippets UI:** `store.search(query, n)`; primary action = render with a `Context` (ask for
  `template.arguments()` first if non-empty) and `paste_text`, or copy the rendered text.
* **Quicklinks:** `Template::parse(link)`; `arguments()` drives the argument fields; render with
  `Context::new().with_encoding(Encoding::Percent).with_selection(selected).with_argument(...)`.
* **AI commands:** render prompts with `Encoding::None` and `with_selection`; `{browser-tab}` stays
  empty until a resolver is wired via `with_browser_tab`.
* **Settings UI:** `ExpanderConfig` is serde-friendly for `config.toml`; `last_expansion()` makes a
  good diagnostics row ("last: `;sig` → Signature in notepad.exe, Unicode, 42 chars, 61 ms").
* **Elevation:** a non-elevated Sauron cannot expand inside elevated apps (Windows does not deliver
  those keystrokes to its hook). An optional elevated helper is the Raycast answer (ROADMAP risks).

## Known limitations

* Dead-key compositions are tracked as the base character; Caps Lock is tracked by observing the
  key (toggles made while an elevated window had focus are missed); Num Lock is not modelled.
* `Immediately` mode: a keyword that is a prefix of another fires first (`ab` before `abc`).
* Clipboard path restores text only; an image or file list on the clipboard is left alone (the
  pasted text then stays on the clipboard). Apps that process Ctrl+V slower than
  `clipboard_restore_delay_ms` may paste the restored text instead.
* Games with raw/exclusive input, RDP sessions and VMs may ignore or reorder injected input.
* UWP apps are seen as `ApplicationFrameHost.exe` by `disabled_apps`.
* Locale support is English-only beyond the `en-US` ordering and the 24-hour extension.
