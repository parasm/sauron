//! CPU, memory, per-process and GPU samplers, using the same sources as Activity Monitor
//! where they are open to ordinary apps: Mach host statistics, libproc and the graphics
//! driver's counters in the I/O registry. None of them needs a permission.

use std::cell::RefCell;
use std::collections::HashMap;
use std::process::{Command, Stdio};
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use objc2::rc::Retained;
use objc2::runtime::AnyObject;
use objc2_core_foundation::{CFDictionary, CFRetained, CFString, CFType};
use objc2_foundation::{NSArray, NSDictionary, NSNumber, NSString};
use objc2_io_kit::{
    IOIteratorNext, IOObjectRelease, IORegistryEntryCreateCFProperty, IORegistryEntryGetChildIterator,
    IOServiceGetMatchingServices, IOServiceMatching, io_iterator_t, io_object_t, kIOMainPortDefault, kIOServicePlane,
};

use crate::platform::stats::ProcStat;

#[allow(deprecated)] // the mach2 crate would be a dependency for this one call
fn host() -> libc::mach_port_t {
    // Each call to mach_host_self adds a reference to the port, so ask once.
    static HOST: OnceLock<libc::mach_port_t> = OnceLock::new();
    // SAFETY: no preconditions.
    *HOST.get_or_init(|| unsafe { libc::mach_host_self() })
}

#[derive(Default)]
pub struct CpuSampler {
    /// User, system, idle and nice ticks; the counters are 32-bit and wrap.
    last: Option<[u32; 4]>,
}

impl CpuSampler {
    pub fn sample(&mut self) -> Option<f32> {
        let mut ticks = [0u32; libc::CPU_STATE_MAX as usize];
        let mut count = libc::HOST_CPU_LOAD_INFO_COUNT;
        // SAFETY: the buffer holds `count` integers, the size of this flavour.
        let status = unsafe { libc::host_statistics64(host(), libc::HOST_CPU_LOAD_INFO, ticks.as_mut_ptr().cast(), &mut count) };
        if status != libc::KERN_SUCCESS {
            return None;
        }
        let pct = self.last.and_then(|last| busy_percent(&last, &ticks));
        self.last = Some(ticks);
        pct
    }
}

fn busy_percent(last: &[u32; 4], now: &[u32; 4]) -> Option<f32> {
    let delta: Vec<u64> = now.iter().zip(last).map(|(n, l)| u64::from(n.wrapping_sub(*l))).collect();
    let total: u64 = delta.iter().sum();
    (total > 0).then(|| 100.0 * (1.0 - delta[libc::CPU_STATE_IDLE as usize] as f32 / total as f32))
}

fn total_memory() -> u64 {
    static TOTAL: OnceLock<u64> = OnceLock::new();
    *TOTAL.get_or_init(|| {
        let (mut bytes, mut len) = (0u64, std::mem::size_of::<u64>());
        // SAFETY: hw.memsize is a 64-bit integer.
        let ok = unsafe { libc::sysctlbyname(c"hw.memsize".as_ptr(), (&raw mut bytes).cast(), &mut len, std::ptr::null_mut(), 0) };
        if ok == 0 { bytes } else { 0 }
    })
}

/// (percent used, GB used, GB total). "Used" is Activity Monitor's figure: app memory,
/// wired and compressed, but not the file cache.
pub fn memory() -> (f32, f32, f32) {
    // SAFETY: plain old data, filled in below.
    let mut vm: libc::vm_statistics64 = unsafe { std::mem::zeroed() };
    let mut count = libc::HOST_VM_INFO64_COUNT;
    // SAFETY: the buffer is `count` integers long.
    let status = unsafe { libc::host_statistics64(host(), libc::HOST_VM_INFO64, (&raw mut vm).cast(), &mut count) };
    let total = total_memory();
    if status != libc::KERN_SUCCESS || total == 0 {
        return (0.0, 0.0, 0.0);
    }
    // SAFETY: set by the kernel before main, constant afterwards.
    let page = unsafe { libc::vm_page_size } as u64;
    let app = u64::from(vm.internal_page_count).saturating_sub(u64::from(vm.purgeable_count));
    let used = ((app + u64::from(vm.wire_count) + u64::from(vm.compressor_page_count)) * page).min(total);
    let gb = |b: u64| b as f32 / (1024.0 * 1024.0 * 1024.0);
    ((used as f64 / total as f64 * 100.0) as f32, gb(used), gb(total))
}

/// CPU time and resident memory of every process, as `ps` prints them. `ps` may look at
/// processes of other users (WindowServer, Spotlight…), which this process may not.
fn ps() -> HashMap<i32, (Duration, u64)> {
    let out = Command::new("/bin/ps").args(["-axo", "pid=,rss=,time="]).env("LC_ALL", "C").stdin(Stdio::null()).output();
    match out {
        Ok(out) => String::from_utf8_lossy(&out.stdout).lines().filter_map(parse_ps).collect(),
        Err(e) => {
            log::debug!("ps failed: {e}");
            HashMap::new()
        }
    }
}

