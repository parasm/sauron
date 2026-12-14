# sauron-gaming

Gaming-friendly system controls for the Sauron launcher: a 1:1 mouse profile, "close
background apps" with a protected list, hardware brightness, software dimming / night tint,
and fullscreen-game detection. Windows 10 21H2+ / 11, per-user, no admin, no UI
dependencies. Standalone crate (not a workspace member); `windows = "0.62"` and `log` are
the only dependencies (`serde` derives behind the optional `serde` feature).

```
cargo test   --manifest-path crates/gaming/Cargo.toml
cargo clippy --manifest-path crates/gaming/Cargo.toml --all-targets -- -D warnings
cargo doc    --manifest-path crates/gaming/Cargo.toml --no-deps --open
```

Handles cross the API as `isize` (`HWND`/`HMONITOR` `.0 as isize`) so the host need not
share the `windows` crate version. Everything is synchronous; see **Threads** below for
what must run on a worker.

## API

### `mouse`

```rust
pub fn pointer_speed() -> Result<u8>;                           // 1..=20 (SPI_GETMOUSESPEED)
pub fn set_pointer_speed(speed: u8, persist: bool) -> Result<()>; // SPI_SETMOUSESPEED, SPIF_SENDCHANGE [+ SPIF_UPDATEINIFILE]
pub fn acceleration() -> Result<bool>;                          // "Enhance pointer precision" (SPI_GETMOUSE)
pub fn set_acceleration(on: bool, persist: bool) -> Result<()>; // SPI_SETMOUSE [6,10,1] / [0,0,0]
pub struct MouseProfile { pub speed: u8, pub acceleration: bool }
impl MouseProfile {
    pub const RAW_INPUT: MouseProfile;        // speed 10, acceleration off (1:1)
    pub const WINDOWS_DEFAULT: MouseProfile;  // speed 10, acceleration on
    pub fn capture() -> Result<Self>;
    pub fn apply(&self, persist: bool) -> Result<()>;
    pub fn is_raw_input(&self) -> bool;
}
pub const MIN_SPEED: u8 = 1; pub const MAX_SPEED: u8 = 20; pub const DEFAULT_SPEED: u8 = 10;
pub fn acceleration_params(on: bool) -> [u32; 3];              // pure
```

**What gamers want:** hardware DPI is a property of the mouse and can only be changed by
the vendor's software; Windows merely scales counts. Speed 10 (the 6/11 notch) with
acceleration **off** is 1:1: one count moves the cursor one pixel, which is what
`MouseProfile::RAW_INPUT` sets. Without `persist` the change lasts until log-off; with it
Windows writes `HKCU\Control Panel\Mouse` like the Settings app. `Err(OutOfRange)` for
speeds outside 1..=20 before anything is touched.

### `processes`

```rust
pub struct ProcessInfo {
    pub pid: u32, pub parent_pid: u32, pub exe_name: String, pub exe_path: Option<PathBuf>,
    pub session_id: u32, pub is_elevated: Option<bool>, pub has_visible_window: bool,
    pub working_set_bytes: u64, pub is_protected: bool, pub started: Option<SystemTime>,
}
pub fn list() -> Vec<ProcessInfo>;                 // current session only; is_protected already evaluated
pub fn foreground_process() -> Option<ProcessInfo>;
pub fn foreground_is_fullscreen() -> bool;         // shell says fullscreen, or borderless window covering its monitor
pub fn current_process_elevated() -> Option<bool>;

pub const PROTECTED_NAMES: &[&str];                // never killed; see below
pub fn is_protected_name(name: &str) -> bool;      // case-insensitive, with or without .exe
pub fn protection_reason(info: &ProcessInfo, ctx: &PlanContext) -> Option<KeepReason>;

pub struct KillOptions {
    pub whitelist: Vec<String>,          // "steam.exe", "steam", "discord*", r"C:\Games\**" (case-insensitive)
    pub keep_foreground: bool,           // keep the foreground process AND its ancestors (the launcher)
    pub only_background: bool,           // only processes without a visible window
    pub keep_children_of_whitelist: bool,
    pub keep_helpers_of_windowed: bool,  // with only_background: keep windowless descendants of windowed apps
    pub min_working_set: u64,
}                                        // Default: all true, no whitelist, no minimum
pub struct PlanContext { current_pid, current_parent_pid, current_session, we_are_elevated, foreground_pid, windir }
impl PlanContext { pub fn current() -> Self; }
pub enum KeepReason { CurrentProcess, ParentProcess, OtherSession, ProtectedName, SystemDirectory, UnknownPath,
    Elevated, MarkedProtected, Whitelisted, ChildOfWhitelisted, Foreground, ForegroundAncestor, HasWindow,
    HelperOfWindowed, TooSmall }         // Display gives a short UI string; is_protection() = hard rule
pub struct KillPlan { pub kill: Vec<ProcessInfo> /* largest first */, pub keep: Vec<(ProcessInfo, KeepReason)> }
impl KillPlan { pub fn freed_bytes_estimate(&self) -> u64; pub fn is_empty(&self) -> bool; }
pub fn plan_kill(procs: &[ProcessInfo], options: &KillOptions) -> KillPlan;              // live context
pub fn plan_kill_with(procs: &[ProcessInfo], options: &KillOptions, ctx: &PlanContext) -> KillPlan; // pure

pub struct ExecuteOptions { pub graceful_timeout: Duration /* 2 s */, pub dry_run: bool,
                            pub terminate_after_timeout: bool /* true */ }
pub struct KillReport { pub killed: Vec<(u32, String)>, pub declined: Vec<(u32, String)>,
                        pub failed: Vec<(u32, String, String)>, pub freed_bytes_estimate: u64 }
pub fn execute(plan: &KillPlan, options: &ExecuteOptions) -> KillReport;

pub fn glob_match(pattern: &str, text: &str) -> bool;  // pure: * (one component), ** (any depth), ?; / == \
```

