//! Close Background Apps: shows exactly what would be closed, and what is kept and why,
//! before a single process is touched. Processes are grouped by executable (a browser is one
//! row, not thirty). Enter closes the lot; per-row actions keep an app this once or add it
//! to the whitelist in Settings → Gaming.

use std::collections::BTreeMap;

use sauron_gaming::processes::{KeepReason, KillPlan, ProcessInfo, whitelist_entries_for};

use super::{AppCmd, Detail, DetailBody, Outcome, Row, RowIcon, View, ViewAction, ViewCtx, tile};
use crate::config::GamingConfig;
use crate::gaming;
use crate::platform::wording::{self, per_os};
use crate::theme::{Palette, lerp};

/// One executable's processes, on either side of the plan.
struct Group {
    exe: String,
    pids: usize,
    bytes: u64,
    has_window: bool,
    path: String,
    /// `None` = will be closed; otherwise why it is kept.
    kept: Option<KeepReason>,
}

pub struct CloseAppsView {
    cfg: GamingConfig,
    extra_keep: Vec<String>,
    /// `--demo`: a fixed plan instead of this machine's processes.
    fixed: Option<KillPlan>,
    plan: KillPlan,
    groups: Vec<Group>,
    /// Row index → group index.
    shown: Vec<usize>,
    rows: Vec<Row>,
    palette: Palette,
    seen: Option<String>,
    dirty: bool,
}

impl CloseAppsView {
    pub fn new(cfg: GamingConfig, palette: Palette) -> Self {
        let mut v = Self { cfg, extra_keep: Vec::new(), fixed: None, plan: KillPlan::default(), groups: Vec::new(), shown: Vec::new(), rows: Vec::new(), palette, seen: None, dirty: true };
        v.replan();
        v
    }

    /// A view over a given plan (screenshots / tests); nothing is read from the system.
    pub fn with_plan(cfg: GamingConfig, palette: Palette, plan: KillPlan) -> Self {
        let mut v = Self::new(cfg, palette);
        v.fixed = Some(plan);
        v.replan();
        v
    }

    fn replan(&mut self) {
        self.plan = match &self.fixed {
            Some(p) => p.clone(),
            None => gaming::plan(&self.cfg, &self.extra_keep),
        };
        let mut map: BTreeMap<(bool, String), Group> = BTreeMap::new();
        let kill = self.plan.kill.iter().map(|p| (p, None));
        let keep = self.plan.keep.iter().map(|(p, r)| (p, Some(r.clone())));
        for (p, kept) in kill.chain(keep) {
            let key = (kept.is_some(), p.exe_name.to_lowercase());
            let g = map.entry(key).or_insert_with(|| Group {
                exe: p.exe_name.clone(),
                pids: 0,
                bytes: 0,
                has_window: false,
                path: p.exe_path.as_ref().map(|x| x.to_string_lossy().into_owned()).unwrap_or_default(),
                kept,
            });
            g.pids += 1;
            g.bytes += p.working_set_bytes;
            g.has_window |= p.has_visible_window;
        }
        let mut groups: Vec<Group> = map.into_values().collect();
        // To-close first, then kept; biggest first within each.
        groups.sort_by(|a, b| a.kept.is_some().cmp(&b.kept.is_some()).then(b.bytes.cmp(&a.bytes)));
        self.groups = groups;
        self.dirty = true;
    }

