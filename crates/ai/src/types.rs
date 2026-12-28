//! Request, message and event types shared by every provider.

use serde::{Deserialize, Serialize};

/// `max_tokens` used when a request leaves it at 0.
pub const DEFAULT_MAX_TOKENS: u32 = 4096;

/// System prompt for Quick AI (one-shot answers in the search bar).
pub const QUICK_AI_SYSTEM_PROMPT: &str = concat!(
    "You are Quick AI inside Sauron, a keyboard launcher for ",
    platform_name!(),
    ". \
Answer the user's question directly and concisely: lead with the answer, then add only the detail that helps. \
Use Markdown sparingly (short lists, fenced code blocks for code). \
If the question is ambiguous, answer the most likely interpretation and mention the assumption in one short sentence."
);

/// Who wrote a message.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Role {
    /// The person using Sauron.
    User,
    /// The model.
    Assistant,
}

impl Role {
    /// Wire name used by every supported API (`"user"` / `"assistant"`).
    pub fn as_str(self) -> &'static str {
        match self {
            Role::User => "user",
            Role::Assistant => "assistant",
        }
    }
}

/// One turn of a conversation. Plain text only.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Message {
    /// Author.
    pub role: Role,
    /// Text content.
    pub content: String,
}

impl Message {
    /// A user message.
    pub fn user(content: impl Into<String>) -> Self {
        Self { role: Role::User, content: content.into() }
    }

    /// An assistant message.
    pub fn assistant(content: impl Into<String>) -> Self {
        Self { role: Role::Assistant, content: content.into() }
    }
}

/// A chat request, independent of provider.
///
/// Messages with empty (whitespace-only) content are skipped when the request is sent, so a
/// half-finished assistant placeholder in a stored chat doesn't cause a 400.
/// The last message should be from the user: current Claude models reject a trailing
/// assistant message ("prefill").
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ChatRequest {
    /// Which configured provider to use ([`crate::ProviderConfig::id`]).
    pub provider_id: String,
    /// Model id; `None` (or empty) uses the provider's `default_model`.
    pub model: Option<String>,
    /// Optional system prompt.
    pub system: Option<String>,
    /// Conversation so far, oldest first.
    pub messages: Vec<Message>,
    /// Output token cap. 0 means [`DEFAULT_MAX_TOKENS`]. Reasoning models (OpenAI GPT-5 family,
    /// Claude with adaptive thinking) spend part of this on hidden reasoning, so keep it generous.
    pub max_tokens: u32,
    /// Sampling temperature. Sent to OpenAI-style providers when set; **ignored for Anthropic**,
    /// whose API version 2026-10-21 rejects sampling parameters. Some OpenAI reasoning models
    /// also reject non-default values, so leave this `None` unless the user asked for it.
    pub temperature: Option<f32>,
}

impl Default for ChatRequest {
    fn default() -> Self {
        Self {
            provider_id: String::new(),
            model: None,
            system: None,
            messages: Vec::new(),
            max_tokens: DEFAULT_MAX_TOKENS,
            temperature: None,
        }
    }
}

impl ChatRequest {
    /// A request with the given provider and messages and default settings.
    pub fn new(provider_id: impl Into<String>, messages: Vec<Message>) -> Self {
        Self { provider_id: provider_id.into(), messages, ..Self::default() }
    }

    /// A Quick AI request: one question with [`QUICK_AI_SYSTEM_PROMPT`].
    pub fn quick(provider_id: impl Into<String>, question: impl Into<String>) -> Self {
        Self {
            system: Some(QUICK_AI_SYSTEM_PROMPT.to_owned()),
            ..Self::new(provider_id, vec![Message::user(question)])
        }
    }

    /// Builder-style model override.
    pub fn with_model(mut self, model: impl Into<String>) -> Self {
        self.model = Some(model.into());
        self
    }

    /// Builder-style system prompt.
    pub fn with_system(mut self, system: impl Into<String>) -> Self {
        self.system = Some(system.into());
        self
    }

    /// `max_tokens`, with 0 replaced by [`DEFAULT_MAX_TOKENS`].
    pub(crate) fn effective_max_tokens(&self) -> u32 {
        if self.max_tokens == 0 { DEFAULT_MAX_TOKENS } else { self.max_tokens }
    }

