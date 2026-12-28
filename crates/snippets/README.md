# sauron-snippets

Snippets for [Sauron](../../README.md): Raycast-compatible **dynamic placeholders**, a JSON
**snippet store** with fuzzy search and import/export, and a system-wide **keyword expander**
built on a low-level keyboard hook (Windows) or an event tap (macOS). Standalone crate (not a
workspace member); UI-agnostic; no async runtime; Windows 10 21H2+ / 11 and macOS 13+, per-user,
no admin. The API is the same on both systems.

```powershell
$env:Path = "$HOME\.cargo\bin;" + $env:Path
cargo test --manifest-path crates\snippets\Cargo.toml
cargo clippy --manifest-path crates\snippets\Cargo.toml --all-targets
cargo doc --manifest-path crates\snippets\Cargo.toml --no-deps
```

On a Mac the same commands work with `/`, and `scripts/check-windows.sh snippets` type-checks the
Windows side.

Tests never install hooks or taps, inject input, touch the clipboard or show UI. The three tests
that do are `#[ignore]`d; run one with `-- --ignored --nocapture` and follow the printed instructions
(`manual_expander_smoke`, `manual_clipboard_roundtrip`, `manual_paste_text`). On macOS the first and the
last need the Accessibility permission for the terminal they are started from.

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

