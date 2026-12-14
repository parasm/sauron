---
title: "Raycast — Product & Technical Research"
researched_on: 2026-12-10
purpose: "Reference for building Sauron, a Rust-native Windows launcher inspired by Raycast"
format_notes: "Self-contained Markdown. Safe to paste into any LLM. Facts come from Raycast's public pages; sections marked [ANALYSIS] are our own conclusions, not Raycast facts."
sources:
  - https://www.raycast.com/ (homepage, /core-features/*, /pro, /pricing, /ai, /teams, /enterprise, /windows, /ios, /store)
  - https://www.raycast.com/changelog and /changelog/windows
  - https://www.raycast.com/blog/raycast-for-windows (2025-11-20)
  - https://www.raycast.com/blog/a-technical-deep-dive-into-the-new-raycast (2026-05-14)
  - https://manual.raycast.com/ (user manual; ~25 pages read)
  - https://developers.raycast.com/ (extension API reference)
  - https://github.com/raycast/extensions and https://github.com/raycast/script-commands
---

# Raycast — Product & Technical Research

> **Reading guide for LLMs/humans:** Sections 1–14 describe Raycast as it exists on 2026-12-10.
> Section 15 lists contradictions found in Raycast's own docs. Section 16 is **[ANALYSIS]** for our
> Windows/Rust clone ("Sauron"). Mac modifier keys are written as ⌘ (Cmd), ⌥ (Option/Alt), ⌃ (Ctrl),
> ⇧ (Shift). On Windows Raycast generally maps ⌘ → Ctrl and ⌥ → Alt.

---

## 1. Product overview

- **Tagline:** "Your shortcut to everything." Subhead: "A collection of powerful productivity tools all within an extendable launcher. Fast, ergonomic and reliable."
- **Pillars:** Fast ("Think in milliseconds"), Ergonomic ("Keyboard first"), Personal ("Your tools, your way"), Reliable ("99.8% crash-free rate").
- **Shape of the product:** one global hotkey opens a floating search bar ("Root Search"). Everything — apps, commands, files, calculator, links, AI — is reached from that bar and driven by keyboard.
- **Built-in tool set:** Clipboard History, Snippets, Quicklinks, Calculator, File Search, Window Management, Notes, Focus, Calendar, Emoji & Symbols, System Commands, Navigation (Switch Windows / Search Menu Items), Dictation, Translator, Screenshot search, Widgets, Themes, AI.
- **Extension ecosystem:** 3,000+ extensions in a public Store (React + TypeScript). Examples: Linear, Spotify, 1Password, Jira, Slack, Zoom, Notion, Todoist, Obsidian, GitHub, Figma.
- **Community:** Slack ~37k members, X ~90k followers.
- **Platforms:** macOS (Apple Silicon, macOS Tahoe for v2), Windows 10 21H2+ / 11, iOS 18+ (iPhone/iPad). No Android, no Linux.

---

## 2. Platforms, versions & tech stack

### 2.1 Versions
- **Raycast v1** (macOS only): Swift/AppKit, extensions on downloaded Node.
- **Raycast 2.0**: public beta May 2026, out of beta 2026-08-25. First version that runs on both macOS and Windows. Weekly releases (v2.16 on 2026-12-10).
- **Windows:** public beta launched **2025-11-20**. Current build v2.16.1.0. Install via Microsoft Store or `winget install raycast`. Supports Windows 10 21H2+ and Windows 11. Tested on 4 GB / 8 GB RAM machines.

### 2.2 Architecture of Raycast 2.0 (from their 2026-05-14 technical deep-dive)
Four runtimes:

| Layer | macOS | Windows | Role |
|---|---|---|---|
| Host app | Swift + AppKit | **C# / .NET 8 / WPF** | Windows, global hotkeys, tray/menu bar, loads web UI, supervises Node |
| Frontend | React + TypeScript in WKWebView | React + TypeScript in **WebView2** | One shared UI project, separate entry points per window (Launcher, AI Chat, Notes, Settings…) |
| Backend | Node (bundled) | Node (bundled) | Business logic, DB access, extension runtime |
| Core | **Rust** | **Rust** | File indexer, shared data layer (also iOS), sync schema |

- **IPC:** platform message handlers + stdio transport; typed clients generated from one interface definition.
- **Rejected:** Electron, Tauri (need deep OS integration: global hotkeys, clipboard, accessibility, window management, non-focus-stealing floating panels; want full control of native layer), Flutter, Qt, React Native Desktop, Swift-on-Windows.
- **Windows specifics:** acrylic blur-behind + custom title bar; each window gets its own WebView2 environment; Chromium background throttling disabled so hidden windows keep updating; Node bundled (no first-run download).
- **Memory:** v2 ≈ **350–450 MB** (v1 ≈ 200–300 MB). Breakdown (mac, hidden state): WebContent 120–200 MB, Node 150–200 MB, Swift shell ~40 MB, WebKit GPU ~18 MB, networking ~12 MB. Windows figure "not final".

### 2.3 File indexer (most relevant technical detail for a Windows clone)
- "Windows doesn't have a system-wide index that meets our standards, so we built one from scratch."
- Rust, separate process. Scans filesystem, builds its own index, updates via file-system events.
- On Windows: **dedicated NTFS scanner that reads the Master File Table directly** — "the only practical way to index an entire drive in seconds."
- v1 (mac) used Spotlight metadata, which could not work on Windows.
- Later: File Search "up to 6× faster" with lower memory (v2.7/2.8); content search via OS index (Windows Search).

---

## 3. Launcher interaction model (the "grammar")

### 3.1 Global hotkey & window
- Set in Settings → General → Raycast Hotkey. Docs conflict on the default: ⌘Space / ⌥Space on mac; **on a fresh Windows install the default is the Windows key ("Replace Start Menu")**; manual elsewhere says Alt+Space / Ctrl+Space.
- Options: Open at Login; Show in Menu Bar / tray.
- **Show Raycast on:** screen containing mouse / screen with active window / primary screen.
- **Window Mode:** Compact (only the search bar until you type or press ⌘K; collapses on blur) or Expanded. "Show Favorites in Compact Mode". Holding ⌘ shows number hints on compact favorites (v2.16).
- **Interface Size:** Default / Large / Larger.
- **Pop to Root Search:** immediately, or after up to 180 s.

