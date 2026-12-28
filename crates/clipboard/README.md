# sauron-clipboard

Raycast-style clipboard history for Sauron: records text (classified as text / link / e-mail /
colour, with HTML and RTF kept for paste-with-formatting), images (stored as PNG, 256 px
thumbnail) and file lists; everything encrypted at rest (DPAPI on Windows, AES-256-GCM with a key in
the Keychain on macOS); fuzzy search; pin, rename, delete, retention; copy-back and paste into the
previously focused window.

Standalone crate (not a workspace member). UI-agnostic: images come back as straight RGBA
`(width, height, Vec<u8>)`. Windows 10 21H2+ / 11 and macOS 13+, per-user, no admin.

```powershell
$env:Path = "$HOME\.cargo\bin;" + $env:Path
cargo test --manifest-path crates/clipboard/Cargo.toml
# real-clipboard tests (save/restore your clipboard text; opt-in):
cargo test --manifest-path crates/clipboard/Cargo.toml -- --ignored --test-threads=1
```

On macOS the same commands work without the first line. The ordinary tests there use private
pasteboards, a key in memory and made-up apps; they touch neither the clipboard nor the Keychain and
press no keys.

| Where | What |
|---|---|
| `src/*.rs` | shared: classification, building entries, de-duplication, retention, search, files, the `ClipboardHistory` handle |
| `src/win/` | Win32 clipboard, monitor window, `SendInput`, DPAPI |
| `src/mac/` | `board.rs` pasteboard, `monitor.rs` polling, `paste.rs` ⌘V, `vault.rs` encryption and key; system calls go through `crates/mac` |

## API

```rust
pub struct ClipboardHistory;            // Clone + Send + Sync; threads stop when the last clone drops

impl ClipboardHistory {
    pub fn spawn(config: ClipboardConfig) -> Result<ClipboardHistory>;

    // Queries (short in-memory lock, copies out)
    pub fn entries(&self) -> Vec<ClipEntry>;                                            // newest first
    pub fn search(&self, query: &str, kind: Option<ClipKind>, limit: usize) -> Vec<ClipEntry>; // "" = newest, 0 = no limit
    pub fn get(&self, id: u64) -> Option<ClipEntry>;
    pub fn full_text(&self, id: u64) -> Option<String>;            // reads the encrypted payload for long texts
    pub fn image_rgba(&self, id: u64) -> Result<(u32, u32, Vec<u8>)>;      // decrypt + PNG decode (tens of ms)
    pub fn thumbnail_rgba(&self, id: u64) -> Option<(u32, u32, Vec<u8>)>;  // <= 256 px, cached in memory
    pub fn generation(&self) -> u64;                                 // bumps on every change
    pub fn notice(&self) -> Option<String>;                          // why it doesn't record or save (macOS), to show as is

    // Mutations (in-memory; persistence happens on the store thread)
    pub fn pin(&self, id: u64, pinned: bool) -> Result<()>;
    pub fn rename(&self, id: u64, title: Option<String>) -> Result<()>;
    pub fn delete(&self, id: u64) -> Result<()>;
    pub fn delete_recent(&self, window: Duration) -> usize;         // unpinned entries copied in the last `window`
    pub fn clear(&self, keep_pinned: bool);
    pub fn set_config(&self, config: ClipboardConfig);              // data_dir is fixed at spawn
    pub fn config(&self) -> ClipboardConfig;
    pub fn pause(&self, paused: bool);
    pub fn is_paused(&self) -> bool;

    // Output
    pub fn copy(&self, id: u64) -> Result<()>;                       // original formats; entry becomes newest
    pub fn paste(&self, id: u64, options: PasteOptions) -> Result<()>; // copy + focus target + Ctrl+V / ⌘V (worker thread)

    // Demos and screenshots: no monitor; on macOS also no files, no Keychain and no clipboard at all
    pub fn spawn_detached(config: ClipboardConfig) -> Result<ClipboardHistory>;
    pub fn add_text(&self, text: &str, source_app: Option<&str>);
}

// Utilities for other features (snippets…)
pub fn copy_text(text: &str, exclude_from_history: bool) -> Result<()>;
pub fn read_text() -> Option<String>;
pub fn ignore_change(change_count: i64);                            // macOS only: don't record this pasteboard change
pub fn parse_color(s: &str) -> Option<[u8; 4]>;                     // #rgb/#rrggbb[aa], rgb()/rgba(), hsl()/hsla()

pub struct ClipboardConfig {
    pub data_dir: PathBuf,
    pub max_age: Option<Duration>,     // default 90 days; None = forever; pinned never expire
    pub max_entries: usize,            // default 1000; oldest unpinned evicted first
    pub excluded_apps: Vec<String>,    // default: DEFAULT_EXCLUDED_APPS, the usual password managers
    pub max_text_bytes: usize,         // default 2 MiB; longer text is truncated and flagged
}
impl ClipboardConfig { pub fn new(data_dir: impl Into<PathBuf>) -> Self; }

pub struct PasteOptions { pub plain_text: bool, pub target_window: Option<isize /* HWND, or a sauron_mac window handle */> }

pub struct ClipEntry {
    pub id: u64, pub kind: ClipKind, pub title: Option<String>, pub preview: String /* <= 200 chars, one line */,
    pub text: Option<String> /* first 4096 chars */, pub files: Vec<PathBuf>, pub image: Option<ImageMeta>,
    pub source_app: Option<String> /* "chrome.exe"; "Google Chrome" on macOS */, pub copied_at: SystemTime, pub pinned: bool,
    pub char_count: usize, pub truncated: bool,
}
pub enum ClipKind { Text, Link, Email, Color, Image, Files }
pub struct ImageMeta { pub width: u32, pub height: u32 }
pub enum Error { NotFound(u64), ClipboardBusy, InvalidWindow, Io(_), Corrupt(_), Image(_), Thread(_),
    /* Windows */ Windows(_),
    /* macOS   */ PasteNotAllowed, TargetNotInFront, Detached, Mac(sauron_mac::Error) }
```

