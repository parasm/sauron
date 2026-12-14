//! Automations: a trigger plus an ordered list of steps (Shortcuts-style), stored as JSON.

use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Workflow {
    pub id: String,
    pub name: String,
    /// Emoji shown in the launcher.
    pub icon: String,
    pub enabled: bool,
    /// Ask "Press ↵ again" before running from the launcher.
    pub confirm: bool,
    pub trigger: Trigger,
    pub steps: Vec<Step>,
    /// Unix millis of the last run and a one-line result.
    #[serde(default)]
    pub last_run: Option<u64>,
    #[serde(default)]
    pub last_result: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Trigger {
    /// Only when run from the launcher (alias, hotkey or deeplink included).
    Manual,
    /// Daily at `time` ("HH:MM", 24 h) on the given weekdays (0 = Monday … 6 = Sunday; empty = every day).
    AtTime { time: String, days: Vec<u8> },
    /// Every N minutes while Sauron runs.
    Every { minutes: u32 },
    /// When a process with this executable name appears.
    AppStarts { exe: String },
    /// When the last process with this executable name exits.
    AppQuits { exe: String },
    /// When Sauron starts (login).
    SauronStarts,
    /// When any app goes fullscreen (a game, usually).
    Fullscreen,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Step {
    /// Launch an app by name (as typed in the launcher) or path.
    LaunchApp { app: String },
    /// Open a URL, file or folder.
    Open { target: String },
    /// Run any launcher command by its title (e.g. "Lock Screen", "Left Half", "Play / Pause").
    RunCommand { title: String },
    /// Pause.
    Wait { seconds: f32 },
    /// Type text into the window that was in front (placeholders allowed).
    TypeText { text: String },
    /// Set the master volume (0–100).
    Volume { percent: u8 },
    /// Show a message in the Eye (or a tray-less toast when hidden).
    Notify { text: String },
    /// Gaming: close everything except the whitelist (and the game in front).
    KillBackground { whitelist: Vec<String> },
    /// Gaming: warm, dimmed screen on/off.
    NightMode { on: bool, brightness: u8, warmth: u8 },
    /// Gaming: Windows pointer speed (1–20) and "enhance pointer precision".
    MouseProfile { speed: u8, acceleration: bool },
    /// Branch.
    If { condition: Condition, then: Vec<Step>, otherwise: Vec<Step> },
    /// Stop the automation here.
    Stop,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Condition {
    /// Local time between `from` and `to` ("HH:MM"; wraps past midnight when to < from).
    TimeBetween { from: String, to: String },
    /// Today is one of these weekdays (0 = Monday … 6 = Sunday).
    DayIs { days: Vec<u8> },
    /// A process with this executable name is running.
    AppRunning { exe: String },
    AppNotRunning { exe: String },
}

impl Workflow {
    pub fn new(name: impl Into<String>) -> Self {
        Self {
            id: new_id(),
            name: name.into(),
            icon: "⚡".into(),
            enabled: true,
            confirm: false,
            trigger: Trigger::Manual,
            steps: Vec::new(),
            last_run: None,
            last_result: None,
        }
    }

    /// The launcher item id (`wf:<id>`), used for aliases, hotkeys and deeplinks.
    pub fn item_id(&self) -> String {
        format!("wf:{}", self.id)
    }
}

pub fn new_id() -> String {
    let t = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0);
    let mut x = (t as u64) ^ 0x9E37_79B9_7F4A_7C15;
    x ^= x >> 30;
    x = x.wrapping_mul(0xBF58_476D_1CE4_E5B9);
    x ^= x >> 27;
    format!("{x:012x}")
}

impl Trigger {
    pub fn label(&self) -> &'static str {
        match self {
            Trigger::Manual => "Manually",
            Trigger::AtTime { .. } => "At a time",
            Trigger::Every { .. } => "Every N minutes",
            Trigger::AppStarts { .. } => "When an app starts",
            Trigger::AppQuits { .. } => "When an app quits",
            Trigger::SauronStarts => "When Sauron starts",
            Trigger::Fullscreen => "When an app goes fullscreen",
        }
    }

    pub const ALL: [&'static str; 7] = ["Manually", "At a time", "Every N minutes", "When an app starts", "When an app quits", "When Sauron starts", "When an app goes fullscreen"];

    pub fn from_label(label: &str) -> Trigger {
        match label {
            "At a time" => Trigger::AtTime { time: "09:00".into(), days: Vec::new() },
            "Every N minutes" => Trigger::Every { minutes: 30 },
            "When an app starts" => Trigger::AppStarts { exe: String::new() },
            "When an app quits" => Trigger::AppQuits { exe: String::new() },
            "When Sauron starts" => Trigger::SauronStarts,
            "When an app goes fullscreen" => Trigger::Fullscreen,
            _ => Trigger::Manual,
        }
    }

    /// Human description for lists ("Daily at 09:00", "When steam.exe starts").
    pub fn describe(&self) -> String {
        match self {
            Trigger::Manual => "Run it from the Eye".into(),
            Trigger::AtTime { time, days } => {
                if days.is_empty() {
                    format!("Daily at {time}")
                } else {
                    format!("{} at {time}", days.iter().filter_map(|d| DAY_NAMES.get(*d as usize)).copied().collect::<Vec<_>>().join(", "))
                }
            }
            Trigger::Every { minutes } => format!("Every {minutes} min"),
            Trigger::AppStarts { exe } => format!("When {} starts", if exe.is_empty() { "(app)" } else { exe }),
            Trigger::AppQuits { exe } => format!("When {} quits", if exe.is_empty() { "(app)" } else { exe }),
            Trigger::SauronStarts => "When Sauron starts".into(),
            Trigger::Fullscreen => "When an app goes fullscreen".into(),
        }
    }
}

pub const DAY_NAMES: [&str; 7] = ["Mon", "Tue", "Wed", "Thu", "Fri", "Sat", "Sun"];

impl Step {
    /// Palette entries: (category, label, template).
    pub fn palette() -> Vec<(&'static str, &'static str, Step)> {
        vec![
            ("Apps", "Launch app", Step::LaunchApp { app: String::new() }),
            ("Apps", "Open URL / file / folder", Step::Open { target: String::new() }),
            ("Apps", "Run a Sauron command", Step::RunCommand { title: String::new() }),
            ("Apps", "Type text", Step::TypeText { text: String::new() }),
            ("Flow", "Wait", Step::Wait { seconds: 2.0 }),
            ("Flow", "If …", Step::If { condition: Condition::TimeBetween { from: "20:00".into(), to: "07:00".into() }, then: Vec::new(), otherwise: Vec::new() }),
            ("Flow", "Stop", Step::Stop),
            ("System", "Set volume", Step::Volume { percent: 50 }),
            ("System", "Show a message", Step::Notify { text: String::new() }),
            ("Gaming", "Close background apps", Step::KillBackground { whitelist: Vec::new() }),
            ("Gaming", "Night mode", Step::NightMode { on: true, brightness: 70, warmth: 60 }),
            ("Gaming", "Mouse profile", Step::MouseProfile { speed: 10, acceleration: false }),
        ]
    }

    pub fn label(&self) -> String {
        match self {
            Step::LaunchApp { app } => format!("Launch {}", or_blank(app, "an app")),
            Step::Open { target } => format!("Open {}", or_blank(target, "a URL or file")),
            Step::RunCommand { title } => format!("Run “{}”", or_blank(title, "a command")),
            Step::Wait { seconds } => format!("Wait {seconds} s"),
            Step::TypeText { text } => format!("Type “{}”", one_line(text, 30)),
            Step::Volume { percent } => format!("Set volume to {percent}%"),
            Step::Notify { text } => format!("Show “{}”", one_line(text, 30)),
            Step::KillBackground { whitelist } => format!("Close background apps (keep {})", if whitelist.is_empty() { "nothing extra".to_owned() } else { whitelist.join(", ") }),
            Step::NightMode { on: true, brightness, warmth } => format!("Night mode on ({brightness}% bright, {warmth}% warm)"),
            Step::NightMode { on: false, .. } => "Night mode off".into(),
            Step::MouseProfile { speed, acceleration } => format!("Mouse speed {speed}, acceleration {}", if *acceleration { "on" } else { "off" }),
            Step::If { condition, .. } => format!("If {}", condition.describe()),
            Step::Stop => "Stop".into(),
        }
    }
}

impl Condition {
    pub const ALL: [&'static str; 4] = ["Time is between", "Day is", "App is running", "App is not running"];

    pub fn label(&self) -> &'static str {
        match self {
            Condition::TimeBetween { .. } => "Time is between",
            Condition::DayIs { .. } => "Day is",
            Condition::AppRunning { .. } => "App is running",
            Condition::AppNotRunning { .. } => "App is not running",
        }
    }

    pub fn from_label(label: &str) -> Condition {
        match label {
            "Day is" => Condition::DayIs { days: vec![5, 6] },
            "App is running" => Condition::AppRunning { exe: String::new() },
            "App is not running" => Condition::AppNotRunning { exe: String::new() },
            _ => Condition::TimeBetween { from: "20:00".into(), to: "07:00".into() },
        }
    }

    pub fn describe(&self) -> String {
        match self {
            Condition::TimeBetween { from, to } => format!("time is {from}–{to}"),
            Condition::DayIs { days } => format!("day is {}", days.iter().filter_map(|d| DAY_NAMES.get(*d as usize)).copied().collect::<Vec<_>>().join("/")),
            Condition::AppRunning { exe } => format!("{} is running", or_blank(exe, "(app)")),
            Condition::AppNotRunning { exe } => format!("{} is not running", or_blank(exe, "(app)")),
        }
    }
}

fn or_blank<'a>(s: &'a str, fallback: &'a str) -> &'a str {
    if s.trim().is_empty() { fallback } else { s }
}

fn one_line(s: &str, max: usize) -> String {
    let j: String = s.split_whitespace().collect::<Vec<_>>().join(" ");
    if j.chars().count() > max { format!("{}…", j.chars().take(max).collect::<String>()) } else { j }
}

/// Parses "HH:MM" into minutes since midnight.
pub fn parse_hhmm(s: &str) -> Option<u32> {
    let (h, m) = s.trim().split_once(':')?;
    let (h, m): (u32, u32) = (h.trim().parse().ok()?, m.trim().parse().ok()?);
    (h < 24 && m < 60).then_some(h * 60 + m)
}

/// Whether `now` (minutes since midnight) falls in [from, to], wrapping past midnight.
pub fn in_window(now: u32, from: u32, to: u32) -> bool {
    if from <= to { (from..=to).contains(&now) } else { now >= from || now <= to }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn time_windows_wrap() {
        let (from, to) = (parse_hhmm("20:00").unwrap(), parse_hhmm("07:00").unwrap());
        assert!(in_window(parse_hhmm("23:30").unwrap(), from, to));
        assert!(in_window(parse_hhmm("02:00").unwrap(), from, to));
        assert!(!in_window(parse_hhmm("12:00").unwrap(), from, to));
        assert!(in_window(600, 540, 660));
        assert!(parse_hhmm("24:00").is_none());
    }

    #[test]
    fn round_trips_json() {
        let mut w = Workflow::new("Game time");
        w.trigger = Trigger::AppStarts { exe: "steam.exe".into() };
        w.steps = vec![
            Step::If { condition: Condition::TimeBetween { from: "20:00".into(), to: "07:00".into() }, then: vec![Step::NightMode { on: true, brightness: 70, warmth: 60 }], otherwise: vec![] },
            Step::KillBackground { whitelist: vec!["discord.exe".into()] },
            Step::Notify { text: "Have fun".into() },
        ];
        let json = serde_json::to_string(&w).unwrap();
        let back: Workflow = serde_json::from_str(&json).unwrap();
        assert_eq!(back, w);
        assert_eq!(back.item_id(), format!("wf:{}", w.id));
    }
}