/// `  171  88224 108:13.91` → pid, (CPU time, resident bytes).
fn parse_ps(line: &str) -> Option<(i32, (Duration, u64))> {
    let mut cols = line.split_whitespace();
    let pid = cols.next()?.parse().ok()?;
    let rss_kb: u64 = cols.next()?.parse().ok()?;
    let secs = cols.next()?.split(':').try_fold(0.0f64, |acc, part| part.parse::<f64>().ok().map(|v| acc * 60.0 + v))?;
    Some((pid, (Duration::try_from_secs_f64(secs).ok()?, rss_kb * 1024)))
}

/// Per-process CPU (from CPU time deltas) and memory, grouped by app: an app's helper
/// processes count towards the app.
pub struct ProcSampler {
    pub prev: HashMap<u32, (Duration, Instant)>,
    cores: f32,
}

impl ProcSampler {
    pub fn new() -> Self {
        Self { prev: HashMap::new(), cores: std::thread::available_parallelism().map_or(1, |n| n.get()) as f32 }
    }

    pub fn sample(&mut self, gpu_by_pid: Option<&HashMap<u32, f32>>) -> Vec<ProcStat> {
        // SAFETY: no preconditions.
        let me = unsafe { libc::getuid() };
        let others = ps();
        let now = Instant::now();
        let mut next = HashMap::new();
        let mut by_name: HashMap<String, ProcStat> = HashMap::new();
        for p in sauron_mac::process::list() {
            let (cpu_time, resident) =
                if p.uid == me { (p.cpu_time, p.resident_bytes) } else { others.get(&p.pid).copied().unwrap_or_default() };
            if p.name.is_empty() || resident == 0 {
                continue; // exited meanwhile
            }
            let pid = p.pid as u32;
            let cpu = self.prev.get(&pid).map_or(0.0, |(before, at)| {
                let wall = now.duration_since(*at).as_secs_f32();
                if wall > 0.0 { cpu_time.saturating_sub(*before).as_secs_f32() / wall / self.cores * 100.0 } else { 0.0 }
            });
            next.insert(pid, (cpu_time, now));
            let gpu = gpu_by_pid.and_then(|m| m.get(&pid)).copied().unwrap_or(0.0);
            let slot = by_name.entry(p.name.to_lowercase()).or_insert_with(|| ProcStat { name: p.name.clone(), ..Default::default() });
            slot.pids += 1;
            slot.cpu += cpu;
            slot.ram_mb += resident as f32 / (1024.0 * 1024.0);
            slot.gpu = (slot.gpu + gpu).min(100.0);
        }
        self.prev = next;
        by_name.into_values().collect()
    }
}

pub struct GpuSample {
    pub total: f32,
    pub by_pid: HashMap<u32, f32>,
}

/// An I/O registry object, released on drop.
struct IoObject(io_object_t);

impl Drop for IoObject {
    fn drop(&mut self) {
        IOObjectRelease(self.0);
    }
}

impl IoObject {
    fn new(raw: io_object_t) -> Option<Self> {
        (raw != 0).then_some(Self(raw))
    }

    fn next(&self) -> Option<IoObject> {
        IoObject::new(IOIteratorNext(self.0))
    }

    fn property(&self, key: &str) -> Option<CFRetained<CFType>> {
        // SAFETY: a valid registry entry; the property is returned retained.
        unsafe { IORegistryEntryCreateCFProperty(self.0, Some(&CFString::from_str(key)), None, 0) }
    }

    fn children(&self) -> Option<IoObject> {
        let mut plane = [0 as std::ffi::c_char; 128];
        for (dst, src) in plane.iter_mut().zip(kIOServicePlane.to_bytes()) {
            *dst = *src as std::ffi::c_char;
        }
        let mut iter: io_iterator_t = 0;
        // SAFETY: `plane` is a NUL-terminated io_name_t and `iter` a valid out pointer.
        let status = unsafe { IORegistryEntryGetChildIterator(self.0, plane.as_ptr().cast_mut().cast(), &mut iter) };
        (status == 0).then(|| IoObject::new(iter)).flatten()
    }
}

/// Foundation view of a property (CF and NS containers are the same objects).
fn as_object(value: &CFType) -> &AnyObject {
    value.as_ref()
}

fn number(dict: &NSDictionary, key: &str) -> Option<f64> {
    let value = dict.objectForKey(&NSString::from_str(key))?;
    value.downcast_ref::<NSNumber>().map(|n| n.as_f64())
}

fn accelerators() -> Vec<IoObject> {
    let mut iter: io_iterator_t = 0;
    // SAFETY: a valid matching dictionary (consumed by the call) and out pointer.
    let status = unsafe {
        let Some(matching) = IOServiceMatching(c"IOAccelerator".as_ptr()) else { return Vec::new() };
        let matching: CFRetained<CFDictionary> = CFRetained::cast_unchecked(matching);
        IOServiceGetMatchingServices(kIOMainPortDefault, Some(matching), &mut iter)
    };
    let Some(iter) = (status == 0).then(|| IoObject::new(iter)).flatten() else { return Vec::new() };
    std::iter::from_fn(|| iter.next()).collect()
}