    fn rebuild(&mut self, query: &str) {
        let q = query.trim().to_lowercase();
        let p = self.palette;
        self.shown.clear();
        self.rows.clear();
        let apps = self.groups.iter().filter(|g| g.kept.is_none()).count();
        let kill_section = format!("Will close · {} app{} · {} process{} · ~{}", apps, plural(apps), self.plan.kill.len(), if self.plan.kill.len() == 1 { "" } else { "es" }, gaming::mb(self.plan.freed_bytes_estimate()));
        for (i, g) in self.groups.iter().enumerate() {
            if !q.is_empty() && !g.exe.to_lowercase().contains(&q) {
                continue;
            }
            // Without a filter, apps kept by a safety rule (Windows components, drivers,
            // elevated) are noise; with one, show everything that matches.
            if q.is_empty() && g.kept.as_ref().is_some_and(KeepReason::is_protection) {
                continue;
            }
            let mut r = Row::new(nice(&g.exe));
            let procs = if g.pids > 1 { format!(" · ×{}", g.pids) } else { String::new() };
            r.accessory = gaming::mb(g.bytes);
            match &g.kept {
                None => {
                    r.subtitle = format!("{}{procs}", if g.has_window { "has a window" } else { "background" });
                    r.icon = RowIcon::Glyph("✕".into(), lerp(tile(&p), p.danger, 0.45));
                    r.section = Some(kill_section.clone());
                }
                Some(reason) => {
                    let why = if nice(&g.exe).eq_ignore_ascii_case("sauron") { "this is Sauron".to_owned() } else { reason.to_string() };
                    r.subtitle = format!("{why}{procs}");
                    r.icon = RowIcon::Glyph("✓".into(), lerp(tile(&p), p.ok, 0.35));
                    r.section = Some("Kept".into());
                }
            }
            self.rows.push(r);
            self.shown.push(i);
        }
    }

    /// Removes the whitelist entries that keep an app. It may be listed in many ways: by its
    /// name, its bundle identifier, its path.
    fn stop_keeping(&mut self, exe: String) -> Outcome {
        let is_it = |p: &ProcessInfo| p.exe_name.eq_ignore_ascii_case(&exe);
        let processes: Vec<ProcessInfo> = self.plan.keep.iter().map(|(p, _)| p).filter(|p| is_it(p)).cloned().collect();
        let this_time = whitelist_entries_for(&self.extra_keep, &processes);
        self.extra_keep.retain(|w| !this_time.contains(w));
        let entries = whitelist_entries_for(&self.cfg.whitelist, &processes);
        if let Some(entry) = entries.iter().find(|e| covers_more(e)) {
            return Outcome::App(AppCmd::EditWhitelist { exe, entry: entry.clone() });
        }
        self.cfg.whitelist.retain(|w| !entries.contains(w));
        self.replan();
        if entries.is_empty() {
            return Outcome::Toast(format!("{exe} isn't kept any more"));
        }
        Outcome::App(AppCmd::StopKeeping { exe, entries })
    }

    fn group(&self, row: usize) -> Option<&Group> {
        self.shown.get(row).and_then(|&i| self.groups.get(i))
    }
}

/// Whether a whitelist entry is a wildcard or a folder, which may keep other apps as well.
fn covers_more(entry: &str) -> bool {
    let is_path = entry.contains(['/', '\\']);
    let is_program = [".app", ".exe"].iter().any(|ext| entry.trim_end_matches('/').to_lowercase().ends_with(ext));
    entry.contains(['*', '?']) || (is_path && !is_program)
}

fn nice(exe: &str) -> String {
    wording::program_name(exe).to_owned()
}

fn plural(n: usize) -> &'static str {
    if n == 1 { "" } else { "s" }
}

impl View for CloseAppsView {
    fn title(&self) -> String {
        let apps = self.groups.iter().filter(|g| g.kept.is_none()).count();
        format!("Close Background Apps · {apps} app{} to close", plural(apps))
    }

    fn placeholder(&self) -> String {
        "Filter apps…".into()
    }

