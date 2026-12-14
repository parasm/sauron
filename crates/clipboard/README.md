# sauron-clipboard

Raycast-style clipboard history for Sauron: records text (classified as text / link / e-mail /
colour, with HTML and RTF kept for paste-with-formatting), images (stored as PNG, 256 px
thumbnail) and file lists; everything encrypted at rest with DPAPI; fuzzy search; pin, rename,
delete, retention; copy-back and paste into the previously focused window.

Standalone crate (not a workspace member). UI-agnostic: images come back as straight RGBA
`(width, height, Vec<u8>)`. Windows 10 21H2+ / 11, per-user, no admin.

```powershell
$env:Path = "$HOME\.cargo\bin;" + $env:Path
cargo test --manifest-path crates/clipboard/Cargo.toml
# real-clipboard tests (save/restore your clipboard text; opt-in):
cargo test --manifest-path crates/clipboard/Cargo.toml -- --ignored --test-threads=1
```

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
    pub fn paste(&self, id: u64, options: PasteOptions) -> Result<()>; // copy + focus target + Ctrl+V (worker thread)
}

// Utilities for other features (snippets…)
pub fn copy_text(text: &str, exclude_from_history: bool) -> Result<()>;
pub fn read_text() -> Option<String>;
pub fn parse_color(s: &str) -> Option<[u8; 4]>;                     // #rgb/#rrggbb[aa], rgb()/rgba(), hsl()/hsla()

pub struct ClipboardConfig {
    pub data_dir: PathBuf,
    pub max_age: Option<Duration>,     // default 90 days; None = forever; pinned never expire
    pub max_entries: usize,            // default 1000; oldest unpinned evicted first
    pub excluded_apps: Vec<String>,    // default: 1Password, KeePass, KeePassXC, Bitwarden, Dashlane, LastPass, Enpass
    pub max_text_bytes: usize,         // default 2 MiB; longer text is truncated and flagged
}
impl ClipboardConfig { pub fn new(data_dir: impl Into<PathBuf>) -> Self; }

pub struct PasteOptions { pub plain_text: bool, pub target_window: Option<isize /* HWND */> }

pub struct ClipEntry {
    pub id: u64, pub kind: ClipKind, pub title: Option<String>, pub preview: String /* <= 200 chars, one line */,
    pub text: Option<String> /* first 4096 chars */, pub files: Vec<PathBuf>, pub image: Option<ImageMeta>,
    pub source_app: Option<String> /* "chrome.exe" */, pub copied_at: SystemTime, pub pinned: bool,
    pub char_count: usize, pub truncated: bool,
}
pub enum ClipKind { Text, Link, Email, Color, Image, Files }
pub struct ImageMeta { pub width: u32, pub height: u32 }
pub enum Error { NotFound(u64), ClipboardBusy, InvalidWindow, Windows(_), Io(_), Corrupt(_), Image(_), Thread(_) }
```

## Threading model

`spawn` starts two threads owned by the handle:

- **`sauron-clipboard-monitor`** – a message-only window registered with
  `AddClipboardFormatListener`. `WM_CLIPBOARDUPDATE` is debounced (60 ms). The handler skips
  updates while paused or caused by Sauron itself (sequence number + a private
  `Sauron.ClipboardHistory.Marker` format), opens the clipboard (retrying on contention), applies
  the privacy rules *before* reading content, copies the raw formats out and sends them to the
  store thread. It also seeds the history with the clipboard's content at start-up.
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

## Privacy

Content is skipped when the clipboard carries `ExcludeClipboardContentFromMonitorProcessing`,
`Clipboard Viewer Ignore`, or `CanIncludeInClipboardHistory` = 0 (or unreadable), or when the
owning process (`GetClipboardOwner`, falling back to the foreground window's process) is in
`excluded_apps`. `copy_text(_, true)` sets all three opt-out formats, so Win+V and the cloud
clipboard skip the content too. Nothing from the clipboard is ever logged.

## Storage

`data_dir/history.idx` (JSON index) and `data_dir/blobs/<id>.{dat,png,thm}` (full text +
HTML/RTF payload, image, thumbnail). Every file is `"SCH1" || CryptProtectData(plain)` with
current-user scope and crate-specific entropy, written via temp file + rename. An index that
cannot be decrypted (other user, damage) is moved aside as `history.idx.bad-<ms>` and the
history starts empty; orphaned blobs are cleaned up at start.

## Integration notes for the app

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
7. `Error::ClipboardBusy` means another app held the clipboard for > ~350 ms; show a toast and
   let the user retry.

## Known limitations

- Images: `CF_BITMAP`-only producers are read through the DIB Windows synthesises; RLE/JPEG
  compressed DIBs and metafiles (`CF_ENHMETAFILE`) are not recorded. Images above 40 M pixels
  are ignored.
- The file-list entry stores paths, not contents; pasting after the files moved pastes stale
  paths.
- Elevated (admin) windows cannot be focused or receive `SendInput` from a non-elevated Sauron.
- `source_app` for Store/UWP apps is `ApplicationFrameHost.exe`.
- De-duplication is by content hash (FNV-1a) plus exact checks on the inline text/files/size;
  identical text from two apps is one entry (the source app updates).
- No OCR, no QR decoding, no "paste as PNG file" yet.
