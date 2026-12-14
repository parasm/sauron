# sauron-launchables

Backend crate for Sauron: **Raycast-compatible Script Commands** on Windows and
**read-only discovery of installed games** (Steam, Epic, GOG, Ubisoft Connect).
UI-agnostic, no async runtime, never blocks the caller on process I/O.

```toml
[dependencies]
sauron-launchables = { path = "crates/launchables" }
```

Toolchain: Rust 1.100 stable MSVC, edition 2024, `windows = "0.62"`.
Build/test: `cargo test --manifest-path crates/launchables/Cargo.toml`.

## Modules

| Module | Purpose |
|---|---|
| `scripts` | discover, parse, run and refresh script commands |
| `ansi` | SGR colour/style parsing and stripping for script output |
| `games` | `discover_games()` across launchers, plus a Valve KeyValues (`vdf`) parser |

---

## `scripts`

### Discovery

```rust
use sauron_launchables::scripts::{discover, Discovery, ScriptCommand};

let found: Discovery = discover(&[config.script_dirs...]);   // worker thread!
for cmd in &found.commands { /* ScriptCommand */ }
for (path, why) in &found.warnings { /* show in a diagnostics view */ }
```

* Scans each folder **and one level of subfolders** for `.ps1 .bat .cmd .py .js .sh`.
  Hidden files, `.*` files, `*.template.*` files and `node_modules`/`__pycache__` are skipped.
* Metadata lives in comments within the first 60 lines: `# @raycast.title …`,
  `// …`, `REM …`, `:: …`, `-- …`, and `<# … #>` / `/* … */` blocks. `@sauron.<key>`
  overrides `@raycast.<key>`; keys are case-insensitive.
* Required: `title`, `mode` (`fullOutput | compact | silent | inline`). Missing/invalid
  → a `warnings` entry (`skipped: missing required key \`title\``), never a silent drop.
  Missing `schemaVersion` is a warning; `schemaVersion` ≠ 1 is an error.
* Optional: `packageName`, `icon`, `iconDark` (emoji / relative or absolute path / URL →
  `ScriptIcon::{Emoji, File, Url}`), `currentDirectoryPath` (`~`, `%VAR%`, `$VAR`,
  relative to the script), `needsConfirmation`, `refreshTime` (`10s 5m 1h 1d`, min 10 s,
  inline only), `argument1..3` (JSON), `author`, `authorURL`, `description`,
  `platform` (scripts not listing Windows are excluded quietly).
* `ScriptCommand.id` is `script:<fnv1a64 of lower-cased absolute path>` — stable across
  runs and Rust versions; safe to persist for frecency/aliases/hotkeys.
* Files decoded with UTF-8/UTF-16 BOM awareness.

```rust
pub struct ScriptCommand {
    pub id: String, pub path: PathBuf, pub title: String, pub mode: OutputMode,
    pub package_name: Option<String>, pub icon: Option<ScriptIcon>, pub icon_dark: Option<ScriptIcon>,
    pub description: Option<String>, pub author: Option<String>, pub author_url: Option<String>,
    pub arguments: Vec<ScriptArgument>, pub needs_confirmation: bool,
    pub refresh_time: Option<Duration>, pub current_dir: Option<PathBuf>, pub interpreter: Interpreter,
}
pub struct ScriptArgument { pub kind: ArgumentKind /* Text|Password|Dropdown */, pub placeholder: String,
                            pub optional: bool, pub percent_encoded: bool, pub data: Vec<DropdownOption> }
```

Helpers: `working_dir()`, `effective_mode()` (inline without `refreshTime` → compact),
`auto_refreshes()`, `has_required_arguments()`.

### Running

```rust
use sauron_launchables::scripts::{run, RunOptions, RunHandle, RunResult};

let handle: RunHandle = run(&cmd, &["value for $1".into()], RunOptions::new()
    .timeout(Duration::from_secs(60))
    .env("FOO", "bar")
    .notify(Arc::new(move || ctx.request_repaint())))?;   // returns immediately

// Each frame / tick:
if let Some(result) = handle.try_result() { ... }
// or handle.wait_timeout(d) / handle.wait(); handle.cancel(); handle.is_running(); handle.pid()
```