### 3.2 What Root Search searches
Apps (Start Menu + desktop apps on Windows; Store apps; alternate names), commands, indexed files & folders, recent files and today's calendar events (empty state), contacts, calculator, quicklinks, AI commands, script commands, Raycast settings, OS settings panes (Windows settings catalog), web URLs (bare domain → `https://` inferred), color values, typed paths ("Open in File Explorer"; ⇧Tab = parent directory).
- Fuzzy: `msg` → Messages, `slk` → Slack.
- Running apps show a small dot under their icon.

### 3.3 Ranking (highest priority first)
1. Exact alias match
2. Alias prefix match
3. Title fuzzy-match score
4. Subtitle & keyword matches
5. **Frecency** (frequency + recency), learned **per query**

- "Reset Ranking" action clears frecency/learned terms for one command.
- **Root Search Sensitivity:** High / Medium (default) / Low.
- **Search History:** ↑ at top of list cycles previous queries.

### 3.4 Action Panel (⌘K / Ctrl+K)
- Every item has: **primary** action (↵), **secondary** (⌘↵ / Ctrl+↵), **tertiary** (⌥↵), plus a searchable list ("Search for actions…", fuzzy; searching flattens sections).
- Sections: Primary Action, Favorites, Configure, Deeplink, Manage. Destructive actions in red.
- Sub-menus (Configure Command → Set Hotkey opens inline recorder). Esc goes back one level.
- Common actions: Add to Favorites (⌘F), Configure Command (⌘,), Configure Extension (⇧⌘,), Disable Command (⇧⌘D), Copy Deeplink, Reset Ranking, Set/Delete Hotkey, Set/Delete Alias, Open Command Settings.
- App actions: Open, Show in Finder/Explorer, Uninstall, Hide/Unhide from Root Search. File actions: Open, Open With…, Show in Explorer, Copy Path, Move to Trash. Calendar: Open, Join Meeting, Copy Details.

### 3.5 Aliases
- Set via Action Panel → Configure Command → Set Alias, or Settings → Shortcuts.
- Allowed chars: lowercase a–z, digits, spaces (auto-lowercased; spaces shown as `␣`).
- **Strict prefix/exact match, not fuzzy.** Typing alias + space focuses the command's first argument. Examples: `gc`, `cb`.

### 3.6 Hotkeys (per command/app/quicklink)
- Recorder auto-saves after ~1.5 s countdown; ↵ saves now; Backspace/✕ clears.
- Conflict handling: "Already used by Raycast" (cannot override); command-vs-command can be overwritten; warns if another app uses the combo; flags combos that can't coexist (single ⌥ vs ⌥⌥; side-agnostic vs left/right-specific).
- **Hotkey kinds:** standard chord (⌥⌘A); multi-modifier only (⌥⌘); **double-tap** (⌘⌘); **single-tap modifier** (Right ⌘, Right ⇧, Right Ctrl, Right Alt); both-sided (L⌘+R⌘); single key (fn, F13–F18). Modifier-only hotkeys show L/R; click cycles left/right/any.
- Physical key (default) vs key-equivalent (blue dot) mapping.
- **Hyper Key** support (one key → ⌃⌥⇧⌘).
- **Suggested Hotkeys** (v2.14): Add / Add All / Dismiss, based on local usage.
- Settings → Shortcuts lists everything; filters by category and status (Hotkey Set, Alias Set, Enabled, Disabled).

### 3.7 Command arguments
- Up to **3** inline argument fields shown in the search bar; ←/→ move between them. Types: text, password, dropdown. Optional/required.

### 3.8 Favorites, fallbacks, widgets
- **Favorites:** ⌘F adds; shown above results when query is empty; reorder with Move Favorite Up/Down.
- **Fallback Commands** (Settings → Launcher): shown at the bottom when nothing matches (e.g., "Search Google for …", "Ask AI", "Search Files"). Actions: Add to/Remove from Fallbacks, Move Up/Down (⌥⌘↑/↓).
- **Widgets** (v2.16): up to 4 above Root Search results — Weather, My Schedule, Now Playing, Notes, AI Usage, flight tracking. ↓ selects; number hotkeys.

### 3.9 Keyboard & navigation settings
- Escape Key Behavior: "Navigate back or close window" (default) / "Close window and pop to root". Escape Key Closes Window (on).
- Navigation bindings: Emacs (⌃B/F/P/N, on by default) and Vim (⌃H/L/K/J).
- Page navigation keys: square brackets or arrow keys.
- Auto-switch input source.

### 3.10 Keyboard shortcut reference (mac → Windows equivalent where documented)
| Context | Shortcut | Action |
|---|---|---|
| Global | ⌘Space / Alt+Space (configurable) | Toggle Raycast |
| General | Esc | Back / close at root |
| General | ⌘Esc / ⇧Esc (Win) | Pop to root |
| General | ⌘W / Ctrl+W | Close window |
| General | ⌘, / Ctrl+, | Settings |
| Lists | ↑ ↓, ⌃N/⌃P | Move selection |
| Lists | ⌥↑ / ⌥↓ | Previous/next page |
| Lists | ⌘↑ / ⌘↓ (Ctrl on Win) | Previous/next section |
| Root | ↵ / ⌘K / ⇧Tab | Primary / Action Panel / parent dir |
| Root | ⌘F | Add favorite |
| Root | ⇧⌘D | Disable command |
| Items | ⌘O, ⇧⌘O, ⌥⌘O | Open, Reveal, Open With |
| Items | ⌘Y | Quick Look / preview |
| Items | ⌘E, ⌘I, ⌘D | Edit, Info, Duplicate |
| Items | ⌘. | Pin |
| Items | ⌘C / ⇧⌘C | Copy / copy deeplink |
| Items | ⌃X / ⌃⇧X | Delete / delete all |
| Forms | ⌘↵, Tab/⇧Tab | Submit, move fields |
| Feedback | ⇧⌘B, ⌥⌘F | Report bug, request feature |

---