`list()` takes a Toolhelp snapshot, opens each process with
`PROCESS_QUERY_LIMITED_INFORMATION` (`QueryFullProcessImageNameW`, `GetProcessMemoryInfo`,
`GetProcessTimes`, token elevation) and runs one `EnumWindows` for visible, titled,
non-cloaked top-level windows; UWP `CoreWindow`s hosted by `ApplicationFrameHost` are
attributed to the app's own process.

**Protection rules** (evaluated first, cannot be overridden, re-checked by `execute`): the
current process and its parent, other sessions, `PROTECTED_NAMES` (session/shell
infrastructure, Defender, input hosts, GPU/audio vendor services, `sauron.exe`; Steam and
other user apps are *not* on it), anything under `%WINDIR%`, anything elevated or of unknown
elevation while we are not elevated, anything whose path cannot be read, and anything the
lister flagged. Then the options: whitelist (name or path glob), children of whitelisted
processes, the foreground process and its ancestors (killing Steam while a Steam game runs
is bad), processes with a window, windowless helpers of windowed apps (Chrome renderers,
Electron helpers), working-set minimum. On the dev PC the default plan proposes ~30 of ~150
processes (~1.6 GB); without `keep_helpers_of_windowed` it would be ~100. **Always show the
plan before executing** and let the user whitelist.

`execute` re-opens each target with `PROCESS_TERMINATE | SYNCHRONIZE`, refuses if the PID now
belongs to another executable or start time (`PidReused`), posts `WM_CLOSE` to every
visible window, waits up to `graceful_timeout` *in total* (processes without windows are
not waited for), then `TerminateProcess` + 1 s confirmation wait. With
`terminate_after_timeout: false` nothing is ever terminated: survivors of the graceful wait
(an editor showing its Save dialog) and processes without a window to close land in
`KillReport::declined` ("still running") — not in `failed`, and not in
`freed_bytes_estimate`. Sauron's intended flow is two calls: windowed apps with
`terminate_after_timeout: false`, then windowless background processes with `true`. In a
dry run, windowless processes are predicted as declined when termination is off.
`freed_bytes_estimate` sums working sets, which double-counts shared pages: treat it as an
upper bound.

### `display`

