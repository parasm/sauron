//! AI Chat: the search bar is the composer, rows are your chats, the detail pane is
//! the transcript (streaming live). Keys live in Windows Credential Manager.

use std::sync::mpsc::{Receiver, channel};

use sauron_ai::{AiClient, AiEvent, AiStream, Chat, ChatStore, Message, NEW_CHAT_TITLE, QUICK_AI_SYSTEM_PROMPT, clean_title};

use super::{AppCmd, Detail, DetailBody, Outcome, Row, RowIcon, TranscriptMsg, View, ViewAction, ViewCtx, ago, tile};
use crate::config::AiConfig;
use crate::platform::wording::ENTER_KEY;
use crate::theme::Palette;

pub struct AiChatView {
    client: AiClient,
    store: ChatStore,
    provider: String,
    model: Option<String>,
    max_tokens: u32,
    copy_answers: bool,
    chats: Vec<Chat>,
    rows: Vec<Row>,
    /// Chat currently receiving an answer, with the text so far.
    stream: Option<Streaming>,
    /// Auto-title results from a background thread: (chat id, title).
    titles: Option<Receiver<(String, String)>>,
    /// Last failure, shown in the transcript.
    error: Option<(String, bool)>,
    /// Question to send as soon as the view is shown ("Ask AI" from the root search).
    pending: Option<String>,
    /// System prompt for new messages (Quick AI by default; AI commands use their own).
    system: String,
    select_request: Option<usize>,
    palette: Palette,
}

struct Streaming {
    chat_id: String,
    stream: AiStream,
    partial: String,
    first_exchange: bool,
    last_flush: std::time::Instant,
}

impl AiChatView {
    pub fn new(client: AiClient, store: ChatStore, cfg: &AiConfig, question: Option<String>, palette: Palette) -> Self {
        let mut v = Self {
            client,
            store,
            provider: cfg.provider.clone(),
            model: cfg.models.get(&cfg.provider).cloned(),
            max_tokens: cfg.max_tokens,
            copy_answers: cfg.copy_quick_answers,
            chats: Vec::new(),
            rows: Vec::new(),
            stream: None,
            titles: None,
            error: None,
            pending: question,
            system: QUICK_AI_SYSTEM_PROMPT.to_owned(),
            select_request: None,
            palette,
        };
        v.reload();
        v
    }

    /// Use a different system prompt (AI commands).
    pub fn with_system(mut self, system: impl Into<String>) -> Self {
        self.system = system.into();
        self
    }

    fn reload(&mut self) {
        self.chats = self.store.list().unwrap_or_default();
        let p = self.palette;
        let mut rows = Vec::with_capacity(self.chats.len() + 1);
        let mut new_row = Row::new("New chat");
        new_row.subtitle = format!("{}{}", self.provider_label(), self.model.as_deref().map(|m| format!(" · {m}")).unwrap_or_default());
        new_row.icon = RowIcon::Glyph("✨".into(), crate::theme::lerp(p.eye_deep, p.accent, 0.55));
        rows.push(new_row);
        for c in &self.chats {
            let mut r = Row::new(c.title.clone());
            r.subtitle = c.messages.iter().rev().find(|m| !m.content.trim().is_empty()).map(|m| one_line(&m.content, 70)).unwrap_or_default();
            r.accessory = if c.pinned { "📌".into() } else { ago(std::time::UNIX_EPOCH + std::time::Duration::from_millis(c.updated)) };
            r.icon = RowIcon::Glyph("💬".into(), tile(&p));
            rows.push(r);
        }
        self.rows = rows;
    }

    fn provider_label(&self) -> String {
        self.client.provider(&self.provider).map(|p| p.display_name).unwrap_or_else(|| self.provider.clone())
    }

    fn chat_at(&self, index: usize) -> Option<&Chat> {
        index.checked_sub(1).and_then(|i| self.chats.get(i))
    }

