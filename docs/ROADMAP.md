# Sauron — Roadmap

Sauron is a **Rust-native, local-only** keyboard launcher in the spirit of Raycast/Alfred, built around a summoned
"Eye" (see `DESIGN.md`). It started on Windows and also runs on macOS (see `MACOS.md`). Research on the reference product lives in
`research/raycast-research.md`.

## Guiding principles

1. **Instant.** Hotkey-to-visible under 50 ms; typing-to-results under 16 ms for local sources. Idle RAM target < 60 MB.
2. **Keyboard-first, mouse-friendly.** Every feature reachable without the mouse.
3. **Local-only.** No accounts, no telemetry, no cloud. Data in `%APPDATA%\Sauron`. Network only for things that need it (web search, currency rates, AI providers you configure).
4. **Free theming.** Colour tokens, presets, Eye artwork and motion are user-configurable from day one.
5. **Native Windows depth** over cross-platform breadth: Store apps, games, virtual desktops, PowerShell, WSL, Windows Terminal.

## Architecture

```
sauron.exe (single process, one UI thread + worker threads)
├── app.rs          state machine (Launcher / Settings modes), input, layout
├── eye.rs          procedural / artwork Eye renderer + animation clock
├── widgets.rs      Now Playing + System stats cards
├── settings.rs     Settings panel (Appearance, Shortcuts, Widgets, General)
├── theme.rs        colour tokens → egui visuals, presets, Segoe UI fonts
├── hotkey.rs       configurable global hotkeys (summon, settings, media)
├── search.rs       Item/Action model, nucleo fuzzy ranking
├── frecency.rs     per-item + per-query usage memory (JSON)
├── config.rs       config.toml (load/save, written by Settings)
├── providers/      apps, calculator (fend), system commands, quicklinks/web/URL/path
└── platform/       Win32/WinRT: window show/focus, shell launch, AppsFolder + icons,
                    media (GSMTC + Core Audio), stats (GetSystemTimes, PDH GPU engines),
                    power/session, dark mode, autostart, single instance
```

- **UI:** egui/eframe (glow), transparent borderless always-on-top window. Immediate mode makes the animated Eye
  cheap (custom meshes per frame). Raycast rejected WebViews for the same native-control reasons.
- **Threads:** the UI thread owns all state. Indexing, icons, media and stats run on workers and hand results over
  via channels or snapshots; the UI never blocks.
- **Plugins (later):** out-of-process. Script commands first (stdout protocol), then WASM (extism) with a declarative UI tree.

---

## Milestones

### M0: Foundations ✅
- Research doc, design spec, roadmap. Cargo project, logging to `%APPDATA%\Sauron\sauron.log`, single-instance guard
  (launching again summons the running Eye).

### M1: MVP "The Eye Opens" ✅ (built, needs a day of real use)
Launcher
- [x] Transparent, borderless, always-on-top window centred on the cursor's monitor; hidden at start with `--hidden`.
- [x] Global summon hotkey (default `Alt+Space`); hide on Esc, focus loss, or outside click.
- [x] Procedural animated Eye: flame aura, fibrous iris, slit pupil that follows the cursor or selection, blink on launch;
      optional artwork layers (`aura.png`, `iris.png`, `pupil.png`).
- [x] Apps provider: every Start-menu app incl. Store/UWP via `shell:AppsFolder`, real icons loaded in background
      (~120 apps in ~0.15 s, icons in ~0.8 s on the dev machine).
- [x] Fuzzy matching (nucleo) with highlighted matches; ranking = alias > fuzzy > frecency (per-item and per-query).
- [x] Calculator (fend): math, units, bases, percentages; Enter copies the answer.
- [x] System commands (lock, sleep, hibernate, sign out/restart/shut down/empty bin with confirm, dark-mode toggle)
      and 18 Windows Settings pages.
- [x] Quicklinks with aliases (`yt cats`), fallback web searches, typed URL and path detection.
- [x] Action panel (`Ctrl+K`): open, run as admin, open file location, copy name/path, reset ranking.
- [x] Tray icon: Summon, Settings…, Launch at login ✓, Show in taskbar ✓, Open config, Reload, Open data folder, Quit.
- [x] Taskbar presence (default on): when the Eye closes the window minimises instead of hiding, so Sauron keeps a
      taskbar button; clicking it / Alt+Tab / Win+<n> summons the Eye, clicking again dismisses. DWM minimise
      animation disabled; taskbar preview shows the Eye icon. Tray-only mode available.