```rust
pub struct MonitorInfo { pub id: String /* \\.\DISPLAY1 */, pub name: String /* "DELL U2720Q" */, pub hmonitor: isize,
    pub is_primary: bool, pub supports_ddc: bool, pub supports_wmi: bool, pub is_internal: bool,
    pub device_path: Option<String>, pub wmi_instance: Option<String> }
pub fn monitors() -> Vec<MonitorInfo>;                     // probes DDC/CI + WMI: worker thread
pub fn monitors_with(probe: Probe) -> Vec<MonitorInfo>;    // Probe::NONE = ~0.3 ms, no probing
pub fn display_device_names() -> Vec<String>;

pub fn brightness(m: &MonitorInfo) -> Result<u32>;            // 0..=100; WMI if supports_wmi, else DDC/CI
pub fn set_brightness(m: &MonitorInfo, level: u32) -> Result<()>;
pub fn set_all_brightness(level: u32) -> Vec<(String, Result<()>)>;
pub fn wmi_brightness_instances() -> Result<Vec<(String, u32)>>;

pub struct Tint { pub brightness: f32 /* 0.2..=1.0 */, pub temperature_k: u32 /* 1900..=6500 */ }
impl Tint { pub const NEUTRAL; pub fn clamped(self, allow_dark: bool) -> Tint; pub fn is_neutral(&self) -> bool;
            pub fn effective_multipliers(&self, allow_dark: bool) -> [f32; 3]; pub fn is_limited(&self) -> bool; }
pub struct GammaRamp(pub [[u16; 256]; 3]);  // identity(), is_monotonic(), peak()
pub fn apply_tint(tint: &Tint) -> Result<()>;                        // all displays, per-channel floor 0.5
pub fn apply_tint_with(tint: &Tint, allow_dark: bool) -> Result<()>; // raw ramp; may Err(GammaRejected)
pub fn reset_tint() -> Result<()>;                                   // restores the ramps captured on first apply
pub fn current_tint() -> Option<Tint>;
pub fn original_ramps_captured() -> bool;  pub fn original_ramps() -> Option<&'static [(String, GammaRamp)]>;
pub fn read_ramp(device: &str) -> Result<GammaRamp>;
pub fn kelvin_to_rgb(k: u32) -> [f32; 3];  pub fn build_ramp(tint: &Tint, allow_dark: bool) -> GammaRamp; // pure
pub const SAFE_MIN_BRIGHTNESS: f32 = 0.5; pub const MIN_BRIGHTNESS: f32 = 0.2; pub const GAMMA_RANGE_REGISTRY_KEY: &str;

pub fn night_light_enabled() -> Option<bool>;   // registry heuristic, read-only
pub fn parse_night_light_state(data: &[u8]) -> Option<bool>;
pub fn open_night_light_settings() -> Result<()>; // ms-settings:nightlight
```

**Monitors.** `EnumDisplayMonitors` gives the GDI device; `QueryDisplayConfig` adds the
EDID friendly name, the PnP device path and whether the connector is internal (eDP/UDI);
`EnumDisplayDevices` is the fallback. `supports_wmi` is set when a `WmiMonitorBrightness`
instance matches the device path (laptop panels); `supports_ddc` when `GetMonitorBrightness`
answered. `Probe::NONE` skips both; `brightness()` still *tries* DDC/CI on demand then.

**Hardware brightness.** Internal panels: WMI `root\WMI` `WmiMonitorBrightness` /
`WmiMonitorBrightnessMethods.WmiSetBrightness(0, level)` over `IWbemLocator`. External
monitors: dxva2 `GetPhysicalMonitorsFromHMONITOR` + `Get/SetMonitorBrightness`, scaled
from the monitor's own min..max to 0..=100. DDC/CI is an I²C round trip: 50–200 ms, and
monitors/adapters without it just fail (`Unsupported`); report, don't retry in a loop.
Desktops have no WMI brightness class (`WBEM_E_NOT_SUPPORTED` → `Unsupported`).

**Software tint (gamma ramp).** Works on every monitor. `value = input × brightness ×
kelvin_to_rgb(k)` (Tanner Helland's black-body approximation, normalised so 6500 K is
exactly (1, 1, 1)). The first `apply_tint` captures each display's current ramp (the
user's calibration) in a global `OnceLock`; `reset_tint` restores it.

*Measured limit (Windows 10 22H2, NVIDIA; `gamma_acceptance_probe` test):* GDI accepts a
ramp iff **every channel's full-scale output is ≥ 50 %**. That is brightness × colour
multiplier per channel, so warmth eats the budget (blue at 3400 K is 0.53; `0.7 @ 3400 K`
is refused raw). `apply_tint` therefore floors each channel at 0.5, giving the dimmest /
warmest ramp the driver accepts; `Tint::is_limited()` tells the UI something was lost and
`effective_multipliers()` what was applied. `apply_tint_with(_, true)` sends the raw ramp
and returns `GammaRejected` when refused. The limit is lifted system-wide by
`HKLM\SOFTWARE\Microsoft\Windows NT\CurrentVersion\ICM\GdiICMGammaRange = 256` (DWORD; admin
+ log-off; same key f.lux and Redshift use). Windows reverts the ramp on display-mode
changes (resolution, exclusive fullscreen toggles, hot-plug) and on process exit, exclusive
fullscreen D3D may ignore it, and HDR mode ignores it entirely.