## Threading model

`spawn` starts two threads owned by the handle:

- **`sauron-clipboard-monitor`** – on Windows, a message-only window registered with
  `AddClipboardFormatListener`. `WM_CLIPBOARDUPDATE` is debounced (60 ms). The handler skips
  updates while paused or caused by Sauron itself (sequence number + a private
  `Sauron.ClipboardHistory.Marker` format), opens the clipboard (retrying on contention), applies
  the privacy rules *before* reading content, copies the raw formats out and sends them to the
  store thread. It also seeds the history with the clipboard's content at start-up. On macOS, see below.
- **`sauron-clipboard-store`** – decodes images (PNG preferred, else `CF_DIBV5`/`CF_DIB`), builds
  thumbnails, de-duplicates (identical content moves the existing entry to the top), applies
  retention, writes blobs, and writes the index 250 ms after the last change (and on drop).
  Retention is re-applied every 15 minutes.

All public query methods take a short mutex on the in-memory index and return copies; the
index is never serialised under the lock. `copy()` runs on the caller's thread (sub-ms for
text; large images need a PNG decrypt/decode). `paste()` validates and returns immediately,
then a short-lived `sauron-clipboard-paste` thread copies, focuses the target (≤ 300 ms,
`SetForegroundWindow` → `AttachThreadInput` → Alt-tap escalation), releases any modifier keys
the user still holds and sends Ctrl+V via `SendInput`.

### On macOS

- **Monitor.** macOS doesn't announce clipboard changes, so the thread compares the pasteboard's change
  count every 250 ms (about 50 µs a time), then waits for 60 ms of quiet. A pasteboard that is still empty
  is looked at a few more times: apps clear it first and fill it afterwards. If it stays empty for about 1.5
  seconds, it was emptied, and whatever is copied next counts as a copy of its own.