* Interpreters: `.ps1` → `pwsh.exe` if on PATH else `powershell.exe`
  (`-NoProfile -NonInteractive -ExecutionPolicy Bypass -File`); `.bat/.cmd` → `cmd.exe /d /c`;
  `.py` → `py -3` else `python`; `.js` → `node`; `.sh` → Git for Windows `bash.exe`
  (registry `HKLM\SOFTWARE\GitForWindows\InstallPath`, Git on PATH, default folders)
  else `wsl.exe --exec bash /mnt/c/…`. A missing interpreter is `RunError::Interpreter`.
* `PATH` is re-read from the registry (cached 30 s) so tools installed after Sauron started are found.
* The process starts **suspended** with `CREATE_NO_WINDOW`, is put in a **Job Object**
  (`KILL_ON_JOB_CLOSE`), then resumed, so `cancel()`/timeout kill the entire tree and
  nothing survives a Sauron crash. After a *normal* exit the kill flag is cleared, so
  apps a script opened on purpose (`Start-Process notepad`, `start https://…`) keep running.
* Working dir = `currentDirectoryPath` (if it exists) else the script's folder.
  Env gets `SAURON_SCRIPT_ID`. stdin is closed.
* Arguments are passed positionally (`$1..$3`, `%1..%3`, `$args`). `percentEncoded` values
  are encoded like `encodeURIComponent`. An empty required argument is
  `RunError::MissingArgument(i)` before anything spawns; trailing empty optionals are dropped.
* stdout/stderr are captured up to **1 MB each** (`OUTPUT_LIMIT`, `*_truncated` flags),
  decoded as UTF-8 or, when invalid, via the OEM code page (what `cmd.exe`/PowerShell 5.1 emit).
* `RunResult { exit_code: Option<i32>, stdout, stderr, duration, timed_out, cancelled, … }`
  with `success()`, `first_line()`, `last_line()` (non-empty, ANSI-stripped),
  `first_raw_line()` (ANSI kept, for colouring), `error_line()`.

### Inline refresh

```rust
let refresher = InlineRefresher::new(RefresherOptions::default());
refresher.set_commands(found.commands.clone());        // keeps inline + refreshTime ones
// per frame:
if refresher.generation() != last_seen { last_seen = ...; repaint }
if let Some(out) = refresher.get(&cmd.id) { row.subtitle = out.text /* out.ok, out.raw */ }
refresher.refresh(&cmd.id);                            // after the user ran it manually
```

One owned thread; scripts run once immediately and then every `refreshTime`
(clamped to ≥ 10 s). `stop()` (also on drop) cancels in-flight scripts.

### `ansi`

`ansi::parse(&str) -> Vec<Span { text, fg, bg, bold, dim, italic, underline }>` and
`ansi::strip(&str)`. Supports SGR 0/1/2/3/4/22/23/24/39/49, 30–37/90–97 (+40–47/100–107),
`38;5;n`/`48;5;n` (xterm-256, `xterm_256(n)`), `38;2;r;g;b`, colon forms; drops all other
CSI/OSC/DCS sequences.

---

## `games`

```rust
use sauron_launchables::games::{discover_games, discover_games_detailed, Game, Launcher};

let games: Vec<Game> = discover_games();              // worker thread; ~2–50 ms typical
let detail = discover_games_detailed();               // + per-launcher LauncherReport
```

```rust
pub struct Game {
    pub id: String,            // "steam:570", "epic:<AppName>", "gog:<id>", "ubisoft:<id>"
    pub name: String,
    pub launcher: Launcher,    // Steam | Epic | Gog | Ubisoft  (display_name(), id_prefix())
    pub launch: String,        // protocol URL or exe path → ShellExecute("open", launch)
    pub install_dir: Option<PathBuf>,
    pub exe: Option<PathBuf>,  // None for Steam
    pub icon: Option<PathBuf>, // Steam librarycache jpg, or the exe (extract its icon)
}
```