    /// Sends `text` to the chat at `index` (0 = a new chat). Returns the row to select.
    fn send(&mut self, ctx: &ViewCtx, index: usize, text: &str) -> Option<usize> {
        let text = text.trim();
        if text.is_empty() {
            return None;
        }
        if self.stream.is_some() {
            self.error = Some(("Wait for the current answer to finish (or press Esc to stop it).".into(), false));
            return None;
        }
        self.error = None;
        let chat = match self.chat_at(index).cloned() {
            Some(c) => c,
            None => match self.store.create(&self.provider, self.model.as_deref().unwrap_or("")) {
                Ok(c) => c,
                Err(e) => {
                    self.error = Some((e.to_string(), false));
                    return None;
                }
            },
        };
        let first_exchange = chat.messages.is_empty();
        let chat = match self.store.append(&chat.id, Message::user(text)) {
            Ok(c) => c,
            Err(e) => {
                self.error = Some((e.to_string(), false));
                return None;
            }
        };
        let mut request = chat.request(Some(self.system.clone()), self.max_tokens);
        if let Some(m) = &self.model {
            request = request.with_model(m.clone());
        }
        let _ = self.store.append(&chat.id, Message::assistant(""));
        let egui = ctx.egui.clone();
        let stream = self.client.stream_with_waker(request, move || egui.request_repaint());
        self.stream = Some(Streaming { chat_id: chat.id.clone(), stream, partial: String::new(), first_exchange, last_flush: std::time::Instant::now() });
        self.reload();
        self.chats.iter().position(|c| c.id == chat.id).map(|i| i + 1)
    }

    fn poll(&mut self) {
        let mut finished = false;
        if let Some(s) = &mut self.stream {
            while let Some(ev) = s.stream.try_recv() {
                match ev {
                    AiEvent::Delta(d) => s.partial.push_str(&d),
                    AiEvent::Done { stop_reason, .. } => {
                        if stop_reason.as_deref() == Some("refusal") {
                            self.error = Some(("The model declined to answer that.".into(), false));
                        }
                        finished = true;
                    }
                    AiEvent::Error(msg) => {
                        let needs_key = s.stream.error().is_some_and(|e| e.needs_key());
                        self.error = Some((msg, needs_key));
                        finished = true;
                    }
                }
            }
            if !finished && s.last_flush.elapsed().as_millis() > 500 && !s.partial.is_empty() {
                let _ = self.store.update_last_assistant(&s.chat_id, &s.partial);
                s.last_flush = std::time::Instant::now();
            }
        }
        if finished && let Some(s) = self.stream.take() {
            let _ = self.store.update_last_assistant(&s.chat_id, &s.partial);
            if self.copy_answers && !s.partial.is_empty() {
                let _ = arboard::Clipboard::new().and_then(|mut c| c.set_text(s.partial.clone()));
            }
            if s.first_exchange && !s.partial.is_empty() && let Ok(chat) = self.store.get(&s.chat_id) && chat.title == NEW_CHAT_TITLE && let Some(req) = chat.title_request() {
                let (tx, rx) = channel();
                self.titles = Some(rx);
                let client = self.client.clone();
                let id = s.chat_id.clone();
                let _ = std::thread::Builder::new().name("sauron-ai-title".into()).spawn(move || {
                    if let Ok(raw) = client.complete(req) {
                        let _ = tx.send((id, clean_title(&raw)));
                    }
                });
            }
            self.reload();
        }
        if let Some(rx) = &self.titles
            && let Ok((id, title)) = rx.try_recv()
        {
            let _ = self.store.rename(&id, &title);
            self.titles = None;
            self.reload();
        }
    }
}

impl Drop for AiChatView {
    fn drop(&mut self) {
        // Keep whatever arrived before the view closed; dropping the stream cancels it.
        if let Some(s) = self.stream.take()
            && !s.partial.is_empty()
        {
            let _ = self.store.update_last_assistant(&s.chat_id, &s.partial);
        }
    }
}

fn one_line(s: &str, max: usize) -> String {
    let joined: String = s.split_whitespace().collect::<Vec<_>>().join(" ");
    if joined.chars().count() > max { format!("{}…", joined.chars().take(max).collect::<String>()) } else { joined }
}

impl View for AiChatView {
    fn title(&self) -> String {
        "AI Chat".into()
    }

    fn placeholder(&self) -> String {
        format!("Message… ({ENTER_KEY} to send, ↑↓ to pick a chat)")
    }

    fn update(&mut self, ctx: &ViewCtx, _query: &str) {
        if let Some(q) = self.pending.take() {
            self.select_request = self.send(ctx, 0, &q);
        }
        self.poll();
    }

    fn take_selection_request(&mut self) -> Option<usize> {
        self.select_request.take()
    }

    fn rows(&self) -> &[Row] {
        &self.rows
    }

    fn has_detail(&self) -> bool {
        true
    }

