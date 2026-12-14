//! Automations: store, scheduler (time / app / fullscreen triggers) and runner.

pub mod model;

use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::Sender;
use std::sync::{Arc, RwLock};
use std::time::{Duration, Instant};

use chrono::{Datelike, Local, Timelike};

pub use model::{Condition, Step, Trigger, Workflow};

use crate::app::Signal;
use crate::platform::{paths, processes};

/// Shared, persisted list of automations.
#[derive(Clone)]
pub struct Store {
    inner: Arc<RwLock<Vec<Workflow>>>,
}

impl Store {
    pub fn load() -> Self {
        let path = paths::data_dir().join("automations.json");
        let list = match std::fs::read_to_string(&path) {
            Ok(text) => match serde_json::from_str::<Vec<Workflow>>(text.trim_start_matches('\u{feff}')) {
                Ok(v) => v,
                Err(e) => {
                    log::warn!("automations.json: {e}");
                    Vec::new()
                }
            },
            Err(_) => Vec::new(),
        };
        Self { inner: Arc::new(RwLock::new(list)) }
    }

    pub fn all(&self) -> Vec<Workflow> {
        self.inner.read().map(|v| v.clone()).unwrap_or_default()
    }

    pub fn get(&self, id: &str) -> Option<Workflow> {
        self.inner.read().ok()?.iter().find(|w| w.id == id).cloned()
    }

    /// Replaces the whole list and saves it.
    pub fn set_all(&self, list: Vec<Workflow>) {
        if let Ok(mut v) = self.inner.write() {
            *v = list;
        }
        self.save();
    }

    pub fn update(&self, w: Workflow) {
        if let Ok(mut v) = self.inner.write() {
            match v.iter_mut().find(|x| x.id == w.id) {
                Some(slot) => *slot = w,
                None => v.push(w),
            }
        }
        self.save();
    }

    pub fn note_run(&self, id: &str, result: &str) {
        if let Ok(mut v) = self.inner.write()
            && let Some(w) = v.iter_mut().find(|x| x.id == id)
        {
            w.last_run = Some(now_ms());
            w.last_result = Some(result.to_owned());
        }
        self.save();
    }

    fn save(&self) {
        let Ok(v) = self.inner.read() else { return };
        let path = paths::data_dir().join("automations.json");
        match serde_json::to_string_pretty(&*v) {
            Ok(json) => {
                let tmp = path.with_extension("json.tmp");
                if std::fs::write(&tmp, json).and_then(|_| std::fs::rename(&tmp, &path)).is_err() {
                    log::warn!("could not save automations");
                }
            }
            Err(e) => log::warn!("automations: {e}"),
        }
    }
}

fn now_ms() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis() as u64).unwrap_or(0)
}

/// Watches triggers on a background thread and asks the app to run matching automations.
pub struct Scheduler {
    stop: Arc<AtomicBool>,
}

impl Scheduler {
    /// `on_tick` runs every poll (5 s) on the scheduler thread, for cheap periodic upkeep.
    pub fn spawn(store: Store, tx: Sender<Signal>, ctx: egui::Context, fullscreen_probe: Arc<dyn Fn() -> bool + Send + Sync>, on_tick: Arc<dyn Fn() + Send + Sync>) -> Self {
        let stop = Arc::new(AtomicBool::new(false));
        let flag = stop.clone();
        let _ = std::thread::Builder::new().name("sauron-automation".into()).spawn(move || {
            let mut running = processes::running_exes();
            let mut last_fired: HashMap<String, (u32 /*yday*/, u32 /*minute*/)> = HashMap::new();
            let mut last_every: HashMap<String, Instant> = HashMap::new();
            let mut was_fullscreen = false;
            // Fire "when Sauron starts" once, shortly after launch.
            std::thread::sleep(Duration::from_secs(3));
            for w in store.all().into_iter().filter(|w| w.enabled && w.trigger == Trigger::SauronStarts) {
                let _ = tx.send(Signal::RunWorkflow(w.id));
            }
            ctx.request_repaint();
            while !flag.load(Ordering::Relaxed) {
                std::thread::sleep(Duration::from_secs(5));
                on_tick();
                let now = Local::now();
                let minute = now.hour() * 60 + now.minute();
                let yday = now.ordinal();
                let weekday = now.weekday().num_days_from_monday() as u8;
                let now_running = processes::running_exes();
                let fullscreen = fullscreen_probe();
                let went_fullscreen = fullscreen && !was_fullscreen;
                was_fullscreen = fullscreen;
                let mut fire = Vec::new();
                for w in store.all().into_iter().filter(|w| w.enabled) {
                    let hit = match &w.trigger {
                        Trigger::Manual | Trigger::SauronStarts => false,
                        Trigger::AtTime { time, days } => {
                            let Some(t) = model::parse_hhmm(time) else { continue };
                            let day_ok = days.is_empty() || days.contains(&weekday);
                            let due = day_ok && minute >= t && minute < t + 10; // tolerate sleep/wake within 10 min
                            let already = last_fired.get(&w.id).is_some_and(|(d, m)| *d == yday && *m == t);
                            if due && !already {
                                last_fired.insert(w.id.clone(), (yday, t));
                                true
                            } else {
                                false
                            }
                        }
                        Trigger::Every { minutes } => {
                            let period = Duration::from_secs(u64::from((*minutes).max(1)) * 60);
                            let due = last_every.get(&w.id).is_none_or(|t| t.elapsed() >= period);
                            if due {
                                last_every.insert(w.id.clone(), Instant::now());
                            }
                            due
                        }
                        Trigger::AppStarts { exe } => {
                            let e = processes::normalize_exe(exe);
                            !e.is_empty() && now_running.contains(&e) && !running.contains(&e)
                        }
                        Trigger::AppQuits { exe } => {
                            let e = processes::normalize_exe(exe);
                            !e.is_empty() && !now_running.contains(&e) && running.contains(&e)
                        }
                        Trigger::Fullscreen => went_fullscreen,
                    };
                    if hit {
                        fire.push(w.id.clone());
                    }
                }
                running = now_running;
                if !fire.is_empty() {
                    for id in fire {
                        let _ = tx.send(Signal::RunWorkflow(id));
                    }
                    ctx.request_repaint();
                }
            }
        });
        Self { stop }
    }