| Launcher | Source (read-only) | Launch |
|---|---|---|
| Steam | `HKCU\Software\Valve\Steam\SteamPath` → `steamapps\libraryfolders.vdf` (old + new layout) → `appmanifest_*.acf` (`StateFlags & 4`), denylist for redistributables/Proton/runtimes/soundtracks/servers | `steam://rungameid/<appid>` |
| Epic | `%ProgramData%\Epic\EpicGamesLauncher\Data\Manifests\*.item` (skips DLC via `MainGameAppName`, `bIsApplication=false`, incomplete installs) | `com.epicgames.launcher://apps/<ns>%3A<item>%3A<app>?action=launch&silent=true` |
| GOG | `HKLM\SOFTWARE\WOW6432Node\GOG.com\Games\<id>` (`gameName`, `exe`, `path`; `dependsOn` = DLC) | `goggalaxy://openGameView/<id>` when Galaxy is installed, else the exe |
| Ubisoft (best effort) | `HKLM\…\Ubisoft\Launcher\Installs\<id>\InstallDir` + `Uninstall\Uplay Install <id>\DisplayName/DisplayIcon` | `uplay://launch/<id>/0` |

Each launcher runs on its own scoped thread and is failure-tolerant; problems land in
`LauncherReport.warnings`. `games::vdf::parse` is a general Valve KeyValues parser.

---

## Integration notes for the app

* **Root items**: one result per `ScriptCommand` (title, `package_name` or folder as
  subtitle, icon from `ScriptIcon`; use `icon_dark` in dark themes). Inline scripts show
  `InlineRefresher::get(id).text` as the subtitle/accessory (colour it via `ansi::parse(raw)`).
* **Arguments**: when `arguments` is non-empty, show up to three fields in the search bar
  (`placeholder`, `Password` masked, `Dropdown` from `data`). Enter runs when all
  non-optional fields are filled. Pass the values in order to `run`.
* **Confirmation**: honour `needs_confirmation` with a dialog before `run`.
* **Output modes** (`effective_mode()`): `FullOutput` → push a terminal-like view that
  streams `RunResult.stdout` through `ansi::parse`; `Compact` → toast with `last_line()`;
  `Silent` → close the window, HUD with `last_line()`; `Inline` → nothing to show on Enter
  beyond refreshing the cached line (`refresher.refresh(id)`). Non-zero exit / timeout →
  failure toast with `error_line()`.
* **Threads**: `discover` and `discover_games` do file/registry I/O — run them on the
  indexing worker. `run` and the refresher are already non-blocking; poll `try_result()`
  on the UI thread or use the `notify` callback to request a repaint.
* **Games**: each `Game` is a launchable item: `platform::shell::open(&game.launch)`.
  Offer "Open install folder" (`install_dir`) and "Copy launch URL". Icons: load the Steam
  jpg directly; for others extract the exe's icon with the existing shell icon path.
* `Game.id` and `ScriptCommand.id` are stable; key frecency on them.

## Known limitations

* `cmd.exe` argument quoting: `%1..%3` keep their surrounding quotes and cannot carry
  `&`, `|`, `<`, `>` safely (cmd parses the whole line). PowerShell/Python/Node are fine.
* `.sh` via WSL cannot run from UNC paths; Git Bash is preferred when installed.
* Steam gives no exe (would need the binary `appinfo.vdf`); `install_dir` is provided.
* EA app, Battle.net and Xbox/Store games are not discovered (no reliable read-only
  source: EA stores no per-game registry, Battle.net's `product.db` is protobuf; Store
  games are already covered by the AppsFolder provider).
* Inline refresh runs all due scripts concurrently; a script slower than its
  `refreshTime` is killed at the interval.