/// GPU load as the driver reports it. The per-process share comes from the GPU time each
/// client has accumulated, so it needs two samples.
pub struct GpuSampler {
    prev: RefCell<(Option<Instant>, HashMap<u32, u64>)>,
}

impl GpuSampler {
    pub fn new() -> Option<Self> {
        let sampler = Self { prev: RefCell::default() };
        sampler.sample().map(|_| sampler)
    }

    pub fn sample(&self) -> Option<GpuSample> {
        let mut total: Option<f32> = None;
        let mut used: HashMap<u32, u64> = HashMap::new();
        for gpu in accelerators() {
            if let Some(stats) = gpu.property("PerformanceStatistics")
                && let Some(stats) = as_object(&stats).downcast_ref::<NSDictionary>()
                && let Some(pct) = number(stats, "Device Utilization %")
            {
                total = Some(total.unwrap_or(0.0).max(pct as f32));
            }
            let Some(clients) = gpu.children() else { continue };
            while let Some(client) = clients.next() {
                if let Some((pid, ns)) = client_usage(&client) {
                    *used.entry(pid).or_default() += ns;
                }
            }
        }
        let total = total?.clamp(0.0, 100.0);
        let now = Instant::now();
        let (at, before) = std::mem::replace(&mut *self.prev.borrow_mut(), (Some(now), used.clone()));
        let wall = at.map_or(0.0, |t| now.duration_since(t).as_nanos() as f32);
        let by_pid = if wall > 0.0 {
            used.iter()
                .filter_map(|(pid, ns)| {
                    let delta = ns.saturating_sub(*before.get(pid)?);
                    Some((*pid, (delta as f32 / wall * 100.0).min(100.0)))
                })
                .collect()
        } else {
            HashMap::new()
        };
        Some(GpuSample { total, by_pid })
    }
}

/// The process behind a GPU client and the GPU time it has used so far, in nanoseconds.
fn client_usage(client: &IoObject) -> Option<(u32, u64)> {
    let creator = client.property("IOUserClientCreator")?;
    let pid = parse_creator(&as_object(&creator).downcast_ref::<NSString>()?.to_string())?;
    let usage = client.property("AppUsage")?;
    let usage: &NSArray = as_object(&usage).downcast_ref::<NSArray>()?;
    let ns = usage
        .iter()
        .filter_map(|entry: Retained<AnyObject>| number(entry.downcast_ref::<NSDictionary>()?, "accumulatedGPUTime"))
        .sum::<f64>();
    Some((pid, ns as u64))
}

/// "pid 171, WindowServer" → 171.
fn parse_creator(s: &str) -> Option<u32> {
    s.strip_prefix("pid ")?.split(',').next()?.trim().parse().ok()
}


#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_ps_lines() {
        assert_eq!(parse_ps("    1  18080 108:13.91"), Some((1, (Duration::from_millis(6_493_910), 18080 * 1024))));
        assert_eq!(parse_ps(" 42 7 1:02:03"), Some((42, (Duration::from_secs(3723), 7168))));
        assert_eq!(parse_ps("garbage"), None);
        assert_eq!(parse_ps(""), None);
    }

    #[test]
    fn parses_gpu_clients() {
        assert_eq!(parse_creator("pid 171, WindowServer"), Some(171));
        assert_eq!(parse_creator("WindowServer"), None);
    }

    #[test]
    fn cpu_counters_may_wrap() {
        assert_eq!(busy_percent(&[u32::MAX - 24, 0, 0, 0], &[25, 0, 50, 0]), Some(50.0));
        assert_eq!(busy_percent(&[1, 2, 3, 4], &[1, 2, 3, 4]), None);
    }

    #[test]
    fn reads_this_machine() {
        let (pct, used, total) = memory();
        assert!(total >= 4.0 && used > 0.5 && used < total, "{used} of {total} GB");
        assert!((pct - used / total * 100.0).abs() < 0.5);
        let mut cpu = CpuSampler::default();
        assert_eq!(cpu.sample(), None);
        std::thread::sleep(Duration::from_millis(300));
        let load = cpu.sample().expect("second sample");
        assert!((0.0..=100.0).contains(&load), "{load}");
        assert!(ps().len() > 20);
    }

    /// A thread busy for the whole interval must show up as one core's worth of CPU.
    #[test]
    fn cpu_time_is_in_real_seconds() {
        let mut s = ProcSampler::new();
        let _ = s.sample(None);
        let t = Instant::now();
        let mut x = 0u64;
        while t.elapsed() < Duration::from_millis(400) {
            x = std::hint::black_box(x.wrapping_mul(31).wrapping_add(7));
        }
        let me = std::env::current_exe().unwrap();
        let name = sauron_mac::process::app_name_for_path(&me);
        let mine = s.sample(None).into_iter().find(|p| p.name == name).expect("own process listed");
        let one_core = 100.0 / s.cores;
        assert!(mine.cpu > one_core * 0.4, "{} of {one_core}", mine.cpu);
    }
}
