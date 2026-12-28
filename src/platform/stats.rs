//! CPU, memory and GPU utilisation, sampled once a second while enabled, plus a
//! per-process breakdown (Task-Manager style) while the Performance view is open.
//! The samplers are OS-specific (`os::stats`).

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use super::wording::per_os;
use super::os::stats::{CpuSampler, GpuSampler, ProcSampler, memory};

pub const HISTORY: usize = 60;

/// One executable's share of the machine (all its processes summed).
#[derive(Clone, Debug, Default)]
pub struct ProcStat {
    pub name: String,
    pub pids: usize,
    /// Percent of all cores.
    pub cpu: f32,
    pub ram_mb: f32,
    /// Percent, summed over the process's GPU engines (capped at 100).
    pub gpu: f32,
}

#[derive(Clone, Default)]
pub struct StatsSnapshot {
    pub cpu: VecDeque<f32>,
    pub ram: VecDeque<f32>,
    pub gpu: VecDeque<f32>,
    pub ram_used_gb: f32,
    pub ram_total_gb: f32,
    pub gpu_available: bool,
    /// Per-process breakdown (only while the Performance view is open).
    pub top: Vec<ProcStat>,
    /// Bumps every time `top` is re-sampled.
    pub top_gen: u64,
}

#[derive(Clone)]
pub struct Stats {
    state: Arc<Mutex<StatsSnapshot>>,
    enabled: Arc<AtomicBool>,
    top_enabled: Arc<AtomicBool>,
    demo: Arc<AtomicBool>,
}

impl Stats {
    pub fn spawn(enabled: bool) -> Self {
        let state: Arc<Mutex<StatsSnapshot>> = Arc::default();
        let on = Arc::new(AtomicBool::new(enabled));
        let top = Arc::new(AtomicBool::new(false));
        let demo = Arc::new(AtomicBool::new(false));
        let (s, e, t, d) = (state.clone(), on.clone(), top.clone(), demo.clone());
        let _ = std::thread::Builder::new().name("sauron-stats".into()).spawn(move || worker(s, e, t, d));
        Self { state, enabled: on, top_enabled: top, demo }
    }

    /// Screenshot mode: a plausible, made-up machine instead of this one.
    pub fn set_demo(&self) {
        self.demo.store(true, Ordering::Relaxed);
        let Ok(mut s) = self.state.lock() else { return };
        let wave = |i: usize, base: f32, amp: f32, period: f32, bump: f32| {
            let t = i as f32;
            let w = base + amp * (t / period * std::f32::consts::TAU).sin() + 0.5 * amp * (t / (period * 0.37) * std::f32::consts::TAU).cos();
            let b = if (22..30).contains(&i) { bump } else { 0.0 };
            (w + b).clamp(1.0, 99.0)
        };
        s.cpu = (0..HISTORY).map(|i| wave(i, 18.0, 7.0, 23.0, 38.0)).collect();
        s.ram = (0..HISTORY).map(|i| wave(i, 58.0, 1.5, 40.0, 4.0)).collect();
        s.gpu = (0..HISTORY).map(|i| wave(i, 12.0, 6.0, 17.0, 55.0)).collect();
        s.ram_used_gb = 18.6;
        s.ram_total_gb = 32.0;
        s.gpu_available = true;
        let p = |name: &str, pids: usize, cpu: f32, ram_mb: f32, gpu: f32| ProcStat { name: name.into(), pids, cpu, ram_mb, gpu };
        s.top = vec![
            p(per_os!(win: "BaradDur.exe", mac: "Barad-dur"), 1, 41.2, 5214.0, 71.0),
            p(per_os!(win: "chrome.exe", mac: "Google Chrome"), 23, 9.8, 2890.0, 6.0),
            p(per_os!(win: "Code.exe", mac: "Visual Studio Code"), 7, 4.1, 1320.0, 2.0),
            p(per_os!(win: "Discord.exe", mac: "Discord"), 5, 2.6, 612.0, 3.0),
            p(per_os!(win: "steam.exe", mac: "Steam"), 4, 1.9, 540.0, 0.0),
            p(per_os!(win: "steamwebhelper.exe", mac: "Steam Helper"), 6, 1.2, 480.0, 1.0),
            p(per_os!(win: "Spotify.exe", mac: "Spotify"), 4, 0.9, 360.0, 0.0),
            p(per_os!(win: "dwm.exe", mac: "WindowServer"), 1, 1.4, 142.0, 4.0),
            p(per_os!(win: "explorer.exe", mac: "Finder"), 1, 0.4, 210.0, 0.0),
            p(per_os!(win: "sauron.exe", mac: "Sauron"), 1, 0.3, 96.0, 0.5),
            p(per_os!(win: "OneDrive.exe", mac: "OneDrive"), 1, 0.1, 88.0, 0.0),
            p(per_os!(win: "svchost.exe", mac: "mds_stores"), 68, 0.6, 1210.0, 0.0),
        ];
        s.top_gen += 1;
    }