## 4. Built-in features (detailed)

### 4.1 Applications & Games
- Indexes Start Menu & desktop apps, per-user MSI installs, Microsoft Store apps; alternate names (`iCal` → Calendar); running indicator dot.
- Actions: open, run, show in Explorer, uninstall, hide from root search; app hotkeys; **Auto Quit** idle apps; Restart Frontmost App.
- **Windows game launcher:** one search across **Steam, Epic Games, Battle.net, GeForce Now** "and many more"; game hotkeys; Focus can block a "Gaming" category; **Auto HDR** (turn HDR on while a game is foreground, restore after); hotkeys suppressed while a game is foreground.
- Windows Terminal profile used for "Open Folder" (v2.16). "Open Folders in Tabs" (File Explorer tabs).

### 4.2 File Search
- Inline in Root Search; "Search Files" command for a details panel. Empty state = Recently Used.
- Default scope: home folder (+ Applications on mac). Extra **Search Scopes** (e.g., external drives).
- Skips hidden files; respects `.gitignore`, `.ignore`, git exclude and **`.rayignore`** (one path/glob per line; "Exclude from Index" action appends). Skips dev caches (`.npm`, `.cargo/registry`, `.codex`, `.claude` state, `.swiftpm`).
- Settings: Content Search (via Spotlight/Windows Search); Search Scopes; Ignore Patterns (`*.log, build/**`); Include Hidden Files; Use Ignore Files (on); Index Network & Removable Drives; Keep Files from Removed Volumes; Enforce Low Disk Space Block; Reset to Defaults. Launcher → "Include Files in Root Search".
- Sort folders: ⇧⌘P cycles Date Modified / Date Created / Name.
- Actions: Show Details, Quick Look, Open in Terminal (folders), Save as Quicklink, Duplicate, Share, Send to AI, Toggle Hidden Files, Index Files, Stop Indexing. AI mentions `@file-search`, `@finder`.

### 4.3 Clipboard History
- Records **text, images, files, links, emails, colors**; preserves every original format ("Paste as…"). Multi-file copies group into one entry. Encrypted on disk, never leaves the machine.
- Filter (⌘P): Text, Images, Files, Links, Emails, Colors. Left list + right detail pane with metadata.
- Actions: Paste (default), Paste as Plain Text, Paste as PNG, Copy (⌘↵), Share, **Copy Text from Image (OCR)**, **Copy Text from QR Code**, Send to AI / Attach, Edit Content, Save as Snippet, Rename (⌘E), Pin (⌘.), Delete (⌃X), Delete Entries from last 5/15/30 min/1 h/24 h, Delete All.
- Settings: Keep history 1 day / 1 week / 1 month / 3 months (free max) / 6 months / 1 year / unlimited (Pro). Text Recognition (Fast/Accurate). Disabled Applications (password managers by default). Prefer plain text. Show link visuals. Update history after action.
- **Paste Sequentially:** paste a queue of entries one by one; timeout 30 s / 1 min (default) / 3 min; optional newline after each; "Reset Paste Sequence" command.
- Ignores password-manager and transient clipboard data by default.
- "Ask Clipboard" AI extension.

### 4.4 Snippets
- Commands: Create Snippet, Search Snippets, Import, Export.
- Fields: Text (max 65K chars), Name, **Keyword** (auto-expands in any app), Tags, Organization (team).
- Keyword rules: no backticks, quotes, whitespace or delimiter punctuation. Examples: `!email`, `;;addr`, `/sig`, `$price`.
- Settings: Enable Expansion; **Expansion Mode** = Immediately / After Delimiter (keep) / After Delimiter (discard); Expand within Words (off); Override System Snippets (experimental); **Injection Delay** None…Extra Long; **Response Time** Instant…Extended; Completion Sound; Disabled Applications (password managers default); warn before delete.
- Search Snippets primary action: Paste to Active App or Copy.
- Import: JSON array `{name, text, keyword?}`; also TextExpander, aText, Espanso, PhraseExpress, Alfred, macOS Text Replacements. Duplicates (same title+content) skipped; keyword collisions imported without keyword. Export is unencrypted JSON.
- Supports dynamic placeholders (§5).

### 4.5 Quicklinks
- Saved URL / file / folder / deeplink with Name, Icon (favicon auto), Open With app, Tags. Appear in Root Search; can have alias + hotkey.
- Parameterized: `https://google.com/search?q={argument name="query"}` (named args, defaults, dropdown options).
- **Library** of templates (Google, Stack Overflow, etc.).
- **Autofill** from active browser tab or clipboard.
- **Quick Search:** select text in any app → press the quicklink hotkey → selection fills first argument.
- Settings: Show Link Previews; Prefer Existing Tabs; Pass Selected Text as Argument; warn before delete.
- Import JSON `{name, link, iconName?, openWith?}`. Raycast also creates a quicklink from a typed URL.

### 4.6 Calculator (natural language, always in Root Search)
- Layout: expression left, answer right; syntax highlighting.
- **Math:** `60 + 74`, `32% of 5`, `square root of 625`, `2 power 10`, `round(123.456, -1)`, `max(2 hours 30 min, 200 min)`, `e`, `3.3 to nearest quarter`, fractions `1.75 as improper`, `7/4 as mixed`, bases `255 to base 7` (up to 36), `10K`, `USD1K`.
- **Units:** `10ft in m`, `23C to F`, `3 teaspoon in ml`, `145 mins to timespan`, `2rem in px`, `2 inches in px at 72 ppi`, `transfer 1 TB at 100 Mbps`.
- **Science:** `speed of light in km/s`, `molar mass of C6H12O6`; strings: `first 10 characters of "hello"`.
- **Money:** currency + crypto (`5 btc in gbp`, rates refreshed in background; needs internet), `15% tip on $80`, `25% off $60 split 3`, `$1000 at 5% for 10 years compounded annually`.
- **Dates/time zones:** `monday in 3 weeks`, `days until 31 Mar`, `week 44 2026`, `5pm ldn in sf`, `time in tokyo`, `time diff Paris`, `now`, `tomorrow`.
- **Colors:** parse hex/rgb/hsl/hwb/lab/lch/oklab/oklch; convert (`#12F999 as oklch`); `tomato at 50%`; `lighten #12F999 by 10%`, `invert`, `complementary`, `mix red and blue`; WCAG contrast (`contrast #fff on #12F999` → AAA ≥7, AA ≥4.5, AA Large ≥3); nesting allowed.
- **Live data (toggleable):** Weather (`weather in London`, up to 12 h ahead), Flights (`BA1444 tomorrow`), Travel Time (`walking time to Paris`), Stocks (`$AAPL`, `25 $AAPL in EUR`, charts 1D/1W/1M/1Y).
- Keys: ↵ copy answer; ⌘↵ paste; ⌘⇧↵ swap question/answer into search; ⌥⌘C copy unformatted; ⌥⇧⌘C copy question+answer. Actions: Show History (3 months), Put Answer in Search Bar, Swap Units, Refresh Currencies.
- Decimal/grouping separators follow OS locale. REM/EM base size setting (16).