- [x] Launch at login via HKCU Run (`--hidden`); registry is the source of truth; stale paths are auto-repaired.
- [x] `scripts/install.ps1`: per-user install to `%LOCALAPPDATA%\Programs\Sauron` + Start menu shortcut
      (+ `-Autostart`, `-Uninstall`).

Widgets (shown under the Eye when the search is empty)
- [x] **Now Playing**: title, artist, source app and album art for whatever Windows is playing (GSMTC);
      prev / play-pause / next, volume slider, mute. Falls back to media keys when no session is controllable.
- [x] **System stats** (off by default): CPU, RAM, GPU with 60 s sparklines. GPU uses the Task Manager method
      (busiest engine type from PDH `GPU Engine` counters).

Settings (`Ctrl+,` inside Sauron, global `Ctrl+Alt+,`, tray, or "Sauron: Settings")
- [x] **Appearance**: 6 colour presets (Midnight Steel, Barad-dûr Ember, Lórien Silver, Shire Meadow, Nazgûl Night,
      Palantír Abyss), per-token colour pickers with live preview, Eye animation/cursor/sparks/intensity.
- [x] **Shortcuts**: click-to-record for summon, settings, play/pause, next, previous, volume up/down, mute;
      conflict and "taken by another app" warnings; restore defaults.
- [x] **Widgets**: toggle Now Playing and System stats (and which stats).
- [x] **General**: visible results, hide on blur, launch at login (HKCU Run key), open config/data folder.
- [x] Auto-saves to `config.toml`; hand edits + "Reload config" still work.

Exit criteria (open)
- [ ] A day as the only launcher with no visible lag.
- [ ] RAM: first release measurement (2026-12-10, NVIDIA GPU, 122 apps) is **~117 MB idle / ~137 MB visible**
      working set, binary 7.7 MB. Target < 60 MB idle. Suspects to profile: the OpenGL driver context kept alive
      while hidden, shell/COM state from AppsFolder enumeration, Segoe UI Symbol font + glyph atlas.
      Try wgpu (DX12) vs glow, dropping the GL surface while hidden, and lazy icon textures.
- [ ] Commission Eye artwork (see DESIGN.md §4) and tune the procedural fallback against it.

### Done outside the milestone order (2026-12-10)
- [x] Pushed-view framework (`src/views`): list + optional detail pane, sections, actions (`Ctrl+K`), breadcrumb chip
      in the bar, Esc/Backspace to go back; the base for Clipboard, Snippets, Windows, Files and AI views.
- [x] M2 personalisation: **Favorites** (Ctrl+K → Add to Favorites; ↓ on an empty bar lists favourites then most-used),
      **custom aliases** for any item (Ctrl+K → Set Alias…), **per-item global hotkeys** (Ctrl+K → Set Hotkey…; listed in
      Settings → Shortcuts), **search history** (↑ on an empty bar).
- [x] M2 **Quicklinks editor** (Settings → Quicklinks): add/edit/delete, aliases, `{query}`, fallback toggles.
- [x] M4 **Deeplinks**: `sauron://open`, `sauron://search?q=…`, `sauron://settings/<tab>`, `sauron://run/<item id>`;
      protocol registered per user automatically; "Copy Deeplink" action on every item.
- [x] M4 **Theme sharing**: Settings → Appearance → Copy theme / Paste theme (TOML `[theme]` block).
- [x] M5 **AI (bring your own key)** via `crates/ai` (77 tests, mock-server e2e): **AI Chat** view (bar = composer,
      chats on the left, streaming transcript on the right, auto-titled, pin/delete/copy), **Ask AI: “…”** root item
      for any typed question, Settings → Features → AI (provider, model, API key in Windows Credential Manager,
      "Test connection"). Verified end-to-end against a local SSE mock (`--ask … --snapshot`). AI Commands
      ({selection}) wait for the clipboard/snippets crates. Not yet: Markdown rendering in transcripts, images/tools.