    fn detail(&mut self, _ctx: &ViewCtx, index: usize) -> Option<Detail> {
        let mut msgs: Vec<TranscriptMsg> = Vec::new();
        let mut metadata = Vec::new();
        match self.chat_at(index) {
            Some(chat) => {
                for m in &chat.messages {
                    let mine = m.role == sauron_ai::Role::User;
                    let streaming_here = self.stream.as_ref().is_some_and(|s| s.chat_id == chat.id);
                    let is_last = std::ptr::eq(m, chat.messages.last().unwrap());
                    let text = if !mine && is_last && streaming_here {
                        let p = &self.stream.as_ref().unwrap().partial;
                        if p.is_empty() { "Thinking…".to_owned() } else { format!("{p}▍") }
                    } else if m.content.trim().is_empty() {
                        continue;
                    } else {
                        m.content.clone()
                    };
                    msgs.push(TranscriptMsg { mine, label: if mine { "You".into() } else { self.provider_label() }, text });
                }
                metadata.push(("Model".into(), if chat.model.is_empty() { "provider default".into() } else { chat.model.clone() }));
            }
            None => {
                msgs.push(TranscriptMsg {
                    mine: false,
                    label: "Sauron".into(),
                    text: format!("Ask anything. Type below and press {ENTER_KEY}; the answer streams here.\n\nAnswers go through your own API key straight to the provider (nothing passes through Sauron's servers; there are none)."),
                });
                let key_state = if self.client.provider(&self.provider).is_some_and(|p| p.kind.uses_key()) {
                    if sauron_ai::secrets::has_key(&self.provider) { "saved".to_owned() } else { crate::platform::wording::keys("missing (Ctrl+K → Set API Key…)") }
                } else {
                    "not needed".to_owned()
                };
                metadata.push(("Provider".into(), self.provider_label()));
                metadata.push(("API key".into(), key_state));
            }
        }
        if let Some((err, needs_key)) = &self.error {
            let hint = if *needs_key { crate::platform::wording::keys("\nCtrl+K → Set API Key… opens Settings.") } else { String::new() };
            msgs.push(TranscriptMsg { mine: false, label: "Error".into(), text: format!("{err}{hint}") });
        }
        Some(Detail { body: DetailBody::Transcript(msgs), metadata })
    }

    fn actions(&self, index: usize) -> Vec<ViewAction> {
        let mut v = vec![ViewAction::new("Send Message")];
        if let Some(chat) = self.chat_at(index) {
            v.push(ViewAction::new("Copy Last Answer"));
            v.push(ViewAction::new(if chat.pinned { "Unpin Chat" } else { "Pin Chat" }));
            v.push(ViewAction::destructive("Delete Chat"));
        }
        v.push(ViewAction::new("Set API Key…"));
        v
    }

    fn run(&mut self, ctx: &ViewCtx, index: usize, action: usize) -> Outcome {
        let is_chat = self.chat_at(index).is_some();
        match (action, is_chat) {
            (0, _) => {
                let text = ctx.query.to_owned();
                if text.trim().is_empty() {
                    return Outcome::Stay;
                }
                self.select_request = self.send(ctx, index, &text);
                Outcome::SetQuery(String::new())
            }
            (1, true) => {
                let answer = self.chat_at(index).and_then(|c| c.messages.iter().rev().find(|m| m.role == sauron_ai::Role::Assistant && !m.content.trim().is_empty())).map(|m| m.content.clone());
                match answer {
                    Some(a) => match arboard::Clipboard::new().and_then(|mut c| c.set_text(a)) {
                        Ok(()) => Outcome::Toast("Answer copied".into()),
                        Err(e) => Outcome::Toast(format!("Clipboard error: {e}")),
                    },
                    None => Outcome::Toast("No answer yet".into()),
                }
            }
            (2, true) => {
                if let Some(c) = self.chat_at(index) {
                    let _ = self.store.pin(&c.id, !c.pinned);
                }
                self.reload();
                Outcome::Stay
            }
            (3, true) => {
                if let Some(id) = self.chat_at(index).map(|c| c.id.clone()) {
                    if self.stream.as_ref().is_some_and(|s| s.chat_id == id) {
                        self.stream = None;
                    }
                    let _ = self.store.delete(&id);
                }
                self.reload();
                Outcome::Toast("Chat deleted".into())
            }
            _ => Outcome::App(AppCmd::OpenSettings(Some("features".into()))),
        }
    }

    fn empty_text(&self) -> String {
        String::new()
    }
}