**Night Light.** Read-only: `HKCU\...\CloudStore\...\windows.data.bluelightreduction.bluelightreductionstate`,
value `Data`; byte 18 is `0x15` when on and `0x13` when off (community heuristic, no public
API; `None` if the value is absent, e.g. Night Light never configured). Toggling through the
blob is unreliable, so offer `open_night_light_settings()` and use `apply_tint` for Sauron's
own night mode.

## Integration notes

* **Threads.** UI-thread safe: everything in `mouse` (< 1 ms; setters broadcast
  `WM_SETTINGCHANGE`), `apply_tint`/`reset_tint`/`read_ramp` (~2 ms per display),
  `night_light_enabled` (50 µs), `monitors_with(Probe::NONE)`, `foreground_*` (one snapshot,
  ~3 ms), `plan_kill` (~4–7 ms). **Worker thread:** `monitors()` (160 ms with one DDC
  monitor; add ~100 ms per external monitor), `brightness`/`set_brightness`/
  `set_all_brightness` (60–200 ms DDC, 5–50 ms WMI), `execute` (blocks up to
  `graceful_timeout` + 1 s), and ideally `list()` (8–11 ms for ~150 processes).
  WMI initialises COM (STA) on the calling thread if needed.
* **Restore on exit.** Call `display::reset_tint()` (and on `WM_DISPLAYCHANGE` re-apply
  `current_tint()`). If you applied a `MouseProfile` without `persist`, re-apply the
  captured one on exit; with `persist` it is the user's new setting.
* **Game detection.** `foreground_is_fullscreen()` is cheap; poll it (e.g. every 2 s) to pause
  hotkeys/overlays. `SHQueryUserNotificationState` catches exclusive D3D and "busy"
  fullscreen windows; the geometry check catches borderless windows.
* **Elevation / UIPI.** A non-elevated Sauron cannot terminate, `WM_CLOSE`, or read the
  elevation of elevated processes; they are kept as `Elevated` (unknown elevation counts as
  elevated). `KillReport::failed` carries "access denied" when the rules were bypassed with
  a hand-built plan. If Sauron itself is elevated, elevated processes become killable.
* **Mouse profile UX.** Capture the user's profile once (`MouseProfile::capture`) before
  applying `RAW_INPUT`, store it in config, offer "restore".
* **Brightness UX.** Cache `monitors()` and refresh on `WM_DISPLAYCHANGE`/`WM_DEVICECHANGE`;
  debounce slider changes (each DDC write is ~60 ms). Show `Unsupported` as "this monitor
  does not expose brightness control".
* **Errors.** `Error::OutOfRange` is a caller bug (validated before any system call);
  `Unsupported`, `GammaRejected`, `AccessDenied`, `PidReused`, `NoSuchProcess` are user-facing
  conditions with `Display` strings.

## Tests

`cargo test` runs 72 read-only tests: kill-plan rules over synthetic process lists
(protected names, `%WINDIR%` vs look-alikes, sessions, elevation, current/parent process,
whitelist by name/glob/path, children of whitelisted, foreground + ancestors, windows and
helpers, size minimum, dedupe, ordering, precedence, parent-chain cycles), kill-report
shaping (killed/declined/failed and the freed estimate, graceful-outcome matrix), glob matching,
Kelvin→RGB (6500 K neutral, 3400 K warm, monotonic), ramp generation (monotonic, clamped,
per-channel 50 % floor), DDC scaling, WQL escaping, VARIANT round trips, device-path/WMI
instance matching, Night Light blob parsing, FILETIME conversion, plus smokes that only
print counts/timings: process list (contains self, protected), live plan + dry run, mouse
values, monitors with and without probes, brightness read (tolerant), current gamma ramp,
WMI query, Night Light state, foreground queries.

State-changing tests are `#[ignore]`d and restore what they touch:

```
cargo test --manifest-path crates/gaming/Cargo.toml -- --ignored mouse_set_and_restore --nocapture   # ~100 ms, session only
cargo test --manifest-path crates/gaming/Cargo.toml -- --ignored tint_apply_and_reset --nocapture    # 300 ms warm tint
cargo test --manifest-path crates/gaming/Cargo.toml -- --ignored gamma_acceptance_probe --nocapture  # which ramps the driver accepts
cargo test --manifest-path crates/gaming/Cargo.toml -- --ignored kill_self_launched_ping --nocapture # kills only its own ping copy
```

The kill test copies `ping.exe` out of `%WINDIR%` (otherwise the system-directory rule
protects it), launches `ping -n 30 127.0.0.1`, first runs `execute` with
`terminate_after_timeout: false` (the windowless ping must come back as `declined` and stay
alive), then kills it through a plan containing only that process, and checks that a stale
PID is not reported as killed.