    fn update(&mut self, _ctx: &ViewCtx, query: &str) {
        if self.dirty || self.seen.as_deref() != Some(query) {
            self.seen = Some(query.to_owned());
            self.dirty = false;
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
        let g = self.group(index)?;
        let status = match &g.kept {
            None => per_os!(
                win: "Will be asked to close (like clicking ✕), then ended after 2 seconds if it hasn't.",
                mac: "Will be asked to quit (like ⌘Q). An app with unsaved work can still ask you to save, and is never forced.",
            )
            .to_owned(),
            Some(r) => format!("Kept: {r}."),
        };
        let whitelist = if self.cfg.whitelist.is_empty() { "empty".to_owned() } else { self.cfg.whitelist.join(", ") };
        let metadata = vec![
            ("Executable".to_owned(), g.exe.clone()),
            ("Path".to_owned(), if g.path.is_empty() { "unknown".into() } else { g.path.clone() }),
            ("Processes".to_owned(), g.pids.to_string()),
            ("Memory".to_owned(), gaming::mb(g.bytes)),
            ("Window".to_owned(), if g.has_window { "visible" } else { "none" }.to_owned()),
        ];
        Some(Detail {
            body: DetailBody::Text(format!(
                "{status}\n\n{} Always kept (Settings → Gaming): {whitelist}.",
                per_os!(win: "Windows, drivers, elevated apps and Sauron itself are never closed.", mac: "macOS itself, Finder, menu bar apps and Sauron are never closed.")
            )),
            metadata,
        })
    }

    fn actions(&self, index: usize) -> Vec<ViewAction> {
        let n = self.plan.kill.len();
        let apps = self.groups.iter().filter(|g| g.kept.is_none()).count();
        let mut v = vec![if n == 0 { ViewAction::new("Nothing to close") } else { ViewAction::destructive(format!("Close {apps} app{}", plural(apps))) }];
        if let Some(g) = self.group(index) {
            match &g.kept {
                None => {
                    v.push(ViewAction::new(format!("Keep {} this time", g.exe)));
                    v.push(ViewAction::new(format!("Always keep {}", g.exe)));
                }
                Some(KeepReason::Whitelisted) => v.push(ViewAction::new(format!("Remove {} from the whitelist", g.exe))),
                Some(_) => {}
            }
        }
        v.push(ViewAction::new("Gaming settings…"));
        v
    }

    fn run(&mut self, _ctx: &ViewCtx, index: usize, action: usize) -> Outcome {
        let labels = self.actions(index);
        let Some(label) = labels.get(action).map(|a| a.label.clone()) else { return Outcome::Stay };
        if label.starts_with("Close ") {
            return Outcome::App(AppCmd::RunKillPlan(self.plan.clone()));
        }
        if label == "Nothing to close" {
            return Outcome::Toast("Nothing to close".into());
        }
        if label == "Gaming settings…" {
            return Outcome::App(AppCmd::OpenSettings(Some("gaming".into())));
        }
        let Some(exe) = self.group(index).map(|g| g.exe.clone()) else { return Outcome::Stay };
        if label.starts_with("Keep ") {
            self.extra_keep.push(exe.clone());
            self.replan();
            return Outcome::Toast(format!("{exe} kept this time"));
        }
        if label.starts_with("Always keep ") {
            if !self.cfg.whitelist.iter().any(|w| w.eq_ignore_ascii_case(&exe)) {
                self.cfg.whitelist.push(exe.clone());
            }
            self.replan();
            return Outcome::App(AppCmd::AlwaysKeep(exe));
        }
        if label.starts_with("Remove ") {
            return self.stop_keeping(exe);
        }
        Outcome::Stay
    }

    fn empty_text(&self) -> String {
        if self.seen.as_deref().is_some_and(|q| !q.trim().is_empty()) {
            "No running app matches".into()
        } else if self.groups.is_empty() {
            "Reading processes…".into()
        } else {
            "Nothing to close: everything running is protected, whitelisted or in front".into()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::covers_more;

    #[test]
    fn wildcards_and_folders_cover_more_than_one_app() {
        for entry in ["Spot*", "/Applications/Games/**", "~/Games", r"C:\Games\**", "/usr/local/bin/tool"] {
            assert!(covers_more(entry), "{entry}");
        }
        for entry in ["Spotify", "com.spotify.client", "/Applications/Spotify.app", "/Applications/Spotify.app/", "steam.exe", r"C:\Steam\steam.exe"] {
            assert!(!covers_more(entry), "{entry}");
        }
    }
}
