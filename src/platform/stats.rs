//! CPU, memory and GPU utilisation, sampled once a second while enabled, plus a
//! per-process breakdown (Task-Manager style) while the Performance view is open.
//! GPU usage uses the same method as Task Manager: PDH "GPU Engine" counters.

use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use windows::Win32::Foundation::{CloseHandle, FILETIME};
use windows::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW, TH32CS_SNAPPROCESS,
};
use windows::Win32::System::Performance::{
    PDH_FMT_COUNTERVALUE_ITEM_W, PDH_FMT_DOUBLE, PDH_HCOUNTER, PDH_HQUERY, PDH_MORE_DATA, PdhAddEnglishCounterW,
    PdhCloseQuery, PdhCollectQueryData, PdhGetFormattedCounterArrayW, PdhOpenQueryW,
};
use windows::Win32::System::ProcessStatus::{K32GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS};
use windows::Win32::System::SystemInformation::{GetSystemInfo, GlobalMemoryStatusEx, MEMORYSTATUSEX, SYSTEM_INFO};
use windows::Win32::System::Threading::{GetProcessTimes, GetSystemTimes, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION};
use windows::core::{PCWSTR, w};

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
            p("BaradDur.exe", 1, 41.2, 5214.0, 71.0),
            p("chrome.exe", 23, 9.8, 2890.0, 6.0),
            p("Code.exe", 7, 4.1, 1320.0, 2.0),
            p("Discord.exe", 5, 2.6, 612.0, 3.0),
            p("steam.exe", 4, 1.9, 540.0, 0.0),
            p("steamwebhelper.exe", 6, 1.2, 480.0, 1.0),
            p("Spotify.exe", 4, 0.9, 360.0, 0.0),
            p("dwm.exe", 1, 1.4, 142.0, 4.0),
            p("explorer.exe", 1, 0.4, 210.0, 0.0),
            p("sauron.exe", 1, 0.3, 96.0, 0.5),
            p("OneDrive.exe", 1, 0.1, 88.0, 0.0),
            p("svchost.exe", 68, 0.6, 1210.0, 0.0),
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

fn filetime_u64(f: FILETIME) -> u64 {
    ((f.dwHighDateTime as u64) << 32) | f.dwLowDateTime as u64
}

#[derive(Default)]
struct CpuSampler {
    last: Option<(u64, u64)>, // (idle, total)
}

impl CpuSampler {
    fn sample(&mut self) -> Option<f32> {
        let (mut idle, mut kernel, mut user) = (FILETIME::default(), FILETIME::default(), FILETIME::default());
        unsafe { GetSystemTimes(Some(&mut idle), Some(&mut kernel), Some(&mut user)) }.ok()?;
        let idle = filetime_u64(idle);
        let total = filetime_u64(kernel) + filetime_u64(user); // kernel time includes idle
        let pct = self.last.and_then(|(li, lt)| {
            let dt = total.saturating_sub(lt);
            (dt > 0).then(|| 100.0 * (1.0 - idle.saturating_sub(li) as f32 / dt as f32))
        });
        self.last = Some((idle, total));
        pct
    }
}

fn memory() -> (f32, f32, f32) {
    let mut m = MEMORYSTATUSEX { dwLength: std::mem::size_of::<MEMORYSTATUSEX>() as u32, ..Default::default() };
    if unsafe { GlobalMemoryStatusEx(&mut m) }.is_err() {
        return (0.0, 0.0, 0.0);
    }
    let gb = |b: u64| b as f32 / (1024.0 * 1024.0 * 1024.0);
    (m.dwMemoryLoad as f32, gb(m.ullTotalPhys - m.ullAvailPhys), gb(m.ullTotalPhys))
}

/// Per-process CPU (from GetProcessTimes deltas) and working set, grouped by executable.
struct ProcSampler {
    prev: HashMap<u32, (u64, Instant)>,
    cores: f32,
}

impl ProcSampler {
    fn new() -> Self {
        let mut info = SYSTEM_INFO::default();
        unsafe { GetSystemInfo(&mut info) };
        Self { prev: HashMap::new(), cores: (info.dwNumberOfProcessors.max(1)) as f32 }
    }

