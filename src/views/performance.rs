//! Performance: which programs are using the CPU, memory and GPU right now,
//! grouped by executable like Task Manager, sorted by the heaviest.

use super::{Detail, DetailBody, Outcome, Row, RowIcon, View, ViewAction, ViewCtx, tile};
use crate::platform::processes;
use crate::platform::stats::{ProcStat, Stats, StatsSnapshot};
use crate::theme::{Palette, lerp};

#[derive(Clone, Copy, PartialEq, Eq)]
enum SortBy {
    Cpu,
    Ram,
    Gpu,
}

impl SortBy {
    fn label(self) -> &'static str {
        match self {
            SortBy::Cpu => "CPU",
            SortBy::Ram => "Memory",
            SortBy::Gpu => "GPU",
        }
    }
}

pub struct PerformanceView {
    stats: Stats,
    sort: SortBy,
    procs: Vec<ProcStat>,
    rows: Vec<Row>,
    seen: Option<(u64, String, SortBy)>,
    snapshot: StatsSnapshot,
    palette: Palette,
}

impl PerformanceView {
    pub fn new(stats: Stats, palette: Palette) -> Self {
        stats.set_top_enabled(true);
        Self { stats, sort: SortBy::Cpu, procs: Vec::new(), rows: Vec::new(), seen: None, snapshot: StatsSnapshot::default(), palette }
    }

    fn rebuild(&mut self, query: &str) {
        let q = query.trim().to_lowercase();
        let mut procs: Vec<ProcStat> = self.snapshot.top.iter().filter(|p| q.is_empty() || p.name.to_lowercase().contains(&q)).cloned().collect();
        let key = |p: &ProcStat| match self.sort {
            SortBy::Cpu => p.cpu,
            SortBy::Ram => p.ram_mb,
            SortBy::Gpu => p.gpu,
        };
        procs.sort_by(|a, b| key(b).total_cmp(&key(a)).then_with(|| a.name.cmp(&b.name)));
        procs.truncate(40);
        let p = self.palette;
        self.rows = procs
            .iter()
            .map(|s| {
                let mut r = Row::new(s.name.trim_end_matches(".exe").trim_end_matches(".EXE").to_owned());
                r.subtitle = format!(
                    "{}{}",
                    match self.sort {
                        SortBy::Cpu => format!("{} · GPU {:.0}%", mb(s.ram_mb), s.gpu),
                        SortBy::Ram => format!("CPU {:.1}% · GPU {:.0}%", s.cpu, s.gpu),
                        SortBy::Gpu => format!("CPU {:.1}% · {}", s.cpu, mb(s.ram_mb)),
                    },
                    if s.pids > 1 { format!(" · ×{}", s.pids) } else { String::new() },
                );
                r.accessory = match self.sort {
                    SortBy::Cpu => format!("{:.1}% CPU", s.cpu),
                    SortBy::Ram => mb(s.ram_mb),
                    SortBy::Gpu => format!("{:.0}% GPU", s.gpu),
                };
                let heat = (key(s) / match self.sort {
                    SortBy::Ram => 2048.0,
                    _ => 50.0,
                })
                .clamp(0.0, 1.0);
                r.icon = RowIcon::Glyph(if heat > 0.5 { "🔥" } else { "▪" }.into(), lerp(tile(&p), p.accent, heat * 0.8));
                r
            })
            .collect();
        self.procs = procs;
    }
}

fn mb(v: f32) -> String {
    if v >= 1024.0 { format!("{:.2} GB", v / 1024.0) } else { format!("{v:.0} MB") }
}

impl Drop for PerformanceView {
    fn drop(&mut self) {
        self.stats.set_top_enabled(false);
    }
}

impl View for PerformanceView {
    fn title(&self) -> String {
        format!("Performance · by {}", self.sort.label())
    }

    fn placeholder(&self) -> String {
        "Filter programs…".into()
    }