### 4.7 Window Management
- Commands: halves (left/right/top/bottom), thirds, fourths, quarters, sixths, center, maximize (also width/height only), reasonable size (60%, max 1025×900), toggle fullscreen, move up/down/left/right to edges, move window to coordinates, resize to exact W×H, restore previous, minimize, previous/next display, grid overlay, focus next/previous app window.
- **Windows virtual desktops:** Desktop 1–9 open/close/rename/move; Switch Desktops; pin window to all desktops; Auto Close Empty Desktops.
- Settings: window gap & screen gap; left/right half **cycling** (repeat press cycles ½ → ⅓ → ⅔).
- **Custom commands (Pro):** absolute or relative position/size with offsets −100%…+100%.
- **Layouts:** up to 8 windows per display; each slot can launch a quicklink/file/URL/command; Other Windows = None / Minimize / Close; Save Current Layout.
- Deeplink: `raycast://customWindowManagementCommand?name=X&position=center&absoluteWidth=500&relativeHeight=0.5&absoluteXOffset=0&absoluteYOffset=0`.

### 4.8 Navigation
- **Switch Windows:** list all open windows (matches window titles); actions: switch, minimize, close, fullscreen, hide app.
- **Search Menu Bar Items** (mac): fuzzy search of the frontmost app's menus, ranked by use.

### 4.9 Raycast Notes
- Floating always-on-top Markdown notes summoned by one hotkey (suggested ⌥N); window auto-sizes to content; unlimited notes on free plan.
- Commands: Toggle Notes, Create Note, **Create Daily Note** (date as H1), Search Notes.
- Markdown shortcuts: `#`/`##`/`###`, ``` code blocks, `>`, lists, `[]` tasks (⌘↵ toggles), `/` slash menu, `---`, `:` emoji, `==highlight==`. Format shortcuts (bold ⌘B, italic ⌘I, strike ⇧⌘S, code ⌘E, link ⌘L, H1–3 ⌥⌘1–3…).
- Images (JPG/PNG/GIF/WebP/AVIF/BMP ≤ 20 MiB), drag-reorder list items, collapsible headings.
- Pin notes (⌘0–⌘9 opens pinned), browse ⌘P, history ⌘[ / ⌘], zoom. Send note to AI (⌘J). Recently Deleted kept 60 days. Export to text/Markdown/HTML.

### 4.10 Focus
- Start session: Goal, Duration (5 min → 24 h, or no limit; natural language `until 4:30pm`, `45m`, `by friday`), Mode = Block list or Allow list, apps + websites + **categories** (social, shopping, gaming…).
- Blocks apps; blocks sites in Chrome/Firefox/Safari-family browsers **without a browser extension**; restores tabs after.
- Floating focus bar with time left; snooze a blocked item (1/3/5/10 min) or pause the session (with break durations); edit mid-session; sleep-aware; optional sound; restore terminated apps.
- Deeplinks: `raycast://focus/start?goal=…&categories=social,gaming&duration=300&mode=block`, `/toggle`, `/complete`.

### 4.11 Calendar
- My Schedule (sections: today, this week, next week, rest of month, upcoming; 3 months ahead), Create Event, Block Time, email attendees, accept/decline, copy availability.
- **Join next meeting from Root Search** (shows 2–30 min before; ↵ joins, opens native Zoom/Meet/Teams/etc.). 16 providers.
- **Auto-Join** (off by default; confirm prompt optional), camera preview, auto-transcribe via Granola. Menu-bar agenda options.

### 4.12 Emoji & Symbols
- Grid picker (6–10 columns), search by name/category/custom keywords, **AI-suggested results** when nothing matches, skin tones, Unicode symbols. Inline `:` picker inside Raycast text fields.
- Actions: paste, paste and keep open, paste/copy with skin tone, copy Unicode, pin, assign custom keywords.

### 4.13 System Commands
- **Power:** Lock, Sleep, Hibernate, Sleep Displays, Restart, Shut Down, Log Out, Screen Saver, Toggle Energy Saver.
- **Audio:** media play/pause/next/prev/seek, mute, volume up/down/set (0/25/50/75/100%), **Volume Mixer**, per-app volume/mute, input/output device switching, mic mute, camera mute.
- **Display:** Show Desktop, Toggle System Appearance (light/dark), **Auto Dark Mode** (custom times, sunrise/sunset, follow Night Light, light/dark wallpapers; pause while gaming), Toggle HDR, Toggle Night Light.
- **Files:** Open/Empty Recycle Bin, Eject All Disks, Toggle Hidden Files.
- **Apps:** Hide all except frontmost, Quit All Apps (+ except frontmost, excluded apps list), Restart Frontmost App, Dismiss Notifications.
- **Connectivity:** Wi-Fi & Bluetooth pickers and toggles, Airplane Mode.
- Windows Settings pages searchable and hotkey-able.

### 4.14 Dictation, Translator, Screenshots
- **Dictation:** dictate into any app; push-to-talk; "Dictate to AI"; Dictation Styles. Free: 2,000 words (one-time); Pro unlimited.
- **Translator (Pro):** translate text, pronunciation, custom translate commands.
- **Screenshot search:** find text in screenshots (OCR).