- [x] M2 **Clipboard History** via `crates/clipboard` (59 tests): records text/links/emails/colours/images/files,
      DPAPI-encrypted, skips password managers and opt-out formats. View: search, type filters, preview pane
      (full text, image, colour swatch, file list), Paste into the previous window / Paste as plain text / Copy /
      Pin / Delete / Delete last hour / Clear. Settings → Features: retention, max entries, excluded apps.
      Not yet verified on the real clipboard (the crate's save/restore tests are opt-in); OCR/QR later.
- [x] M3 **Switch Windows + window management + virtual desktops** via `crates/desktop` (65 tests): Alt+Tab-style
      list with live icons, fuzzy by title/app, Switch To / Close / Minimize / Maximize; 30 layout commands
      ("Left Half", "Center", "Next Display", "Restore"…) and Next/Previous/New/Close Desktop as root commands
      acting on the window you came from (also from per-item hotkeys). Gap + half-cycling in Settings → Features.
- [x] M3 **Search Files** via `crates/files` (40 tests): own index of your user folders (21,794 entries scanned in
      253 ms on the dev PC, cached, kept fresh by a file watcher, honours .gitignore/.sauronignore, never opens
      files), sub-millisecond fuzzy search, Recent files on an empty bar, matching files inline in the root search,
      details pane with shell icons (COM worker), Open / Show in Explorer / Copy Path / Open in Terminal.
- [x] M2 **Snippets** via `crates/snippets` (147 tests): Raycast-compatible placeholder engine
      (`{clipboard} {date format=…} {cursor} {argument name=… default=… options=…} {snippet name=…}`, modifiers),
      store with fuzzy search and Raycast/Espanso import, Settings → Snippets editor, Snippets view with Paste
      (into the previous window) / Copy and argument prompts, and **system-wide keyword expansion** (low-level
      keyboard hook, started only once a snippet has a keyword; modes immediately / after delimiter).
- [x] M4 **Script Commands + Games** via `crates/launchables` (76 tests): Raycast `@raycast.*` metadata in
      .ps1/.bat/.cmd/.py/.js/.sh, Job-Object sandboxed runs, output modes fullOutput (output view) / compact (toast)
      / silent / inline (auto-refreshed subtitles), arguments via bar prompts, a sample `hello.ps1` in the data
      folder; Steam / Epic / GOG / Ubisoft games as launchable items with icons.
- [x] M5 **AI commands**: the 8 built-ins (Fix Spelling and Grammar, Improve Writing, …) run on the text selected
      in the window you came from (captured with Ctrl+C) and stream into AI Chat.
- [x] Quicklinks accept Raycast's `{argument name="query"}` placeholders as well as `{query}`.
- [ ] Not yet verified on the real system (crate tests cover the logic; the live paths are opt-in): clipboard
      monitor + paste, keyboard-hook expansion, Ctrl+C selection capture, virtual-desktop switching.
- [ ] Still open from the roadmap: snippet `{browser-tab}`, clipboard OCR/QR, window layouts UI, MFT whole-drive
      index, AI command output modes (paste/copy result), Markdown in AI transcripts, WASM plugins, installer.

### M7: Automations & gaming (2026-12-11)
- [x] **Automations** (`src/automation`, Settings → Automations): Shortcuts-style trigger + ordered steps with
      drag-to-reorder, inline parameters, nested If/otherwise, Run now, last-run log; stored in `automations.json`.
      Triggers: manual (also alias/hotkey/deeplink), at a time on chosen weekdays, every N minutes, when an app
      starts/quits, when Sauron starts, when an app goes fullscreen. Steps: launch app, open URL/file, run any
      Sauron command by title, wait, type text (placeholders), set volume, show message, If (time window / weekday /
      app running), stop, plus gaming steps (close background apps, night mode, mouse profile) wired to
      `crates/gaming`. Research behind the design: `docs/research/alfred-and-apple-automation.md`.
- [x] **Performance** view: per-process CPU / memory / GPU grouped by executable (Task Manager's GPU-engine method),
      sorted by the heaviest, filterable, End Task for non-system processes; sampling runs only while the view is open.
- [x] **Gaming** (`crates/gaming` + `src/gaming.rs`, Settings → Gaming): **Night Mode** (gamma dimming + warmth on
      every monitor, re-applied every 5 s so exclusive-fullscreen mode switches don't drop it; optional hardware
      brightness via WMI / DDC-CI), **Close Background Apps** (a preview view grouped by executable with keep-reasons,
      whitelist by name or path glob, foreground app + its launcher kept, Windows components / drivers / elevated
      processes never touched; windowed apps are only asked to close, windowless ones are terminated after 2 s),
      **Mouse: Gaming Profile / Restore** (pointer speed + "enhance pointer precision", restored on quit),
      **Brightness 25–100%** commands. Same operations as automation steps. Gamma can't go below 50 % on the default
      Windows gamma range (`GdiICMGammaRange` registry key lifts it); hardware DPI stays vendor-software only.
- [ ] Alfred ideas not yet taken: keyword latching per exact prefix, File Buffer staging, `=` to chain calculator
      results, Large Type, Script-Filter-style JSON for plugins.
- [x] Settings → Features tab: clipboard, snippets, files, scripts, window gaps and AI options (config sections
      `[clipboard] [snippets] [files] [scripts] [windows] [ai]`), ahead of the backends.
- [x] Single-instance lock is scoped to the data folder, so sandboxed dev runs never summon the installed copy.

### M8: macOS (2026-12-27)
- [x] The same app on macOS 13+: `src/platform` is split into shared code, `windows/` and `macos/`; every feature crate
      runs on both systems; what they share on macOS is in `crates/mac`. Conventions, permissions and gaps: `MACOS.md`.
- [x] `scripts/package.sh` (Sauron.app + zip) and `scripts/install.sh`; `scripts/check-windows.sh` type-checks the Windows
      build from a Mac.
- [ ] Try on the real system once Accessibility is allowed (the tests cover the logic only): pasting, snippet keywords,
      reading the selection, window layouts, switching desktops, media keys.
- [ ] Try on Windows: the port moved a lot of code there, and it has only been type-checked.
- [ ] Try on an Intel Mac, on macOS 13 and 14, and with several displays.
- [ ] A signing certificate and notarization, so that updates keep their permissions and other Macs open the app.

### M2: "Palantír": Memory & Text
- Clipboard history (text, images, files, colours) with `AddClipboardFormatListener`, SQLite store, password-manager
  exclusion formats, pin, paste-as-plain-text, retention setting, image OCR via `Windows.Media.Ocr`.
- Snippets: search + paste; keyword expansion via low-level keyboard hook + `SendInput`; Raycast-compatible
  dynamic placeholders (`{clipboard}`, `{date format=…}`, `{cursor}`, `{argument}`, modifiers).
- Quicklinks editor in Settings; `{argument name=… default=… options=…}`; Quick Search from selected text.
- Per-command aliases & hotkeys, favourites, search history (↑).

### M3: "The Seeing-Stone": Files & Windows
- File search: own indexer (MFT enumeration + USN journal via an elevated helper service), Everything SDK fallback;
  `.gitignore`/`.sauronignore`; preview pane; open with / reveal / copy path / terminal here.
- Window management: halves/thirds/quarters, displays, centre, maximise, restore, gaps, cycling; layouts.
- Switch Windows (search window titles), virtual desktops (`winvd`).
- Games provider: Steam, Epic, GOG, Battle.net, Xbox; hotkeys paused while a fullscreen game is focused.
- More widgets: weather, next calendar event, battery.

### M4: "Rings of Power": Extensibility
- Script commands (PowerShell / bat / Python) with Raycast-compatible `@raycast.*` metadata (also `@sauron.*`),
  output modes fullOutput/compact/silent/inline, arguments.
- WASM plugin host (extism): manifest, declarative List/Detail/Form UI tree, preferences, KV storage, HTTP allow-list.
- Deeplinks `sauron://…` (URL protocol registration).
- Theme gallery: import/export theme TOML, Eye artwork packs.

### M5: "The Voice of Saruman": AI (bring-your-own, free)
- Quick AI in the bar (`Tab` to ask), AI Chat window; providers: Anthropic, OpenAI, Gemini, OpenRouter, **Ollama/local**.
- AI commands with placeholders (`{selection}`, `{clipboard}`); MCP client (stdio/HTTP); tools exposing Sauron providers.

### M6: Polish & distribution
- [x] Portable package: `scripts\package.ps1` builds `dist\Sauron-<version>-win-x64.zip` (exe + `install.ps1` that
      installs without Rust + README + LICENSE) and a SHA256SUMS; `build.rs` embeds `assets\sauron.ico` and the
      version block via winresource (2026-12-11).
- Installer (MSIX or WiX/`cargo-packager`), code signing, optional auto-update, crash logs.
- Accessibility (AccessKit labels for custom-drawn rows), high-contrast theme, reduced-motion mode, localisation.
- Performance budget tests (startup, RAM, keystroke latency) in CI.

## Risks & mitigations
| Risk | Mitigation |
|---|---|
| `SetForegroundWindow` refused | Show from the hotkey path (has foreground rights); `AttachThreadInput` + Alt-tap fallback |
| Transparent window perf on big monitors | Fixed-size window (not full-screen); repaint only while visible |
| Shortcut conflicts (Alt+Space, Ctrl+Alt+arrows on some GPUs) | Every shortcut configurable; conflicts shown in Settings |
| GSMTC sessions without metadata/controls | Fall back to media keys; "Nothing playing" state still offers controls |
| PDH GPU counters missing (old drivers/VMs) | GPU row shows "n/a"; CPU/RAM unaffected |
| MFT indexing needs admin | Separate elevated helper service; Everything SDK as fallback |
| Keyboard-hook snippets blocked in elevated apps (UIPI) | Optional elevated helper (Raycast does the same) |