    /// Messages that will actually be sent (non-empty content).
    pub(crate) fn sendable_messages(&self) -> impl Iterator<Item = &Message> {
        self.messages.iter().filter(|m| !m.content.trim().is_empty())
    }

    /// System prompt, if present and non-empty.
    pub(crate) fn system_prompt(&self) -> Option<&str> {
        self.system.as_deref().filter(|s| !s.trim().is_empty())
    }
}

/// Token accounting reported by the provider at the end of a response.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Usage {
    /// Prompt tokens (for Anthropic this includes cache reads and writes).
    pub input_tokens: u64,
    /// Generated tokens (including hidden reasoning where the provider counts it).
    pub output_tokens: u64,
}

/// One event from an [`crate::AiStream`].
///
/// A stream yields any number of `Delta`s followed by exactly one `Done` or `Error`
/// (unless it was cancelled, after which nothing more is delivered).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AiEvent {
    /// More response text, to append to what came before.
    Delta(String),
    /// The response finished.
    Done {
        /// Provider's stop reason, e.g. `end_turn`/`max_tokens`/`refusal` (Anthropic) or
        /// `stop`/`length`/`content_filter` (OpenAI-style).
        stop_reason: Option<String>,
        /// Token counts, when the provider reported them.
        usage: Option<Usage>,
    },
    /// The request failed; the message is user-facing. See [`crate::AiStream::error`] for the
    /// structured [`crate::Error`].
    Error(String),
}

impl AiEvent {
    /// `true` for `Done` and `Error`.
    pub fn is_terminal(&self) -> bool {
        !matches!(self, AiEvent::Delta(_))
    }
}

/// A model offered by a provider.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModelInfo {
    /// Id to put in [`ChatRequest::model`].
    pub id: String,
    /// Name to show in pickers.
    pub display_name: String,
}

impl ModelInfo {
    /// Convenience constructor.
    pub fn new(id: impl Into<String>, display_name: impl Into<String>) -> Self {
        Self { id: id.into(), display_name: display_name.into() }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn request_helpers() {
        let mut r = ChatRequest::quick("anthropic", "what is 2+2?");
        assert_eq!(r.system.as_deref(), Some(QUICK_AI_SYSTEM_PROMPT));
        assert_eq!(r.messages, vec![Message::user("what is 2+2?")]);
        assert_eq!(r.effective_max_tokens(), DEFAULT_MAX_TOKENS);
        r.max_tokens = 0;
        assert_eq!(r.effective_max_tokens(), DEFAULT_MAX_TOKENS);
        r.messages.push(Message::assistant("  "));
        assert_eq!(r.sendable_messages().count(), 1);
        r.system = Some(" ".into());
        assert_eq!(r.system_prompt(), None);
        let r = ChatRequest::new("p", vec![]).with_model("m").with_system("s");
        assert_eq!((r.model.as_deref(), r.system.as_deref()), (Some("m"), Some("s")));
    }

    #[test]
    fn system_prompts_name_the_platform() {
        let platform = if cfg!(target_os = "macos") { "macOS" } else { "Windows" };
        for prompt in [QUICK_AI_SYSTEM_PROMPT, crate::COMMAND_SYSTEM_PROMPT] {
            assert!(prompt.contains(&format!("a keyboard launcher for {platform}. ")), "{prompt}");
            assert!(!prompt.contains('\n') && !prompt.contains("  "), "{prompt}");
        }
    }

    #[test]
    fn message_serde_uses_lowercase_roles() {
        let json = serde_json::to_string(&Message::assistant("hi")).unwrap();
        assert_eq!(json, r#"{"role":"assistant","content":"hi"}"#);
        let back: Message = serde_json::from_str(r#"{"role":"user","content":"yo"}"#).unwrap();
        assert_eq!(back, Message::user("yo"));
    }

    #[test]
    fn terminal_events() {
        assert!(!AiEvent::Delta("x".into()).is_terminal());
        assert!(AiEvent::Done { stop_reason: None, usage: None }.is_terminal());
        assert!(AiEvent::Error("x".into()).is_terminal());
    }
}