### 4.15 Themes & appearance
- **Theme Studio (Pro):** name, light/dark, background color **or gradient**, primary + support colors (hex/picker). Share as URL (themes.ray.so) or JSON. Separate light/dark themes; follow system appearance; "Switch Theme" command.
- Interface size; compact vs expanded; widgets.

### 4.16 Raycast MCP Server & Browser
- Raycast can act as a local **MCP server** (`http://127.0.0.1:8267/mcp`, token per app, off by default, Pro). Connect: Claude Code, Claude Desktop, Codex, Cursor, Gemini CLI, Copilot, VS Code. Exposes AI Commands, Calculator, Calendar, Clipboard, File Search, Focus, Notes, Quicklinks, Snippets, Settings, Store, Weather, etc. Snippets/Quicklinks/Notes as MCP resources.
- **Browser extension** (v2.0 of it): tab content for AI, "Browser Use" agent (Chrome/Firefox/Safari).

---

## 5. Dynamic placeholder language (shared by Snippets, Quicklinks, AI Commands)

| Placeholder | Output | Scope |
|---|---|---|
| `{clipboard}` / `{clipboard offset=1}` | latest (or Nth) clipboard text | all |
| `{snippet name="…"}` | another snippet's content (no nesting) | all |
| `{cursor}` | place caret here after insert (one per snippet) | Snippets |
| `{date}` `{time}` `{datetime}` `{day}` | `1 Jun 2022`, `3:05 pm`, `1 Jun 2022 at 6:45 pm`, `Monday` | Snippets, Quicklinks |
| `{uuid}` | random UUID | Snippets, Quicklinks |
| `{selection}` | currently selected text | AI Commands, Quicklinks |
| `{argument}` | user input field (max 3) | all |
| `{calculator}` | evaluated math expression | all |
| `{browser-tab}` | focused browser tab content (needs extension) | AI Commands |

- **Modifiers** (pipe-chained): `uppercase`, `lowercase`, `trim`, `percent-encode`, `json-stringify`, `raw` → `{clipboard | trim | uppercase}`. Quicklinks percent-encode by default; `raw` opts out.
- **Offsets:** `{date offset="+2y +5M"}`, `{time offset="+3h +30m"}`, `{day offset=-3d}`; units `m h d M y` (case-sensitive).
- **Formats:** `{date format="yyyy-MM-dd"}`, `{date format="EEEE, MMM d, yyyy"}` (Unicode/LDML patterns; quoted literals).
- **Locale:** `{date locale="fr-FR"}`, `{time locale="en-US-u-hc-h23"}`.
- **Arguments:** `{argument name="tone" default="happy" options="happy, sad, professional"}`; same name reused = same value.
- **Browser tab:** `{browser-tab format="markdown|text|html"}`, `{browser-tab selector="a.author"}`.

---

## 6. AI (paid plans)

### 6.1 Surfaces
- **Quick AI:** one hotkey; one-shot answers in the launcher; ⌘J / Ctrl+J continues in AI Chat with history, model, attachments.
- **AI Chat:** full window — history, search, pin, archive (auto-archive), rename, branch, copy, recently deleted (60 d); sidebar; ⌘1–9 jump to chats; find in chat; edit last message (↑); regenerate (⌘R); queue vs steer follow-ups; collapsible long messages; background summarization instead of truncation; "Ask User Question" multiple choice; always-on-top; background notifications; prevent sleep during runs.
- **AI Commands:** saved prompts with placeholders and their own model. Built-ins: Fix Spelling and Grammar, Improve Writing, Change Tone to Professional/Friendly, Explain This in Simple Terms, Find Bugs in Code. Output behaviour configurable (e.g., paste back). Quick Fix command.
- **Send-to-AI:** focused window, selected text, screen area, full screen, element, notes, files, clipboard items.
- **Agents:** saved instruction + model + extension sets; **Projects** (instructions, memory, working dir); **Automations** (scheduled prompts, e.g. daily 09:00); **Memory** (durable facts); **Skills** (`SKILL.md` auto-loaded); **Screen Awareness**; **Browser Use**.
- **Tools:** web search, image generation, terminal commands, AI Extensions (`@extension`), MCP servers (`@server`). Permission modes: Ask / Auto (default on paid) / Always Allow.
- **Attachments:** files, notes, clipboard items, browser tabs, web search results, focused window, selected text, screenshots (window/area/screen), calendar events. Oversized attachments → saved to file, model gets head + path.

### 6.2 Models & providers
- ~66 models: OpenAI (GPT-5.x/6.x families, GPT-OSS via Groq), Anthropic (Claude Haiku/Sonnet/Opus/Fable), Google (Gemini, Gemma), xAI (Grok), Mistral, Perplexity (Sonar), Meta, DeepSeek, Moonshot (Kimi), Z.ai (GLM), Alibaba (Qwen), Thinking Machines. Context mostly 200k.
- **Auto Model:** Lightweight / Balanced (default, ~70% fewer credits than Flagship) / Flagship.
- Per-surface default models; creativity (none→maximum); reasoning effort.
- **BYOK** (OpenAI/Anthropic/Google keys), **Bring Your Own Subscription** (Claude, ChatGPT), **Custom Providers** (`providers.yaml`, OpenRouter), **Local models via Ollama**. Paid plan required for BYOK.

### 6.3 MCP client
- Install servers via command/UI: name, icon, transport (stdio or HTTP), command+args+env (stdio), URL+headers (HTTP), OAuth (dynamic DCR+PKCE or static client id/secret/scopes), callback, custom instructions. Tokens encrypted per server. Status Running/Stopped/Error; start/stop/restart/logout/uninstall. Extensions can bundle MCP servers. "Ask <server>" commands appear in Root Search.

### 6.4 Credits
- Monthly credits: Pro 500, Plus 3,000, Max 7,500. Trial: 500 credits, 7 days. Monthly credits roll over one cycle (expire 60 days). Top-ups 500/2,500/5,000/10,000 (expire 12 months). Usage dashboard (`/usage`, tabs Today/7d/30d, by model, over time).

### 6.5 Privacy
- Local-first; synced chats encrypted; providers contractually barred from training; enterprise: prompts not logged (token counts only), custom AI gateway.