    pub fn set_enabled(&self, on: bool) {
        self.enabled.store(on, Ordering::Relaxed);
    }

    /// Per-process sampling costs a few ms per second; only on while someone looks at it.
    pub fn set_top_enabled(&self, on: bool) {
        self.top_enabled.store(on, Ordering::Relaxed);
    }

    pub fn snapshot(&self) -> StatsSnapshot {
        self.state.lock().map(|s| s.clone()).unwrap_or_default()
    }
}

fn worker(state: Arc<Mutex<StatsSnapshot>>, enabled: Arc<AtomicBool>, top_enabled: Arc<AtomicBool>, demo: Arc<AtomicBool>) {
    let mut cpu = CpuSampler::default();
    let mut procs = ProcSampler::new();
    let mut gpu: Option<GpuSampler> = None;
    let mut gpu_tried = false;
    loop {
        std::thread::sleep(Duration::from_secs(1));
        if demo.load(Ordering::Relaxed) {
            continue;
        }
        let want_top = top_enabled.load(Ordering::Relaxed);
        if !enabled.load(Ordering::Relaxed) && !want_top {
            procs.prev.clear();
            continue;
        }
        if !gpu_tried {
            gpu_tried = true;
            gpu = GpuSampler::new();
            if gpu.is_none() {
                log::info!("GPU counters unavailable");
            }
        }
        let cpu_pct = cpu.sample();
        let (ram_pct, used, total) = memory();
        let gpu_sample = gpu.as_ref().and_then(|g| g.sample());
        let top = want_top.then(|| procs.sample(gpu_sample.as_ref().map(|s| &s.by_pid)));
        if let Ok(mut s) = state.lock() {
            push(&mut s.cpu, cpu_pct.unwrap_or(0.0));
            push(&mut s.ram, ram_pct);
            push(&mut s.gpu, gpu_sample.as_ref().map_or(0.0, |g| g.total));
            s.ram_used_gb = used;
            s.ram_total_gb = total;
            s.gpu_available = gpu.is_some();
            if let Some(top) = top {
                s.top = top;
                s.top_gen += 1;
            }
        }
    }
}

fn push(q: &mut VecDeque<f32>, v: f32) {
    if q.len() >= HISTORY {
        q.pop_front();
    }
    q.push_back(v.clamp(0.0, 100.0));
}

#[cfg(test)]
mod tests {
    use std::time::Instant;

    use super::*;

    #[test]
    fn per_process_sampling_sees_this_process() {
        let mut s = ProcSampler::new();
        let _ = s.sample(None);
        // Burn a little CPU so the second sample has something to measure.
        let t = Instant::now();
        let mut x = 0u64;
        while t.elapsed() < Duration::from_millis(250) {
            x = x.wrapping_mul(31).wrapping_add(7);
        }
        assert!(x != 1);
        let procs = s.sample(None);
        assert!(!procs.is_empty());
        let me = std::env::current_exe().unwrap();
        let my_name = me.file_name().unwrap().to_string_lossy().to_lowercase();
        let mine = procs.iter().find(|p| p.name.to_lowercase() == my_name).expect("own process listed");
        assert!(mine.ram_mb > 0.0);
        assert!(mine.cpu > 0.0, "cpu delta should be positive after a busy loop");
    }
}