    pub fn stop(&self) {
        self.stop.store(true, Ordering::Relaxed);
    }
}

impl Drop for Scheduler {
    fn drop(&mut self) {
        self.stop();
    }
}

/// Evaluates a condition right now.
pub fn condition_holds(c: &Condition, running: &HashSet<String>) -> bool {
    let now = Local::now();
    match c {
        Condition::TimeBetween { from, to } => match (model::parse_hhmm(from), model::parse_hhmm(to)) {
            (Some(f), Some(t)) => model::in_window(now.hour() * 60 + now.minute(), f, t),
            _ => false,
        },
        Condition::DayIs { days } => days.contains(&(now.weekday().num_days_from_monday() as u8)),
        Condition::AppRunning { exe } => running.contains(&processes::normalize_exe(exe)),
        Condition::AppNotRunning { exe } => !running.contains(&processes::normalize_exe(exe)),
    }
}

/// What the runner asks the app to do for steps that need the UI thread or app state.
pub enum Effect {
    RunCommandByTitle(String),
    LaunchApp(String),
    Open(String),
    TypeText(String),
    Volume(u8),
    Notify(String),
    KillBackground(Vec<String>),
    NightMode { on: bool, brightness: u8, warmth: u8 },
    MouseProfile { speed: u8, acceleration: bool },
}

/// Flattens a workflow into effects, honouring If/Stop and Wait (which sleeps on the caller's thread).
/// `emit` returns `Err(msg)` to abort.
pub fn execute(steps: &[Step], emit: &mut dyn FnMut(Effect) -> Result<(), String>) -> Result<usize, String> {
    let mut count = 0;
    let running = processes::running_exes();
    execute_inner(steps, emit, &running, &mut count)?;
    Ok(count)
}

fn execute_inner(steps: &[Step], emit: &mut dyn FnMut(Effect) -> Result<(), String>, running: &HashSet<String>, count: &mut usize) -> Result<bool, String> {
    for step in steps {
        *count += 1;
        match step {
            Step::Wait { seconds } => std::thread::sleep(Duration::from_secs_f32(seconds.clamp(0.0, 3600.0))),
            Step::Stop => return Ok(false),
            Step::If { condition, then, otherwise } => {
                let branch = if condition_holds(condition, running) { then } else { otherwise };
                if !execute_inner(branch, emit, running, count)? {
                    return Ok(false);
                }
            }
            Step::LaunchApp { app } => emit(Effect::LaunchApp(app.clone()))?,
            Step::Open { target } => emit(Effect::Open(target.clone()))?,
            Step::RunCommand { title } => emit(Effect::RunCommandByTitle(title.clone()))?,
            Step::TypeText { text } => emit(Effect::TypeText(text.clone()))?,
            Step::Volume { percent } => emit(Effect::Volume(*percent))?,
            Step::Notify { text } => emit(Effect::Notify(text.clone()))?,
            Step::KillBackground { whitelist } => emit(Effect::KillBackground(whitelist.clone()))?,
            Step::NightMode { on, brightness, warmth } => emit(Effect::NightMode { on: *on, brightness: *brightness, warmth: *warmth })?,
            Step::MouseProfile { speed, acceleration } => emit(Effect::MouseProfile { speed: *speed, acceleration: *acceleration })?,
        }
    }
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn executes_in_order_with_branches_and_stop() {
        let steps = vec![
            Step::Notify { text: "a".into() },
            Step::If { condition: Condition::AppNotRunning { exe: "definitely-not-running-xyz.exe".into() }, then: vec![Step::Notify { text: "b".into() }], otherwise: vec![Step::Notify { text: "no".into() }] },
            Step::Stop,
            Step::Notify { text: "never".into() },
        ];
        let mut seen = Vec::new();
        let n = execute(&steps, &mut |e| {
            if let Effect::Notify(t) = e {
                seen.push(t);
            }
            Ok(())
        })
        .unwrap();
        assert_eq!(seen, vec!["a", "b"]);
        assert_eq!(n, 4);
    }

    #[test]
    fn errors_abort() {
        let steps = vec![Step::Notify { text: "x".into() }, Step::Notify { text: "y".into() }];
        let r = execute(&steps, &mut |_| Err("boom".into()));
        assert_eq!(r.unwrap_err(), "boom");
    }
}