---

## 7. Extensibility

### 7.1 Extension runtime & manifest
- **TypeScript + React on Node** (bundled). Manifest = superset of `package.json`.
- Entry-point convention: command `name` → `src/<name>.tsx`; AI tools → `src/tools/<name>.ts`; widgets → `src/widgets/<name>.tsx`; model providers / resource providers → `src/<name>.ts`.
- CLI: `ray develop`, `ray build -e dist`, `ray lint`, `npx @raycast/api@latest publish`.
- Extensions without native code run on both macOS and Windows ("Nothing about an extension assumed it was running on macOS").

### 7.2 Command modes & lifecycle
| Mode | Behaviour |
|---|---|
| `view` | Default export returns a React root (List/Grid/Detail/Form). Unloaded when popped. |
| `no-view` | Async default export; runs until the promise resolves (e.g., toggle something, show HUD). |
| `menu-bar` | Returns `MenuBarExtra`; runs until `isLoading=false` (macOS only). |

- `LaunchProps`: `arguments`, `launchType` (UserInitiated | Background), `draftValues`, `fallbackText`, `launchContext`.
- **Background refresh:** manifest `interval` (`10s`, `1m`, `1h`, `1d`) for no-view/menu-bar; disabled until first user open; approximate scheduling; killed on timeout. Memory limits terminate commands.
- **Arguments:** max 3, types text | password | dropdown, received as strings.

### 7.3 UI components (declarative, React)
- **List:** filtering, `isLoading`, `isShowingDetail` (split detail pane), `navigationTitle`, `onSearchTextChange`, `onSelectionChange`, pagination `{hasMore, onLoadMore, pageSize}`, `searchBarAccessory` (List.Dropdown), `searchBarPlaceholder`, `throttle`, sections, items with icon/title/subtitle/accessories.
- **Grid:** 1–8 columns, aspect ratio, fit, inset.
- **Detail:** Markdown body + metadata panel (Label, Link, TagList, Separator).
- **Form:** TextField, PasswordField, TextArea, Checkbox, DatePicker, Dropdown, TagPicker, FilePicker; `enableDrafts`; validation errors; `Action.SubmitForm`.
- **ActionPanel / Actions:** Action, CopyToClipboard, Open, OpenInBrowser, OpenWith, ShowInFinder, Trash, Paste, Push, SubmitForm, PickDate, CreateSnippet, CreateQuicklink, ToggleQuickLook. Default shortcuts: List/Grid/Detail ↵ and ⌘↵; Form ⌘↵ and ⌘⇧↵. Sections + submenus.
- **Navigation:** `useNavigation()` → `push`, `pop`.
- **Feedback:** Toast (Animated | Success | Failure, primary/secondary actions; falls back to HUD when window closed), `confirmAlert()` → boolean, `showHUD(title, {clearRootSearch, popToRootType})`.
- **Colors:** named palette (Blue, Green, Magenta, Orange, Purple, Red, Yellow, PrimaryText, SecondaryText), `Color.Dynamic {light, dark, adjustContrast}`, raw strings. Built-in icon set + images (URL/file/asset), tint, masks.
- **MenuBarExtra:** icon, title, tooltip, items (title, subtitle, icon, shortcut, onAction left/right-click, alternate), submenus, sections.

### 7.4 Platform services for extensions
- **Preferences:** manifest-declared, types `textfield | password | checkbox | dropdown | appPicker | file | directory`; extension- or command-level; `getPreferenceValues<T>()`; `openExtensionPreferences()`.
- **LocalStorage:** encrypted KV (`getItem/setItem/removeItem/allItems/clear`), small values only.
- **Cache:** disk-backed LRU (default 10 MB), namespaces, `subscribe`.
- **OAuth:** PKCE client (redirect methods Web / App / AppURI / ClientIdMetadataDocument), token store, refresh, revocation.
- **Clipboard API**, **Window & Search Bar** API (`closeMainWindow`, `popToRoot`, `clearSearchBar`), `environment` (paths, theme, launch info), `launchCommand()` (cross-extension asks permission), `updateCommandMetadata({subtitle})`, utilities (`runPowerShellScript`, `runAppleScript`, `withCache`, `executeSQL`, `createDeeplink`).
- **AI API:** `AI.ask(prompt, {creativity, model, signal})` → Promise<string> + streaming events; requires Pro; rate limit 10/min, 100/h.
- **AI Tools:** `src/tools/<name>.ts`, default export takes one typed object (documented via JSDoc); optional `confirmation` export returns `{message, style, info, image}`; manifest `ai` key holds instructions, evals, skills, bundled MCP servers, model providers. "AI mention search" items (≤50).

### 7.5 Deeplinks
- `raycast://extensions/<owner>/<extension>/<command>?launchType=…&arguments=<urlencoded JSON>&context=<json>&fallbackText=…` (user confirms first launch).
- Built-in: `raycast://` (open), `raycast://extensions/raycast/ai/ai-chat?fallbackText=…`, `raycast://focus/start|toggle|complete`, `raycast://customWindowManagementCommand?…`. Every command has "Copy Deeplink".

### 7.6 Script Commands (lightweight extensions)
- Any script with metadata comments `# @raycast.<key>` (or `// @raycast.<key>`).
- **Required:** `schemaVersion` (1), `title`, `mode` (`fullOutput | compact | silent | inline`).
- **Optional:** `packageName`, `icon`, `iconDark`, `currentDirectoryPath`, `needsConfirmation`, `refreshTime` (inline mode, ≥10 s), `argument1..3` (JSON: `type` text|password|dropdown, `placeholder`, `optional`, `percentEncoded`, `data`), `author`, `authorURL`, `description`, `platform` (macos|windows).
- Args arrive as `$1..$3`. **Output modes:** fullOutput = terminal-like view; compact = last line in toast; silent = last line in HUD; inline = first line shown in the root item, refreshed every `refreshTime`. ANSI colors in fullOutput/inline. Non-zero exit = failure toast. Windows supports `.bat` (v2.12).