    fn update(&mut self, _ctx: &ViewCtx, query: &str) {
        self.snapshot = self.stats.snapshot();
        let key = (self.snapshot.top_gen, query.to_owned(), self.sort);
        if self.seen.as_ref() != Some(&key) {
            self.seen = Some(key);
            self.rebuild(query);
        }
    }

    fn rows(&self) -> &[Row] {
        &self.rows
    }

    fn has_detail(&self) -> bool {
        true
    }

    fn detail(&mut self, _ctx: &ViewCtx, index: usize) -> Option<Detail> {
        let s = &self.snapshot;
        let last = |q: &std::collections::VecDeque<f32>| q.back().copied().unwrap_or(0.0);
        let mut metadata = vec![
            ("System CPU".to_owned(), format!("{:.0}%", last(&s.cpu))),
            ("System memory".to_owned(), format!("{:.1} / {:.1} GB ({:.0}%)", s.ram_used_gb, s.ram_total_gb, last(&s.ram))),
            ("System GPU".to_owned(), if s.gpu_available { format!("{:.0}%", last(&s.gpu)) } else { "n/a".into() }),
        ];
        let body = match self.procs.get(index) {
            Some(p) => {
                metadata.push((String::new(), String::new()));
                metadata.push((p.name.clone(), format!("{} process{}", p.pids, if p.pids == 1 { "" } else { "es" })));
                metadata.push(("CPU".into(), format!("{:.1}% of all cores", p.cpu)));
                metadata.push(("Memory".into(), format!("{} working set", mb(p.ram_mb))));
                metadata.push(("GPU".into(), format!("{:.0}%", p.gpu)));
                let bar = |v: f32, max: f32| {
                    let n = ((v / max).clamp(0.0, 1.0) * 24.0).round() as usize;
                    format!("{}{}", "█".repeat(n), "░".repeat(24 - n))
                };
                DetailBody::Mono(format!("CPU  {}  {:.1}%\nRAM  {}  {}\nGPU  {}  {:.0}%", bar(p.cpu, 100.0), p.cpu, bar(p.ram_mb, s.ram_total_gb * 1024.0), mb(p.ram_mb), bar(p.gpu, 100.0), p.gpu))
            }
            None => DetailBody::Text("Sampling…".into()),
        };
        Some(Detail { body, metadata })
    }

    fn actions(&self, index: usize) -> Vec<ViewAction> {
        let mut v = Vec::new();
        for s in [SortBy::Cpu, SortBy::Ram, SortBy::Gpu] {
            if s != self.sort {
                v.push(ViewAction::new(format!("Sort by {}", s.label())));
            }
        }
        if let Some(p) = self.procs.get(index) {
            if !processes::is_protected(&p.name) {
                v.push(ViewAction::destructive(format!("End Task: {}", p.name)));
            }
        }
        v
    }

    fn run(&mut self, _ctx: &ViewCtx, index: usize, action: usize) -> Outcome {
        let labels: Vec<String> = self.actions(index).into_iter().map(|a| a.label).collect();
        let Some(label) = labels.get(action) else { return Outcome::Stay };
        if let Some(sort) = label.strip_prefix("Sort by ") {
            self.sort = match sort {
                "Memory" => SortBy::Ram,
                "GPU" => SortBy::Gpu,
                _ => SortBy::Cpu,
            };
            return Outcome::Stay;
        }
        if let Some(name) = label.strip_prefix("End Task: ") {
            let (ok, failed) = processes::terminate_by_name(name);
            return Outcome::Toast(match (ok, failed) {
                (0, 0) => format!("{name} is already gone"),
                (n, 0) => format!("Ended {n} process{}", if n == 1 { "" } else { "es" }),
                (n, f) => format!("Ended {n}, couldn't end {f} (elevated?)"),
            });
        }
        Outcome::Stay
    }

    fn empty_text(&self) -> String {
        "Sampling processes… (first numbers appear after a second)".into()
    }
}