- **Only what is needed is read**: files; else text, with HTML and RTF unless the text will be cut; else
  PNG or, failing that, TIFF (converted to PNG; macOS offers JPEG and others as TIFF); else a link that came
  without text. Text that merely repeats the link next to a picture doesn't count: Safari 18 adds
  both to every image it copies. Apps can promise data and compute it on demand, so reading everything
  would be slow and could make them do work for nothing. Pasteboard sizes aren't known before
  reading; the limits apply right after.
- **Nobody waits for ever.** While an app takes its time to deliver, `copy`, `copy_text` and `read_text`
  give up after a second (`ClipboardBusy` / `None`), and dropping the history after two.
- **The key.** `spawn` returns at once. If there is a stored history, a `sauron-clipboard-key` thread fetches the
  key, and the stored entries appear when it has it (`generation()` bumps); what was copied in the meantime
  is merged in front. Otherwise the key is made at the first save.
- **Paste** activates the target, waits up to a second for the user to let go of the modifier keys, checks
  that the target really is in front (nothing is pasted into a wrong window) and presses ⌘V.

## Privacy

Content is skipped when the clipboard carries `ExcludeClipboardContentFromMonitorProcessing`,
`Clipboard Viewer Ignore`, or `CanIncludeInClipboardHistory` = 0 (or unreadable), or when the
owning process (`GetClipboardOwner`, falling back to the foreground window's process) is in
`excluded_apps`. `copy_text(_, true)` sets all three opt-out formats, so Win+V and the cloud
clipboard skip the content too. Nothing from the clipboard is ever logged.

On macOS, content is skipped when it carries one of the [nspasteboard.org](https://nspasteboard.org) types
`ConcealedType`, `TransientType` or `AutoGeneratedType`, or one that 1Password, KeeWeb, TypeIt4Me and
others used before those existed. It is also skipped when its app is in `excluded_apps`: the one named by
`org.nspasteboard.source`, and the one that was in front just before or just after the change. Names and
bundle identifiers both work. `copy_text(_, true)` sets `ConcealedType` and `TransientType`.

- Apple's Passwords and Keychain Access don't seem to mark what they copy (no trace of these types was found in
  macOS 15; not tried with a real password), so keep them in `excluded_apps`.
- Content from another device (Universal Clipboard) has the source `Universal Clipboard`, which can be
  excluded like an app. Only its text is recorded: pictures and files would have to be transferred first.
- macOS 15.4 and later lets users restrict clipboard reading per app. Unless Sauron may read without asking each
  time, it records nothing, and `notice()` says what to allow.

## Storage

`data_dir/history.idx` (JSON index) and `data_dir/blobs/<id>.{dat,png,thm}` (full text +
HTML/RTF payload, image, thumbnail). Every file is `"SCH1" || CryptProtectData(plain)` with
current-user scope and crate-specific entropy, written via temp file + rename. An index that
cannot be decrypted (other user, damage) is moved aside as `history.idx.bad-<ms>` and the
history starts empty; orphaned blobs, which are all of them in that case, are cleaned up at start.

On macOS every file is `"SCM1" || key id (8) || nonce (12) || AES-256-GCM ciphertext || tag (16)`, with a fresh
random nonce each time and the header and file name authenticated, so files can't be altered or swapped.
The random key is a generic password in the login keychain (service `Sauron`, account
`Sauron/clipboard-history`), read once per start and wiped from memory at the end.

- **The key can't be read** (the user clicked Deny, or the keychain is locked): the history works in memory until
  Sauron quits (images and long texts up to 256 MB, then the oldest go), `notice()` says so, and the
  files stay exactly as they are. "Delete All" doesn't reach them either then.
- **The key is gone** (keychain reset, or files copied from another Mac): a new one is made, and the old
  store moved aside as `history.idx.bad-<ms>` and `blobs.bad-<ms>`. The same happens when the index is damaged
  or was written by a newer Sauron, which can use both again once they have their old names back. Deleting
  them is up to the user; "Delete All" doesn't reach them. If they can't be moved, the history works in
  memory, as above.
- macOS asks before giving the key to an app with a different code signature. An ad-hoc signed build has
  a new one after every change; builds signed with a certificate keep theirs.

## Integration notes for the app

`HWND`, `GetForegroundWindow` and Ctrl+V below are Windows' terms; on macOS read `sauron_mac` handle,
`sauron_mac::window::front()` and ⌘V.

1. Spawn once at start-up (`ClipboardConfig::new(paths::data_dir().join("clipboard"))`) and
   keep the handle in app state; clone it into whatever needs it. Dropping the last clone
   flushes and stops the threads – do that on exit.
2. Poll `generation()` each frame (or on repaint) and rebuild the visible list only when it
   changed. `search("", Some(kind), 50)` is the cheap "newest" path.
3. **Record the foreground window before showing the launcher**: call `GetForegroundWindow()`
   in the hotkey handler, keep it as `isize`, and pass it as `PasteOptions::target_window`.
   Call `paste()` before (or immediately after) hiding Sauron's window so the process still has
   foreground rights. Without a target the paste goes to whatever is foreground after Sauron
   hides, which is usually right but not guaranteed.
4. Thumbnails: cache egui textures by `ClipEntry::id`; `thumbnail_rgba` is cheap but not free.
   Call `image_rgba` for the detail pane lazily (it decrypts and decodes the full PNG) –
   ideally off the UI thread or only for the selected entry.
5. `copy()` / `paste()` make the entry newest and never create a duplicate; they bump
   `generation()`.
6. Snippets and other features should use `copy_text` / `read_text`. Pass
   `exclude_from_history = true` for secrets.
7. `Error::ClipboardBusy` means another app held the clipboard for > ~350 ms (macOS: 1 s); show a toast and
   let the user retry.
8. macOS: show `notice()` in the clipboard view when it is `Some`.
9. macOS: `Error::PasteNotAllowed` means the entry *was* copied but Accessibility is missing. Its message
   explains both; offer `sauron_mac::permissions::prompt_accessibility()`.
10. macOS: code that borrows the clipboard and puts the user's content back should pass the change
    counts of its own writes, `Pasteboard::restore` included, to `ignore_change`.
11. macOS: keep App Nap away from the process, or the polling slows down while no window is showing.

## Known limitations

- Images: `CF_BITMAP`-only producers are read through the DIB Windows synthesises; RLE/JPEG
  compressed DIBs and metafiles (`CF_ENHMETAFILE`) are not recorded. Images above 40 M pixels
  are ignored.
- The file-list entry stores paths, not contents; pasting after the files moved pastes stale
  paths.
- Windows: elevated (admin) windows cannot be focused or receive `SendInput` from a non-elevated Sauron.
- Windows: `source_app` for Store/UWP apps is `ApplicationFrameHost.exe`.
- macOS: of two copies within a quarter of a second only the last is seen.
- macOS: `source_app` is an inference (the app in front). An app that copies without being in front, such as a
  password manager's menu bar window, isn't recognised as excluded unless it marks its content.
- macOS: content that was on the clipboard before Sauron started has no known source. It is recorded unless
  marked as private, but not where macOS would have to ask the user about reading it at start-up.
- macOS: while an app takes its time to deliver what it copied, Sauron doesn't notice who else comes to the front. A
  copy made in that time may be put down to the wrong app, and an excluded one recorded if it isn't marked.
- macOS: several copied texts or pictures count as one entry: the texts joined, the first picture.
- macOS: pictures inside text (a selection in TextEdit, say) are only in the RTFD, which isn't kept. The text is
  recorded without them, and a selection of nothing but pictures not at all.
- De-duplication is by content hash (FNV-1a) plus exact checks on the inline text/files/size;
  identical text from two apps is one entry (the source app updates).
- No OCR, no QR decoding, no "paste as PNG file" yet.
