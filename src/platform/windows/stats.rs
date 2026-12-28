//! CPU, memory, per-process and GPU samplers. GPU usage uses the same method as Task
//! Manager: PDH "GPU Engine" counters.

use std::collections::HashMap;
use std::time::Instant;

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

use crate::platform::stats::ProcStat;

fn filetime_u64(f: FILETIME) -> u64 {
    ((f.dwHighDateTime as u64) << 32) | f.dwLowDateTime as u64
}

#[derive(Default)]
pub struct CpuSampler {
    last: Option<(u64, u64)>, // (idle, total)
}

impl CpuSampler {
    pub fn sample(&mut self) -> Option<f32> {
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

/// (percent used, GB used, GB total).
pub fn memory() -> (f32, f32, f32) {
    let mut m = MEMORYSTATUSEX { dwLength: std::mem::size_of::<MEMORYSTATUSEX>() as u32, ..Default::default() };
    if unsafe { GlobalMemoryStatusEx(&mut m) }.is_err() {
        return (0.0, 0.0, 0.0);
    }
    let gb = |b: u64| b as f32 / (1024.0 * 1024.0 * 1024.0);
    (m.dwMemoryLoad as f32, gb(m.ullTotalPhys - m.ullAvailPhys), gb(m.ullTotalPhys))
}

/// Per-process CPU (from GetProcessTimes deltas) and working set, grouped by executable.
pub struct ProcSampler {
    pub prev: HashMap<u32, (u64, Instant)>,
    cores: f32,
}

impl ProcSampler {
    pub fn new() -> Self {
        let mut info = SYSTEM_INFO::default();
        unsafe { GetSystemInfo(&mut info) };
        Self { prev: HashMap::new(), cores: (info.dwNumberOfProcessors.max(1)) as f32 }
    }

    pub fn sample(&mut self, gpu_by_pid: Option<&HashMap<u32, f32>>) -> Vec<ProcStat> {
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

pub struct GpuSample {
    pub total: f32,
    pub by_pid: HashMap<u32, f32>,
}

pub struct GpuSampler {
    query: PDH_HQUERY,
    counter: PDH_HCOUNTER,
}

impl GpuSampler {
    pub fn new() -> Option<Self> {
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
    pub fn sample(&self) -> Option<GpuSample> {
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