### 7.7 Store & publishing
- Store tabs: All / Recently Added / Most Popular; platform filter (macOS / Windows). Categories: Applications, Communication, Data, Documentation, Design Tools, Developer Tools, Finance, Fun, Media, News, Productivity, Security, System, Web, Other.
- Publishing: one public GitHub monorepo (`raycast/extensions`, ~24k commits). `npm run publish` opens a PR; Raycast team reviews; merge auto-publishes.
- Requirements: MIT license, 512×512 PNG icon (not default), Title Case names, description 50–155 chars, up to 6 screenshots (2000×1250), CHANGELOG.md, US English, no analytics, no opaque binaries, no Keychain access.
- **Private Store** for teams; fork extensions with settings copied.

---

## 8. Settings catalogue (v2)

- **General:** Open at Login; Show in Menu Bar/tray; Raycast Hotkey; Replace Spotlight/Start; Appearance (follow system, light/dark themes, Interface Size, Window Mode, favorites in compact); Region (location, temperature unit, currency).
- **Launcher:** Show on screen…; Pop to Root delay; Root Search Sensitivity; Search History; Customize Search (files, contacts); Fallback Commands.
- **Shortcuts:** all aliases/hotkeys; recorder; suggested hotkeys.
- **Keyboard:** Hyper Key; Escape behavior; Escape closes window; input source; Emacs/Vim bindings; page navigation keys.
- **Advanced:** Window activation behavior; Favicon provider (DuckDuckGo/Google/Raycast/None); Open Folders in Tabs (Win); **Run Accessibility Helper Elevated (Win)**; Export & Import; proxy + custom CA certs.
- **AI:** models & providers, agents, AI commands, AI extensions, projects, screen awareness, personalization (profile, memory), chat behaviour, warnings, tool permissions.
- **Extensions:** enable/disable commands; per-extension preferences; uninstall; open in store.
- Settings search (⌘F).

---

## 9. Data portability & sync

- **Export Settings & Data** → encrypted `.rayconfig` (passphrase ≥ 8 chars), 11 categories: AI chats/commands/agents, Clipboard History, Quicklinks, Snippets, Notes, Emoji history, MCP servers, Store extensions, Settings/aliases/hotkeys, Wrapped, Window layouts.
- **Scheduled exports (Pro):** daily/weekly/monthly, folder, keep latest N, skip on battery. **Weekly automatic backups** with restore.
- **Import:** checklist, cross-platform; conflict rules (same quicklink link skipped; same snippet text+keyword+name skipped).
- **Cloud Sync (Pro, beta):** AI commands/agents/chats, MCP servers, quicklinks, notes, snippets, themes, transcription styles, window layouts, extension list, some general settings. **Not synced:** clipboard history, script files, credentials, screenshots, search history.

---

## 10. Teams & Enterprise

- **Teams:** shared commands, quicklinks, snippets, AI commands, agents, skills, dictation styles; private extension store (templates: feedback form, design-system color picker, employee index); default extensions for members; invite links; roles & permissions; API keys for CI publishing.
- **Teams Free:** limits (5 shared commands, 30 quicklinks, 30 snippets, 10 AI commands, 5 agents, 5 skills, 5 dictation styles), unlimited members, no AI.
- **Enterprise:** SAML SSO, SCIM, domain capture, MDM deploy + sign-in enforcement, 2FA enforcement, IP allow-list, extension allow-list, built-in extension control, AI Control Center (org-wide toggles, provider allow-list, custom provider, own AI gateway, managed MCP servers), clipboard governance, disable sync/dictation, SOC 2 Type II, pentests, AES-256 at rest.

---

## 11. Pricing & feature gating (USD, 2026-12-10)

| Plan | Monthly | Annual (effective/mo) | AI credits/mo |
|---|---|---|---|
| Free | $0 | $0 | none (trial: 500, 7 days) |
| Pro | $10 | $96 ($8) | 500 |
| Plus ("Pro+") | $20 | $192 ($16) | 3,000 |
| Max | $50 | $480 ($40) | 7,500 |
| Teams Free | $0/user | — | none |
| Teams Pro | $15/user | $144 ($12) | 500/user |
| Teams Plus | $25/user | $240 ($20) | 3,000/user |
| Teams Max | $65/user | $624 ($52) | 7,500/user |
| Enterprise | custom, annual | — | — |

- **Free includes:** launcher, 3,000+ extensions, custom extensions & dev tooling, Quicklinks, Snippets, Calculator, Emoji, Window Management, Clipboard History (3 months), Notes (unlimited), Widgets, Focus, Calendar, File Search, iOS app, Dictation (2,000 words).
- **Paid adds:** all AI, BYOK/local/custom providers, Raycast MCP server, Cloud Sync, unlimited Dictation, Translator, clipboard history > 3 months, **custom window-management commands**, **custom themes**, scheduled exports. Higher tiers add top-tier models + more credits.
- Students: 50% off Pro.

---

## 12. Raycast for Windows — specifics

- **Available on Windows:** launcher, apps + games, file search (custom MFT indexer), clipboard history, quicklinks, snippets (expansion), calculator, window management (+ virtual desktops), Quick AI & AI Chat, Notes, Focus (websites + game blocking), Dictation, Emoji & Symbols, Calendar, screenshot search, Auto Dark Mode, Wi-Fi/Bluetooth/Energy Saver/camera-mute toggles, sound device switching, Windows Settings hotkeys, Script Commands (`.bat`), widgets, MCP server, Browser Use, Cloud Sync, extensions.
- **Not (yet) on Windows:** some Pro features ("we don't support all Pro features on Windows yet"); menu-bar features (Tidy Menu Bar, MenuBarExtra); extensions needing native mac code.
- **Windows-specific work in changelogs:** Microsoft Store app launch/focus; per-user MSI apps; Explorer hang resilience; Windows 11-style acrylic context menus & tray; Windows 10 accent tint fix; Store web apps treated as Edge (bug); extension CLI tools not finding `%LOCALAPPDATA%` (bug); foreground-game detection suppressing hotkeys (bugs in v2.13/2.14); Steam detection false positives (v2.16).
- **Default hotkey:** Windows key on a fresh install (replaces Start Menu).
- **Pricing:** launcher + extensions free; AI requires Pro.

