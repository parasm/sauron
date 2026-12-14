//! Natural-language calculator powered by fend: math, units, bases, percentages.

use std::time::{Duration, Instant};

use crate::search::{Action, ActionEntry, Icon, Item, Kind, Tone};

pub struct Calc {
    ctx: fend_core::Context,
}

struct Deadline(Instant);

impl fend_core::Interrupt for Deadline {
    fn should_interrupt(&self) -> bool {
        Instant::now() >= self.0
    }
}

impl Calc {
    pub fn new() -> Self {
        Self { ctx: fend_core::Context::new() }
    }

    /// Evaluates `query` if it looks like maths; `None` otherwise or on error.
    pub fn eval(&self, query: &str) -> Option<String> {
        let q = query.trim();
        let q = q.strip_prefix('=').unwrap_or(q).trim();
        if q.is_empty() || !q.chars().any(|c| c.is_ascii_digit()) {
            return None;
        }
        let deadline = Deadline(Instant::now() + Duration::from_millis(40));
        let result = fend_core::evaluate_preview_with_interrupt(q, &self.ctx, &deadline);
        let s = result.get_main_result().trim();
        (!s.is_empty()).then(|| s.to_owned())
    }

    pub fn item(query: &str, answer: &str) -> Item {
        let q = query.trim();
        Item::new("dyn:calc", answer, Kind::Calculator, Icon::Glyph("=", Tone::Ember))
            .subtitle(q)
            .action(ActionEntry::new("Copy Answer", Action::Copy(answer.to_owned())))
            .action(ActionEntry::new("Copy Equation", Action::Copy(format!("{q} = {answer}"))))
            .action(ActionEntry::new("Put Answer in Search Bar", Action::SetQuery(answer.to_owned())))
    }

    /// Whether the calculator result should outrank app matches for this query.
    pub fn is_explicit(query: &str) -> bool {
        let q = query.trim();
        q.starts_with('=')
            || q.chars().any(|c| "+-*/^%()=×÷".contains(c))
            || q.contains(' ')
            || q.chars().all(|c| c.is_ascii_digit() || c == '.' || c == ',')
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn evaluates_math_and_units() {
        let c = Calc::new();
        assert_eq!(c.eval("2+2").as_deref(), Some("4"));
        assert!(c.eval("12 ft to m").unwrap().contains('m'));
        assert!(c.eval("notepad").is_none());
        assert!(c.eval("").is_none());
    }

    /// Examples promised in the README.
    #[test]
    fn readme_examples() {
        let c = Calc::new();
        assert_eq!(c.eval("2^32").as_deref(), Some("4294967296"));
        assert_eq!(c.eval("15% of 80").as_deref(), Some("12"));
        assert_eq!(c.eval("0xff to decimal").as_deref(), Some("255"));
        assert_eq!(c.eval("12 ft to m").as_deref(), Some("3.6576 m"));
    }
}
