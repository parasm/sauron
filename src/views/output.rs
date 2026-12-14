//! Output of a `fullOutput` script command: a terminal-like pane with the captured text.

use super::{AppCmd, Detail, DetailBody, Outcome, Row, RowIcon, View, ViewAction, ViewCtx};

pub struct OutputView {
    script_id: String,
    args: Vec<String>,
    title: String,
    rows: Vec<Row>,
    text: String,
    ok: bool,
    running: bool,
}

impl OutputView {
    pub fn running(script_id: String, args: Vec<String>, title: String) -> Self {
        let mut v = Self { script_id, args, title, rows: Vec::new(), text: String::new(), ok: true, running: true };
        v.refresh_rows();
        v
    }

    /// Called by the launcher when the script finishes.
    pub fn finish(&mut self, text: String, ok: bool) {
        self.text = text;
        self.ok = ok;
        self.running = false;
        self.refresh_rows();
    }

    pub fn is_running(&self) -> bool {
        self.running
    }

    fn refresh_rows(&mut self) {
        let tile = egui::Color32::from_rgb(0x3d, 0x5a, 0x74);
        let (title, glyph) = if self.running {
            ("Running…".to_owned(), "⏳")
        } else if self.ok {
            ("Finished".to_owned(), "✓")
        } else {
            ("Failed".to_owned(), "✕")
        };
        let mut r = Row::new(title);
        r.subtitle = self.title.clone();
        r.icon = RowIcon::Glyph(glyph.into(), tile);
        self.rows = vec![r];
    }
}

impl View for OutputView {
    fn title(&self) -> String {
        "Script Output".into()
    }

    fn placeholder(&self) -> String {
        "Esc to go back".into()
    }

    fn update(&mut self, _ctx: &ViewCtx, _query: &str) {}

    fn rows(&self) -> &[Row] {
        &self.rows
    }

    fn has_detail(&self) -> bool {
        true
    }

    fn detail(&mut self, _ctx: &ViewCtx, _index: usize) -> Option<Detail> {
        let body = if self.running { "Waiting for the script…".to_owned() } else if self.text.trim().is_empty() { "(no output)".to_owned() } else { self.text.clone() };
        Some(Detail { body: DetailBody::Mono(body), metadata: Vec::new() })
    }

    fn actions(&self, _index: usize) -> Vec<ViewAction> {
        vec![ViewAction::new("Copy Output"), ViewAction::new("Run Again")]
    }

    fn run(&mut self, _ctx: &ViewCtx, _index: usize, action: usize) -> Outcome {
        match action {
            0 => match arboard::Clipboard::new().and_then(|mut c| c.set_text(self.text.clone())) {
                Ok(()) => Outcome::Toast("Output copied".into()),
                Err(e) => Outcome::Toast(format!("Clipboard error: {e}")),
            },
            _ => Outcome::App(AppCmd::RunScriptWith { id: self.script_id.clone(), args: self.args.clone() }),
        }
    }

    fn as_any_mut(&mut self) -> Option<&mut dyn std::any::Any> {
        Some(self)
    }
}

impl OutputView {
    pub fn script_id(&self) -> &str {
        &self.script_id
    }
}