let store = SnippetStore::open(data_dir)?;            // <dir>/snippets.json, created on demand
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
`disabled_apps` (Windows: 1Password, KeePass, KeePassXC, Bitwarden; macOS: 1Password, KeePassXC,
Bitwarden, Passwords, Keychain Access), `injection_delay_ms` (0), `key_delay_ms` (5),
`unicode_limit` (200), `clipboard_restore_delay_ms` (400). On macOS `disabled_apps` takes app names
as in `docs/MACOS.md` (`.app` and `.exe` don't matter) and bundle identifiers.

**Threading.** `spawn` starts `sauron-snippets-hook` (turns key presses into characters, feeds the
pure `Matcher`, and posts matches to a channel) and `sauron-snippets-inject` (renders the snippet
with a fresh `Context` from your provider, then sends Backspaces, the text as Unicode key events or
via the clipboard, the kept delimiter and Left × chars after `{cursor}`). The callbacks of the hook
thread never block or do I/O. `set_config` / `set_enabled` are lock-free for the hook (generation
counters). Keyword changes are picked up automatically via `SnippetStore::generation()`.

| | Windows | macOS |
|---|---|---|
| Listens with | `WH_KEYBOARD_LL` + `WH_MOUSE_LL` | two listen-only `CGEventTap`s in the login session (keys, clicks) |
| Holds keys back | never | never |
| Key → characters | `ToUnicodeEx`, foreground thread's layout, `wFlags = 4` | the text in the event (`CGEventKeyboardGetUnicodeString`): layout, ⌥, Caps Lock and dead keys are already in it |
| Resets the word | Ctrl / Alt / Win chords, arrows, clicks, another window, … | ⌃ / ⌘ chords, ⌥⌫, fn shortcuts, arrows, clicks, a character held down until it repeats, another app, … |
| Ignores | all injected input | input with Sauron's mark (`sauron_mac::keys::EVENT_MARK`) |
| Types with | `SendInput`, `KEYEVENTF_UNICODE` | `CGEvent`s that carry the text, 20 units each |
| Pastes with | Ctrl+V, CRLF, puts the previous *text* back | ⌘V, LF, puts back everything that was there, up to 64 MB, unless you copied something meanwhile |
| Permission | none | Accessibility |

**Why listen-only on macOS.** Nothing needs to be swallowed: in the after-delimiter modes the
delimiter reaches the app like any key and is deleted together with the keyword, which is what the
Windows hook does too. An active tap would make every keystroke on the Mac wait for Sauron's
answer, and can freeze the keyboard when the permission is revoked while it runs.

**Permission (macOS).** `spawn` never makes the system ask. Without Accessibility it returns
`ExpanderError::Permission(pane)`, whose text says where to allow it, and leaves nothing running.
To retry, poll and spawn again:

```rust
match Expander::spawn(config, store, provider) {
    Ok(expander) => self.expander = Some(expander),
    Err(e) if e.is_permission() => { /* show `e` as a hint, not as a failure */ }
    Err(e) => log::error!("{e}"),
}
// Every few seconds while there is no expander (no prompt, always true on Windows):
if self.expander.is_none() && expander::permission_granted() { /* spawn again */ }
```

If the permission is taken away later, the expander pauses, and resumes within five seconds of
getting it back.

**Skipped:** snippets containing `{argument}` (the UI should expand those), disabled apps, a
foreground change between match and injection; on Windows elevated foreground windows when Sauron is
not elevated (UIPI); on macOS everything while a password field is active (secure keyboard entry).
All recorded in `last_expansion()`; nothing typed is ever logged.

**Looking again (macOS).** Before pasting, the clipboard is saved, and the app that copied may take
seconds to hand it over. So the app in front and secure keyboard entry are checked again before every
step: after waiting for another expansion, before the text (between pieces of 100 characters when it is
typed), and before the kept delimiter and the arrows. If you have switched to another app by then, the
rest isn't typed there. The keyword may be gone from the first app in that case.

The pure state machine is public for tests and tooling: `Matcher::new(MatcherConfig)`,
`set_keywords`, `feed(Input) -> Option<Expansion { keyword, delete_chars, restore_delimiter }>`.

`expander::paste_text(&rendered, &InjectOptions)` reuses the injection path for "Paste to active
app" from the launcher (blocking; call on a worker after the Eye has hidden and focus returned). On
macOS it first waits up to half a second for the keys of the shortcut to come up, and without the
permission it returns an error before touching anything. It returns an error too ("the active window
changed") if another app comes to the front before the text is there.

**Files:** `expander/matcher.rs`, `tracker.rs` (settings, keywords and the app in front, between
keystrokes) and `delivery.rs` are shared; `win.rs` and `mac/` (`tap.rs`, `inject.rs`) talk to the system.

## Integration notes for the app

* **Startup:** `SnippetStore::open(%APPDATA%\Sauron)` (macOS: `~/Library/Application Support/Sauron`);
  keep one clone in the UI state, one in the expander. Spawn the expander when
  `config.snippets.expansion_enabled` and keep the handle in app state; `set_config` from the
  Settings panel; drop/stop on quit.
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
* **App Nap (macOS):** nothing to do. While the expander runs it holds an `NSProcessInfo` activity, so
  that macOS doesn't slow Sauron down when no window is open. The Mac can still go to sleep.
* **Clipboard history (macOS):** pasted text is marked as concealed and transient, what is put back
  as auto-generated (<https://nspasteboard.org>). The history should skip all three.

## Known limitations

* `Immediately` mode: a keyword that is a prefix of another fires first (`ab` before `abc`).
* Apps that process Ctrl+V / ⌘V slower than `clipboard_restore_delay_ms` may paste the restored
  clipboard instead.
* Apps that rewrite what is typed (autocorrection when the delimiter comes, smart dashes for `--`)
  change how much there is to delete, so a character too few or too many may go. `Immediately` mode
  is affected least.
* Games with raw/exclusive input, RDP sessions and VMs may ignore or reorder injected input.
* While an input method (Chinese, Japanese, …) composes, the keys are tracked, not the resulting text.
* Locale support is English-only beyond the `en-US` ordering and the 24-hour extension.

Windows:

* Dead-key compositions are tracked as the base character; Caps Lock is tracked by observing the
  key (toggles made while an elevated window had focus are missed); Num Lock is not modelled.
* Clipboard path restores text only; an image or file list on the clipboard is left alone (the
  pasted text then stays on the clipboard).
* UWP apps are seen as `ApplicationFrameHost.exe` by `disabled_apps`.

macOS:

* While any app keeps secure keyboard entry on, expansion is off everywhere. Password fields do this
  on purpose; Terminal has a menu item for it; some apps forget to turn it off again.
* Another window of the *same* app reached without a click or shortcut (a swipe between Spaces) doesn't
  reset the word.
* The keystrokes of other programs (on-screen keyboard, screen sharing, macro tools) count as typing,
  because macOS doesn't tell them apart reliably.
* A clipboard that can't be put back as it was is spared where possible: long single-line text is
  typed instead of pasted. Text with line breaks or tabs has to be pasted, and then
  * if the user has restricted clipboard access (macOS 15.4+), the pasted text stays on the clipboard;
  * of a clipboard with more than 64 MB (a large uncompressed picture), or one that takes longer than
    about 1.5 seconds to read, only what could be saved comes back. A warning is logged;
  * a password on the clipboard comes back, but its password manager may not recognise it any more, and
    not clear it after a while as it does otherwise.
* Universal Clipboard: a pasted snippet stays on this Mac, and so does a password (marked as concealed)
  when it is put back. Anything else that is put back is on offer to your other devices afterwards, even
  if the app that copied it had restricted it to this Mac: macOS has no way to see that.
* A character key held down until it repeats ends the word, because most text fields then show accents to
  choose from instead of repeating it. Keywords with a double letter need two presses.