---

## 13. iOS app (brief)

- Raycast keyboard (swipe typing, snippets expansion, quicklinks, emoji, GIF search, AI commands, translate, Quick Fix, AI dictation), home screen with favorites, AI chat (synced), Notes, widgets, Shortcuts actions, Lock Screen/Control Center controls, Action Button, share sheet. Requires iOS 18. AI Extensions not on iOS yet.

---

## 14. Changelog timeline (selected)

- **2025:** Apr — reasoning effort, free AI tier (50 msgs), iOS app; May — MCP client, Ollama local models; Jun — BYOK; Jul — chat branching, OpenRouter, Paste Sequentially, Auto Model, custom providers; Nov 20 — **Windows public beta**; Dec — Wrapped.
- **2026 (v2 betas 0.51→0.71):** redesign + new compact mode, hotkey recorder, agents, memory, skills, new File Search engine, tags for snippets/quicklinks, `{calculator}` placeholder, Theme Studio, window layouts, dictation, settings search, Focus returns, interface size, content search, edit sent messages, Cloud Sync beta, multi-modifier/single-tap hotkeys, Screen Awareness.
- **v2.0 (2026-08-25):** out of beta; Dictation and AI Chat become Pro.
- **v2.1–2.16 (Sep–Dec 2026):** inline emoji picker; custom/local providers; exact resize/move; agent rebuild + usage-based credits + BYO subscription + Projects + Automations; extensions can provide AI models; alt app names; Auto Model tiers; Paste as PNG; Send Window/Element to AI; File Search 6× faster; Restart Frontmost App; images in Notes; Dictate to AI; Calculator rebuilt; Create Contact; **Raycast MCP server**; weekly backups; **Browser Use**; Suggested Hotkeys; Alfred/Text Replacement import; Stock tracker; heading collapse in Notes; org default extensions; **Widgets**; Daily Note.

---

## 15. Contradictions / gaps in Raycast's own docs

1. Default hotkey: ⌘Space vs ⌥Space vs Windows key (Windows fresh install).
2. Configure Command ⌘, vs ⇧⌘,; Disable Command ⇧⌘D vs ⌃⇧⌘D; Move Favorite ⌘↑/↓ vs ⇧⌘↑/↓ (⌘↑/↓ is also "jump section").
3. "Pro+ $16/mo" on marketing pages = Plus annual-effective; monthly Plus is $20. "Advanced AI add-on" still referenced but superseded by Plus/Max.
4. Background refresh minimum: 1 m (manifest doc) vs 10 s (background-refresh doc).
5. `{query}` is **not** a documented placeholder; use `{argument name="query"}`.
6. Not researched: /widgets, /applications, /screenshots, /hyper-key, /auto-quit manual pages; AI sub-pages for local models/BYOK setup; macOS changelog Dec 2025–Mar 2026.

---

## 16. [ANALYSIS] Implications for Sauron (Rust, Windows-only, local-only)

### 16.1 Where Raycast is weak on Windows
- Heavy: four runtimes, 350–450 MB RAM, WebView2 per window. A native Rust app can target **< 60 MB** and sub-50 ms show time.
- Windows is a port of a mac product: some Pro features missing, hotkey/game-detection bugs, Explorer-hang workarounds.
- Key features gated behind subscriptions: themes, custom window commands, long clipboard history, BYOK/local AI.
- Cloud-first account model; Sauron is local-only by design (no accounts, no telemetry).

### 16.2 Windows API mapping
| Feature | Approach |
|---|---|
| Global hotkey | `RegisterHotKey` (via `global-hotkey` crate); `WH_KEYBOARD_LL` hook for Win-key, modifier-only, double-tap, hyper key |
| Show / focus window | `SetWindowPos`, `SetForegroundWindow` (allowed after `WM_HOTKEY`), `AttachThreadInput` fallback; position on monitor under cursor (`MonitorFromPoint`) |
| App index | Shell `FOLDERID_AppsFolder` enumeration (`IEnumShellItems`) → covers Win32 + Store/UWP; launch `shell:AppsFolder\<AppID>`; icons via `IShellItemImageFactory` |
| Games | Steam `libraryfolders.vdf` + `appmanifest_*.acf`; Epic `ProgramData\Epic\EpicGamesLauncher\Data\Manifests\*.item`; Battle.net / GOG / Xbox via registry & AppsFolder |
| File search | MFT enumeration `FSCTL_ENUM_USN_DATA` + USN journal `FSCTL_READ_USN_JOURNAL` (needs admin → helper service), or Everything SDK interop; content search via Windows Search OLE DB |
| Clipboard history | `AddClipboardFormatListener` / `WM_CLIPBOARDUPDATE`; respect `ExcludeClipboardContentFromMonitorProcessing`, `CanIncludeInClipboardHistory`, `Clipboard Viewer Ignore` formats (password managers) |
| Snippet expansion | `WH_KEYBOARD_LL` buffer + `SendInput` (backspaces + text); elevated helper for admin windows (UIPI) |
| Selected text | UI Automation `TextPattern` → fallback simulate Ctrl+C with clipboard save/restore |
| Window management | `SetWindowPos`, `DWMWA_EXTENDED_FRAME_BOUNDS` for invisible borders, `MonitorFromWindow`; virtual desktops via `winvd` (undocumented COM) |
| Calculator | `fend-core` (units, bases, natural language), custom currency handler |
| Fuzzy matching | `nucleo-matcher` (Helix's matcher; fzf-quality scoring + match indices) |
| System commands | `LockWorkStation`, `SetSuspendState`, `ExitWindowsEx`/`shutdown.exe`, `SHEmptyRecycleBinW`, Core Audio COM for volume/devices, `ms-settings:` URIs |
| Theme / dark mode | Registry `AppsUseLightTheme` / `SystemUsesLightTheme` + `WM_SETTINGCHANGE` "ImmersiveColorSet" |
| Plugins | WASM (wasmtime/extism) with declarative UI tree, and script commands (stdout protocol, Raycast-compatible metadata comments) |
| Autostart | `HKCU\Software\Microsoft\Windows\CurrentVersion\Run` |
