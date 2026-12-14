//! Remembers what you pick, so the Eye learns your habits.
//! Two signals: how often/recently an item was used, and which item you chose for a given query.

use std::collections::HashMap;
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use crate::platform::paths;

#[derive(Default, Serialize, Deserialize)]
pub struct Frecency {
    items: HashMap<String, Usage>,
    /// query (lower-case) -> item id -> times chosen
    queries: HashMap<String, HashMap<String, u32>>,
    /// Recent searches that led to an action, newest first (↑ on an empty bar).
    #[serde(default)]
    history: Vec<String>,
}

#[derive(Default, Clone, Copy, Serialize, Deserialize)]
struct Usage {
    count: u32,
    last: u64,
}

fn now_secs() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

impl Frecency {
    pub fn load() -> Self {
        std::fs::read_to_string(paths::frecency_file())
            .ok()
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or_default()
    }

    pub fn save(&self) {
        match serde_json::to_string(self) {
            Ok(json) => {
                if let Err(e) = std::fs::write(paths::frecency_file(), json) {
                    log::warn!("could not save frecency: {e}");
                }
            }
            Err(e) => log::warn!("could not serialise frecency: {e}"),
        }
    }

    pub fn record(&mut self, id: &str, query: &str) {
        let usage = self.items.entry(id.to_owned()).or_default();
        usage.count = usage.count.saturating_add(1);
        usage.last = now_secs();
        let typed = query.trim();
        if !typed.is_empty() {
            self.history.retain(|h| h != typed);
            self.history.insert(0, typed.to_owned());
            self.history.truncate(30);
        }
        let q = typed.to_lowercase();
        if !q.is_empty() {
            *self.queries.entry(q).or_default().entry(id.to_owned()).or_default() += 1;
            if self.queries.len() > 4000 {
                // Keep the file small: forget one-off queries.
                self.queries.retain(|_, m| m.values().sum::<u32>() > 1);
            }
        }
    }

    pub fn history(&self) -> &[String] {
        &self.history
    }

    pub fn reset(&mut self, id: &str) {
        self.items.remove(id);
        for m in self.queries.values_mut() {
            m.remove(id);
        }
    }

    /// Ranking bonus, in the same units as fuzzy-match scores.
    pub fn bonus(&self, id: &str, query: &str) -> f32 {
        let mut bonus = 0.0;
        if let Some(u) = self.items.get(id) {
            let age_h = now_secs().saturating_sub(u.last) as f32 / 3600.0;
            let recency = match age_h {
                h if h < 4.0 => 1.0,
                h if h < 24.0 => 0.8,
                h if h < 24.0 * 7.0 => 0.6,
                h if h < 24.0 * 30.0 => 0.4,
                _ => 0.2,
            };
            bonus += 22.0 * (1.0 + u.count as f32).ln() * recency;
        }
        let q = query.trim().to_lowercase();
        if !q.is_empty()
            && let Some(n) = self.queries.get(&q).and_then(|m| m.get(id))
        {
            bonus += 45.0 * (1.0 + *n as f32).ln();
        }
        bonus
    }
}