    fn sample(&mut self, gpu_by_pid: Option<&HashMap<u32, f32>>) -> Vec<ProcStat> {
        let now = Instant::now();
        let mut next: HashMap<u32, (u64, Instant)> = HashMap::new();
        let mut by_name: HashMap<String, ProcStat> = HashMap::new();
        unsafe {
            let Ok(snap) = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) else { return Vec::new() };
            let mut entry = PROCESSENTRY32W { dwSize: std::mem::size_of::<PROCESSENTRY32W>() as u32, ..Default::default() };
            if Process32FirstW(snap, &mut entry).is_ok() {
                loop {
                    let pid = entry.th32ProcessID;
                    let len = entry.szExeFile.iter().position(|&c| c == 0).unwrap_or(entry.szExeFile.len());
                    let name = String::from_utf16_lossy(&entry.szExeFile[..len]);
                    if pid > 4 && !name.is_empty() && name != "Memory Compression"
                        && let Ok(h) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid)
                    {
                        let (mut c, mut e, mut k, mut u) = (FILETIME::default(), FILETIME::default(), FILETIME::default(), FILETIME::default());
                        let mut cpu = 0.0;
                        if GetProcessTimes(h, &mut c, &mut e, &mut k, &mut u).is_ok() {
                            let t = filetime_u64(k) + filetime_u64(u);
                            if let Some((pt, pi)) = self.prev.get(&pid) {
                                let wall = now.duration_since(*pi).as_secs_f32();
                                if wall > 0.0 {
                                    cpu = (t.saturating_sub(*pt) as f32 / 1e7) / wall / self.cores * 100.0;
                                }
                            }
                            next.insert(pid, (t, now));
                        }
                        let mut pmc = PROCESS_MEMORY_COUNTERS { cb: std::mem::size_of::<PROCESS_MEMORY_COUNTERS>() as u32, ..Default::default() };
                        let ram_mb = if K32GetProcessMemoryInfo(h, &mut pmc, pmc.cb).as_bool() { pmc.WorkingSetSize as f32 / (1024.0 * 1024.0) } else { 0.0 };
                        let _ = CloseHandle(h);
                        let gpu = gpu_by_pid.and_then(|m| m.get(&pid)).copied().unwrap_or(0.0);
                        let key = name.to_lowercase();
                        let slot = by_name.entry(key).or_insert_with(|| ProcStat { name: name.clone(), ..Default::default() });
                        slot.pids += 1;
                        slot.cpu += cpu;
                        slot.ram_mb += ram_mb;
                        slot.gpu = (slot.gpu + gpu).min(100.0);
                    }
                    if Process32NextW(snap, &mut entry).is_err() {
                        break;
                    }
                }
            }
            let _ = CloseHandle(snap);
        }
        self.prev = next;
        by_name.into_values().collect()
    }
}

struct GpuSample {
    total: f32,
    by_pid: HashMap<u32, f32>,
}

struct GpuSampler {
    query: PDH_HQUERY,
    counter: PDH_HCOUNTER,
}

impl GpuSampler {
    fn new() -> Option<Self> {
        unsafe {
            let mut query = PDH_HQUERY::default();
            if PdhOpenQueryW(PCWSTR::null(), 0, &mut query) != 0 {
                return None;
            }
            let mut counter = PDH_HCOUNTER::default();
            if PdhAddEnglishCounterW(query, w!("\\GPU Engine(*)\\Utilization Percentage"), 0, &mut counter) != 0 {
                PdhCloseQuery(query);
                return None;
            }
            PdhCollectQueryData(query); // rate counters need a baseline
            Some(Self { query, counter })
        }
    }

    /// Total = busiest engine type across all processes (Task Manager's number); by_pid = per-process sum.
    fn sample(&self) -> Option<GpuSample> {
        unsafe {
            if PdhCollectQueryData(self.query) != 0 {
                return None;
            }
            let (mut bytes, mut count) = (0u32, 0u32);
            let status = PdhGetFormattedCounterArrayW(self.counter, PDH_FMT_DOUBLE, &mut bytes, &mut count, None);
            if status != PDH_MORE_DATA || bytes == 0 {
                return Some(GpuSample { total: 0.0, by_pid: HashMap::new() });
            }
            // u64 storage keeps the item array 8-byte aligned.
            let mut buf = vec![0u64; (bytes as usize).div_ceil(8)];
            let items = buf.as_mut_ptr() as *mut PDH_FMT_COUNTERVALUE_ITEM_W;
            if PdhGetFormattedCounterArrayW(self.counter, PDH_FMT_DOUBLE, &mut bytes, &mut count, Some(items)) != 0 {
                return None;
            }
            let mut by_engine: HashMap<String, f64> = HashMap::new();
            let mut by_pid: HashMap<u32, f32> = HashMap::new();
            for item in std::slice::from_raw_parts(items, count as usize) {
                if item.FmtValue.CStatus > 1 {
                    continue; // only VALID_DATA / NEW_DATA
                }
                let name = item.szName.to_string().unwrap_or_default();
                let value = item.FmtValue.Anonymous.doubleValue;
                let engine = name.rsplit("engtype_").next().unwrap_or_default().to_owned();
                *by_engine.entry(engine).or_default() += value;
                if let Some(pid) = name.strip_prefix("pid_").and_then(|s| s.split('_').next()).and_then(|s| s.parse::<u32>().ok()) {
                    *by_pid.entry(pid).or_default() += value as f32;
                }
            }
            let total = by_engine.values().copied().fold(0.0, f64::max).min(100.0) as f32;
            Some(GpuSample { total, by_pid })
        }
    }
}

impl Drop for GpuSampler {
    fn drop(&mut self) {
        unsafe {
            PdhCloseQuery(self.query);
        }
    }
}

#[cfg(test)]
mod tests {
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
