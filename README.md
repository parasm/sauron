<h1 align="center">Sauron</h1>

<p align="center">
  <strong>A keyboard-first launcher for Windows and macOS, written in Rust, watched over by the Eye.</strong><br>
  Press <kbd>Alt</kbd>+<kbd>Space</kbd> (<kbd>⌥</kbd> <kbd>Space</kbd> on a Mac). The Eye opens in the middle of your screen; the search bar lies across its gaze.
</p>

<p align="center">
  <img src="docs/screenshots/hero.jpg" width="820" alt="The Eye of Sauron with the search bar across it, a Now Playing card and CPU/RAM/GPU graphs underneath">
</p>

<p align="center">
  Raycast and Alfred for Windows, with its own twists: an animated Eye in <code>#2c3e50</code> steel instead of the usual orange,
  six colour schemes, automations, gaming controls, and nothing that ever leaves your machine.<br>
  <em>Local-only. No accounts, no telemetry, no cloud. One binary, no admin rights.</em>
</p>

---

## Contents

- [At a glance](#at-a-glance)
- [The launcher](#the-launcher) · [Under the Eye](#under-the-eye)
- [Clipboard History](#clipboard-history) · [Snippets](#snippets) · [Script commands](#script-commands)
- [Files, windows, desktops and games](#files-windows-desktops-and-games)
- [AI, with your own key](#ai-with-your-own-key)
- [Automations](#automations) · [Gaming](#gaming) · [Performance](#performance)
- [Make it yours](#make-it-yours) · [Keys](#keys) · [On a Mac](#on-a-mac) · [Install](#install)
- [Privacy and safety](#privacy-and-safety) · [Develop](#develop) · [Docs](#docs)

## At a glance

| | |
|---|---|
| **Launch anything** | Desktop and Store apps, Windows Settings pages, system commands, files, games from Steam / Epic / GOG / Ubisoft. Fuzzy search that learns what you pick. |
| **Calculate** | `12 ft in m`, `2^32`, `15% of 80`, `0xff to decimal`, dates and currencies-free unit maths, offline. |
| **Quicklinks** | `yt lord of the rings`, `gh egui`, `wiki mordor` and your own `{argument}` URLs; web-search fallbacks when nothing matches. |
| **Now Playing + stats** | Control Spotify, browsers or any player from under the Eye; live CPU / RAM / GPU graphs (click them for the Performance view). |
| **Clipboard History** | Text, links, colours, images and files; encrypted on disk; searchable with a preview; Enter pastes into the window you came from. |
| **Snippets** | Reusable text with `{date}`, `{clipboard}`, `{cursor}`, `{argument}` placeholders; `;sig`-style keywords expand wherever you type. |
| **Scripts** | Drop a `.ps1` / `.py` / `.js` / `.bat` / `.sh` with Raycast-style `@raycast.title` comments into a folder and it's a command, arguments included. |
| **Windows** | Jump to any window; snap the one you came from to halves, thirds, quarters, next display; switch virtual desktops. |
| **AI** | Ask anything, chat, or run "Fix Spelling", "Improve Writing", "Summarize" on your selection. Anthropic, OpenAI, OpenRouter or local Ollama; your key, your traffic. |
| **Automations** | Shortcuts-style trigger + steps with drag-to-reorder and If / otherwise: "when Steam starts → night mode if it's evening → close background apps". |
| **Gaming** | Night Mode (gamma, any monitor), Close Background Apps with a preview and whitelist, mouse speed profiles, hardware brightness. |
| **Performance** | Which programs use the most CPU, memory and GPU, grouped like Task Manager, with End Task. |
| **Personalise** | <kbd>Ctrl</kbd>+<kbd>K</kbd> on any result: favourite it, give it an alias, a global hotkey or a `sauron://` deeplink. Six colour schemes, every colour editable. |

## The launcher

Type. Results mix applications, Windows Settings pages, system commands, your quicklinks, files, games and
automations; the ranking learns from what you pick (frecency), and an exact alias always wins.

<p align="center"><img src="docs/screenshots/search.jpg" width="820" alt="Searching for 'note' shows Notepad, Sticky Notes, OneNote and a Windows Settings page"></p>

- **Apps**: desktop and Microsoft Store apps with their real icons, indexed in the background. <kbd>Ctrl</kbd>+<kbd>↵</kbd> runs as administrator.
- **Settings and system**: every `ms-settings:` page, plus Lock, Sleep, Restart / Shut down (with confirmation), Empty Recycle Bin, Toggle Dark Mode…
- **Calculator**: natural maths and unit conversion, inline. <kbd>↵</kbd> copies the answer, <kbd>Ctrl</kbd>+<kbd>↵</kbd> the equation.
- **Quicklinks**: `g rust borrow checker` searches Google; add your own with `{argument}` in the URL (Settings → Quicklinks).
  <kbd>Tab</kbd> autocompletes and starts a quicklink search. When nothing matches, the fallbacks (Google, YouTube, Wikipedia by default) take the query.
- **Paths and URLs**: type `C:\Users` or `example.org` and open it.

<p align="center"><img src="docs/screenshots/calculator.jpg" width="820" alt="12 ft in m = 3.6576 m, inline in the results"></p>

Every result has an action panel on <kbd>Ctrl</kbd>+<kbd>K</kbd>: the primary action, Add to Favorites, Change Alias…,
Set Hotkey… (a global shortcut that runs *this* item from anywhere), Copy Deeplink (`sauron://run/<id>`, usable from
shortcut files, Stream Deck-style tools or other apps).

<p align="center"><img src="docs/screenshots/actions.jpg" width="820" alt="The action panel for Lock Screen: Add to Favorites, Change Alias, Set Hotkey, Copy Deeplink"></p>

## Under the Eye

Two optional cards sit below the Eye until you start typing (Settings → Widgets):

- **Now Playing** reads the Windows media session, so it works with Spotify, browsers, VLC, Groove… Previous / play-pause / next, mute and a volume slider, with album art when the player provides it. The same controls have global shortcuts (<kbd>Ctrl</kbd>+<kbd>Alt</kbd>+<kbd>Space</kbd> / <kbd>→</kbd> / <kbd>←</kbd> / <kbd>↑</kbd> / <kbd>↓</kbd> / <kbd>M</kbd>).
- **System stats**: a minute of CPU, memory and GPU history (GPU via the same counters Task Manager uses). Click the card to open [Performance](#performance).

## Clipboard History

Everything you copy is kept: text, links, hex colours (with a swatch), images (with thumbnails) and files. It's
searchable, each entry has a preview pane with type / source app / time / size, and <kbd>↵</kbd> pastes straight into
the window you came from (<kbd>Ctrl</kbd>+<kbd>↵</kbd> only copies). Pin what you want to keep, paste as plain text,
filter by type, delete one entry, the last hour, or everything but the pinned.

<p align="center"><img src="docs/screenshots/clipboard.jpg" width="820" alt="Clipboard History with text, a path, a URL and a colour swatch, and a preview pane"></p>

The history is encrypted on disk with a key in Windows Credential Manager, password managers are skipped by default
(1Password, KeePass, Bitwarden, Dashlane, LastPass, Enpass; add your own), and entries age out after 90 days unless pinned.

## Snippets

Reusable text with placeholders. Give a snippet a keyword like `;sig` and it expands **wherever you type**, in any app;
or open the Snippets view and paste one by name.

<p align="center"><img src="docs/screenshots/snippets.jpg" width="820" alt="The Snippets view: an email signature, today's date, meeting notes, a shrug and a code-block wrapper"></p>

Placeholders: `{date}`, `{time}`, `{datetime}`, `{day}` (with `format=` and `offset=`), `{clipboard}`, `{selection}`,
`{cursor}` (where the caret ends up), `{uuid}`, `{argument name="…"}` (asked for when you paste) and
`{snippet name="…"}` (nest another). Edit snippets in Settings → Snippets; import your Raycast snippets from JSON.

## Script commands

Any `.ps1`, `.bat`, `.cmd`, `.py`, `.js` or `.sh` file in `%APPDATA%\Sauron\scripts` (or the folders you choose) with
Raycast-style metadata comments becomes a command; Raycast script commands run unchanged.

```powershell
# @raycast.schemaVersion 1
# @raycast.title Fortune
# @raycast.mode fullOutput        # fullOutput | compact | silent | inline
# @raycast.icon 🔮
# @raycast.argument1 {"type":"text","placeholder":"your name","optional":true}
# @raycast.refreshTime 5m         # inline scripts re-run on a timer and show their output in the result row
```

Arguments are asked for in the Eye, output modes behave like Raycast's (a scrollable output view, a toast, silent, or
inline in the result row), and a sample `hello.ps1` is created on first run.

<p align="center"><img src="docs/screenshots/script-output.jpg" width="820" alt="A script's output shown in the Eye"></p>

<p align="center"><img src="docs/screenshots/script-args.jpg" width="820" alt="A script with an argument asks for it before running"></p>

## Files, windows, desktops and games

- **Search Files**: your user folders are indexed in the background (names only; files are never opened), fuzzy name
  search answers in under a millisecond, recent files come first, and matching files show up in the main search too.
  Enter opens, with Show in Explorer, Copy Path, Copy Name and Open Terminal Here as actions. Add roots, ignores and
  hidden-file rules in Settings → Features.
- **Switch Windows**: every open window, searchable by title and app; Enter brings it to the front.
- **Window layouts** for the window you came from: Left / Right / Top / Bottom Half, thirds, quarters, fourths,
  Maximize, Almost Maximize, Center, Reasonable Size, Next / Previous Display, Restore. Repeating Left Half cycles
  ½ → ⅔ → ⅓. Give them hotkeys for Raycast-style snapping; set a gap in Settings → Features.
- **Virtual desktops**: next, previous, new, close.
- **Games**: Steam, Epic, GOG and Ubisoft libraries appear as results; Enter launches through the store.

## AI, with your own key

Type any question and pick **Ask AI**, open **AI Chat**, or run an AI command on the text you had selected in the
previous window: Fix Spelling and Grammar, Improve Writing, Change Tone (professional / friendly), Explain This in Simple
Terms, Summarize, Find Bugs in Code, Translate to English. Commands either paste the result back in place or show it in a chat.

<p align="center"><img src="docs/screenshots/ai-chat.jpg" width="820" alt="AI Chat with a pinned conversation and a welcome message"></p>

Providers: Anthropic, OpenAI, OpenRouter, or a local Ollama. The key lives in Windows Credential Manager (never in a
config file), requests go straight to the provider, answers stream in, and chats are saved locally and pinnable.

## Automations

Settings → Automations is a small Shortcuts / Alfred-workflow editor: a **trigger** plus an ordered list of **steps**,
dragged into order, with inline parameters and nested **If / otherwise** blocks. Every automation is also a command in
the Eye, so it can have an alias, a hotkey or a deeplink.

<p align="center"><img src="docs/screenshots/automations.jpg" width="820" alt="The automation editor: 'Game time' runs when steam.exe starts, with an If block for evenings"></p>

| Triggers | Steps |
|---|---|
| Run it manually (alias / hotkey / deeplink) | Launch an app · Open a URL, file or folder · Run any Sauron command by title |
| At a time, on chosen weekdays | Wait · Type text (with snippet placeholders) · Set volume · Show a message |
| Every N minutes | If *time is between* / *day is* / *app running* / *not running* → then / otherwise · Stop |
| When an app starts / quits | Close background apps (with an extra keep-list) · Night mode · Mouse profile |
| When Sauron starts · When an app goes fullscreen | |

The scheduler polls every 5 seconds, tolerates sleep/wake for timed triggers, and records each run's result.

## Gaming

<p align="center"><img src="docs/screenshots/gaming-settings.jpg" width="820" alt="Settings → Gaming: whitelist, night mode sliders, mouse profile"></p>

- **Night Mode** dims and warms every screen by gamma ramp, so it works on any monitor and any GPU, and is re-applied
  every few seconds so a game switching display mode doesn't drop it. Optionally lowers hardware brightness too
  (laptop panels via WMI, external monitors via DDC/CI). Windows' default gamma range refuses to go below 50 %; the
  settings say so, and `GdiICMGammaRange` lifts the limit if you want more.
- **Close Background Apps** shows exactly what would happen before anything does: apps to close, grouped by
  executable, and apps kept with the reason (whitelisted, in the foreground, helper of a windowed app). Apps with a
  window are only *asked* to close, so an unsaved document gets its Save dialog; windowless helpers are terminated
  after two seconds. Windows components, drivers, elevated processes, the app in front (and the launcher that
  started it) and Sauron itself are never touched.
- **Mouse: Gaming Profile / Restore** switch pointer speed and "Enhance pointer precision" for the session (speed 10
  with precision off is raw 1:1 input) and are restored when Sauron quits. Hardware DPI stays with your mouse's software.
- **Brightness 25 / 50 / 75 / 100 %** commands drive hardware brightness on every monitor that supports it.

<p align="center"><img src="docs/screenshots/close-apps.jpg" width="820" alt="Close Background Apps preview: 7 apps to close, grouped, with sizes and a detail pane"></p>

## Performance

A simple Task Manager: programs grouped by executable, sorted by CPU, memory or GPU, with a filter, system totals and
End Task for anything that isn't a system process. Sampling only runs while the view is open.

<p align="center"><img src="docs/screenshots/performance.jpg" width="820" alt="Performance view sorted by CPU with a detail pane of bars and system totals"></p>

## Make it yours

**Colour schemes.** Six presets, every colour editable live, and a Copy / Paste theme button pair for sharing.
The Eye itself can animate, follow your cursor, throw sparks, and glow more or less.

<p align="center"><img src="docs/screenshots/appearance.jpg" width="820" alt="Settings → Appearance with the six colour schemes and Eye options"></p>

<table align="center">
  <tr>
    <td align="center"><img src="docs/screenshots/preset-ember.jpg" width="270" alt="Barad-dûr Ember"><br><sub>Barad-dûr Ember</sub></td>
    <td align="center"><img src="docs/screenshots/preset-lorien.jpg" width="270" alt="Lórien Silver"><br><sub>Lórien Silver</sub></td>
    <td align="center"><img src="docs/screenshots/preset-shire.jpg" width="270" alt="Shire Meadow"><br><sub>Shire Meadow</sub></td>
  </tr>
  <tr>
    <td align="center"><img src="docs/screenshots/preset-nazgul.jpg" width="270" alt="Nazgûl Night"><br><sub>Nazgûl Night</sub></td>
    <td align="center"><img src="docs/screenshots/preset-palantir.jpg" width="270" alt="Palantír Abyss"><br><sub>Palantír Abyss</sub></td>
    <td align="center"><img src="docs/screenshots/hero.jpg" width="270" alt="Midnight Steel"><br><sub>Midnight Steel (default)</sub></td>
  </tr>
</table>

**Shortcuts.** Every global shortcut is re-bindable by pressing the new keys; any app, command, quicklink or automation
can get its own.

<p align="center"><img src="docs/screenshots/shortcuts.jpg" width="820" alt="Settings → Shortcuts: global shortcuts with key recorders"></p>

**Eye artwork.** Drop your own `aura.png`, `iris.png` and `pupil.png` into `%APPDATA%\Sauron\assets\eye\` and the
Eye is drawn with them (the procedural Eye is the fallback). See `docs/DESIGN.md` for the spec.

**Config.** Everything lives in `%APPDATA%\Sauron\config.toml`, editable by hand (Sauron: Open Config File) or through
Settings; `automations.json`, `frecency.json`, snippets and the clipboard store sit beside it.

## Keys

| Where | Keys | Does |
|---|---|---|
| Anywhere | <kbd>Alt</kbd>+<kbd>Space</kbd> | Summon / dismiss the Eye |
| Anywhere | <kbd>Ctrl</kbd>+<kbd>Alt</kbd>+<kbd>,</kbd> | Settings |
| Anywhere | <kbd>Ctrl</kbd>+<kbd>Alt</kbd>+<kbd>Space</kbd> / <kbd>→</kbd> / <kbd>←</kbd> | Play-pause / next / previous |
| Anywhere | <kbd>Ctrl</kbd>+<kbd>Alt</kbd>+<kbd>↑</kbd> / <kbd>↓</kbd> / <kbd>M</kbd> | Volume up / down / mute |
| In the Eye | <kbd>↵</kbd> / <kbd>Ctrl</kbd>+<kbd>↵</kbd> | Run / secondary action |
| In the Eye | <kbd>Ctrl</kbd>+<kbd>K</kbd> | All actions for the selection |
| In the Eye | <kbd>Ctrl</kbd>+<kbd>,</kbd> | Settings |
| In the Eye | <kbd>Tab</kbd> | Autocomplete / start a quicklink search |
| In the Eye | <kbd>↑</kbd> on an empty bar | Previous searches |
| In the Eye | <kbd>Esc</kbd> | Back / close |

All global shortcuts can be changed in Settings → Shortcuts. On a Mac, use <kbd>⌘</kbd> for <kbd>Ctrl</kbd> inside the
Eye and <kbd>⌥</kbd> for <kbd>Alt</kbd>; the global shortcuts keep <kbd>⌃</kbd>. Two differ: play-pause is
<kbd>⌃</kbd><kbd>⌥</kbd><kbd>P</kbd>, because macOS switches keyboard layouts with <kbd>⌃</kbd><kbd>⌥</kbd><kbd>Space</kbd>, and
<kbd>⌘</kbd><kbd>Q</kbd> or <kbd>⌘</kbd><kbd>W</kbd> close the Eye but leave Sauron running (quit it from the menu bar).

## On a Mac

The rest of this page describes Sauron on Windows. On macOS it is the same app with the same features, built on
macOS's own services. What is different:

| | On macOS |
|---|---|
| **Where it lives** | In the menu bar. Settings → General → Show Sauron in the Dock puts it there and in the <kbd>⌘</kbd><kbd>Tab</kbd> switcher too. |
| **Data** | `~/Library/Application Support/Sauron` instead of `%APPDATA%\Sauron`. API keys and the clipboard history's key are in your Keychain. |
| **App names** | Where Windows wants `steam.exe`, write `Steam` (or a bundle identifier such as `com.valvesoftware.steam`). |
| **Now Playing** | Shows Spotify and Music; the buttons and shortcuts work with other players too once Accessibility is allowed. For Spotify you see its icon instead of the cover, which would have to come from the internet. |
| **Scripts** | `.sh`, `.py`, `.js`, `.rb`, `.swift`, `.applescript`, and files without an extension that start with `#!`. |
| **Desktops** | Next and Previous Desktop. macOS has no way for apps to add or remove one. |
| **Games** | Steam and Epic. Games on external or network disks are only listed if you turn that on in Settings → Gaming, since macOS asks before an app may look there. |
| **Close Background Apps** | Only ever *asks* apps to quit. Apps that come with macOS, menu bar apps, terminals and what runs in them are left alone. |
| **Brightness** | The built-in display and Apple's own. Night Mode works on every screen. |

### Permissions

Sauron asks for nothing when it starts. macOS asks when you use something that needs a permission, and
Settings → General shows where you stand.

| Permission | What needs it |
|---|---|
| Accessibility | Pasting into the app you came from, snippet keywords, AI commands on selected text, window layouts, closing and minimizing windows, play and skip keys for players other than Spotify and Music |
| Files & Folders | Searching Desktop, Documents, Downloads and iCloud Drive. Search Files offers to include them |
| Automation | The track in Spotify or Music, Empty Trash, Restart, Shut Down, Log Out, Toggle Dark Mode |
| Screen Recording | Not needed. With it, Switch Windows also shows the titles of windows on other desktops |

## Install

### Windows

Windows 10 21H2+ / 11, x64. No admin rights needed, no runtime to install: Sauron is a single ~14 MB exe.

**From a package** (`Sauron-<version>-win-x64.zip`): unzip anywhere and run `sauron.exe`, that's the portable way.
For a Start menu entry and launch at login, run `install.ps1` from the unzipped folder:

```powershell
powershell -ExecutionPolicy Bypass -File .\install.ps1 -Autostart   # copy to %LOCALAPPDATA%\Programs\Sauron, launch at login, start now
powershell -ExecutionPolicy Bypass -File .\install.ps1 -Uninstall   # remove (settings in %APPDATA%\Sauron are kept)
```

**From source** (needs Rust stable, MSVC toolchain):

```powershell
.\scripts\install.ps1 -Autostart   # build, install to %LOCALAPPDATA%\Programs\Sauron, launch at login, start now
.\scripts\install.ps1              # rebuild/update the installed copy (keeps your autostart choice)
.\scripts\package.ps1              # build and pack dist\Sauron-<version>-win-x64.zip (+ SHA256SUMS.txt), then update the installed copy if there is one (-NoInstall to skip)
```

While running, Sauron sits in the **taskbar** (click its button, Alt+Tab to it, or press Win+<n> to summon the Eye)
and in the **tray**. "Launch at login" and "Show in taskbar" can be toggled from the tray menu or Settings → General.
Only one Sauron runs at a time; summoning a second one just opens the first.

### macOS

macOS 13 or later. Build it on the Mac you want to use it on (needs Rust stable and Xcode's command line tools,
`xcode-select --install`):

```sh
scripts/install.sh               # build, install to /Applications, start in the menu bar
scripts/install.sh --uninstall   # remove (settings are kept)
scripts/package.sh               # only build dist/Sauron.app and a zip of it
```

Turn on "Launch Sauron at login" in Settings → General or the menu bar menu.

If <kbd>⌥</kbd> <kbd>Space</kbd> is taken by another launcher (it is Alfred's default too), change it in one of the two.

**Updating.** Without a code signing certificate the app is signed *ad hoc*, and macOS takes every new build for a
different app: allow Accessibility again after an update, and choose Always Allow when macOS asks about Sauron's
Keychain items. With a certificate in your Keychain (a free one from Xcode, or a self-signed one for code signing)
that happens only once: `SAURON_SIGN_IDENTITY="name of the certificate" scripts/install.sh`.

## Privacy and safety

- Nothing leaves your machine except the AI requests you send, which go directly to the provider you chose with your own key.
- No accounts, no telemetry, no update checks, no background network traffic.
- Clipboard history is encrypted at rest; API keys live in Windows Credential Manager or your Mac's Keychain; password managers are excluded from the history.
- File search indexes names, never contents, and never opens files.
- The gaming tools never close Windows components, drivers, elevated processes, the app in front, or Sauron; gamma, brightness and mouse changes are undone when Sauron quits.

## Develop

```powershell
cargo run --release              # shows the Eye on start
cargo run --release -- --hidden  # start silently (what "Launch at login" uses)
cargo test                       # the app; each crate under crates/ has its own suite
cargo test --manifest-path crates\gaming\Cargo.toml
```

Quit the installed copy first (tray → Quit) if you want to test hotkeys with a dev build; only one Sauron runs at a time.
Point `$env:APPDATA` (on macOS `SAURON_DATA_DIR`) at a scratch folder to run a dev build beside the installed copy (the
single-instance lock and all data are per data folder).

**Two systems, one codebase.** `docs/MACOS.md` explains how the macOS half is built. From a Mac, `scripts/check-windows.sh`
type-checks the Windows build, so that work on one side can't quietly break the other.

**Dev flags**: `--query <text>`, `--settings`, `--tab <name>`, `--preset <name>`,
`--view <ai|clipboard|snippets|windows|files|performance|closeapps>`, `--ask <question>`, `--run "<command title>"`,
`--actions` (open the action panel), `--pin` (don't auto-hide), `--demo` (no global hotkeys; made-up Now Playing,
stats, clipboard, snippets and process data instead of anything from your machine), and
`--snapshot <file.png>` (save Sauron's own rendered frame over a neutral backdrop, then quit). The screenshots on this
page are `--demo --snapshot` renders: the app only ever captures its own frame, never your desktop.
`--write-icon assets\sauron.ico` regenerates the icon that `build.rs` embeds in the exe along with the version block.

**Layout**: the app lives in `src/` (`app.rs` launcher state and drawing, `eye.rs` the Eye, `views/` pushed views,
`providers/` result sources, `platform/` the glue to Windows and macOS, `automation/` the workflow engine, `settings.rs`, `theme.rs`).
Each big feature is a standalone crate under `crates/` with its own tests and README describing its API:
`ai`, `clipboard`, `desktop` (windows, layouts, virtual desktops), `files`, `gaming`, `launchables` (scripts and game
libraries), `snippets`. What they share on macOS is in `crates/mac`.

**Stack**: [eframe/egui](https://github.com/emilk/egui) (glow), [windows-rs](https://github.com/microsoft/windows-rs),
[objc2](https://github.com/madsmtm/objc2) on macOS,
global-hotkey, tray-icon, nucleo-matcher (fuzzy search), fend-core (calculator), arboard, serde / toml.

## Docs

- `docs/DESIGN.md`: the palette (#2c3e50 Eye), layout, motion and Eye artwork spec.
- `docs/ROADMAP.md`: architecture, milestones and what's still open.
- `docs/MACOS.md`: how the macOS version is built, its conventions, and what it can't do.
- `docs/research/raycast-research.md` and `docs/research/alfred-and-apple-automation.md`: the research behind the
  feature set, written to be readable by people and LLMs alike.
