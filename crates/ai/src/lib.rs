//! # sauron-ai
//!
//! Bring-your-own-key AI for Sauron: **Quick AI** answers in the search bar, **AI Chat**, and
//! **AI Commands** (saved prompts run on the selected text).
//!
//! * Local-only: requests go straight from this computer to the provider the user configured
//!   (Anthropic, OpenAI, OpenRouter, a local Ollama, or any OpenAI-compatible server).
//!   There is no Sauron server in between.
//! * Keys live in Windows Credential Manager or the macOS Keychain ([`secrets`]), never in config
//!   files or logs. Logs contain only provider ids, models, HTTP statuses, timings and token counts.
//! * UI-agnostic and non-blocking: [`AiClient::stream`] returns immediately and a worker
//!   thread feeds an [`AiStream`] that the UI polls with [`AiStream::try_recv`].
//!
//! ```no_run
//! use sauron_ai::{AiClient, AiEvent, ChatRequest, default_providers, secrets};
//!
//! secrets::set_key("anthropic", "sk-ant-…")?; // from the Settings page
//! let client = AiClient::new(default_providers());
//! let mut stream = client.stream(ChatRequest::quick("anthropic", "How many ounces in a pound?"));
//! loop {
//!     match stream.recv_timeout(std::time::Duration::from_millis(50)) {
//!         Some(AiEvent::Delta(text)) => print!("{text}"),
//!         Some(AiEvent::Done { usage, .. }) => { println!("\n{usage:?}"); break }
//!         Some(AiEvent::Error(message)) => { eprintln!("{message}"); break }
//!         None => {} // nothing yet; a UI would just repaint later
//!     }
//! }
//! # Ok::<(), sauron_ai::Error>(())
//! ```

#![warn(missing_docs)]

/// The platform's name as a literal, for building constant texts with `concat!`.
#[cfg(target_os = "macos")]
macro_rules! platform_name {
    () => {
        "macOS"
    };
}
#[cfg(not(target_os = "macos"))]
macro_rules! platform_name {
    () => {
        "Windows"
    };
}

mod anthropic;
mod chats;
mod client;
mod commands;
mod error;
mod fsutil;
mod http;
mod openai;
mod provider;
pub mod secrets;
mod sse;
mod types;

pub use chats::{Chat, ChatStore, NEW_CHAT_TITLE, clean_title, title_prompt};
pub use client::{AiClient, AiStream, Canceller, Timeouts};
pub use commands::{AiCommand, COMMAND_SYSTEM_PROMPT, COMMANDS_FILE, CommandOutput, CommandStore, builtin_commands};
pub use error::{Error, Result};
pub use provider::{
    ANTHROPIC_API_VERSION, ANTHROPIC_DEFAULT_MODEL, ANTHROPIC_MODELS, KeyRequirement, OLLAMA_DEFAULT_MODEL,
    OPENAI_DEFAULT_MODEL, OPENROUTER_DEFAULT_MODEL, ProviderConfig, ProviderKind, default_providers,
};
pub use types::{AiEvent, ChatRequest, DEFAULT_MAX_TOKENS, Message, ModelInfo, QUICK_AI_SYSTEM_PROMPT, Role, Usage};
