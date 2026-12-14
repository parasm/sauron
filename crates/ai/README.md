# sauron-ai

Bring-your-own-key AI for Sauron: **Quick AI** answers in the search bar, **AI Chat**, and
**AI Commands** (saved prompts run on the selected text). Standalone crate, no async runtime,
no UI dependency.

- **Local-only.** Requests go straight from the user's PC to the provider they configured. There
  is no Sauron server. Logs contain only provider ids, models, HTTP statuses, timings and token
  counts; never prompts, responses or keys.
- **Keys in Windows Credential Manager** (`Sauron/ai/<provider id>`), never in config files.
- **Never blocks the caller.** `AiClient::stream` returns at once; a worker thread feeds an
  `AiStream` the UI polls. `cancel()` interrupts a blocked read and closes the socket immediately.

## Providers

| `ProviderKind`     | API                                 | Default base URL                | Key      | Default model       |
|--------------------|-------------------------------------|---------------------------------|----------|---------------------|
| `Anthropic`        | Messages API, SSE (`/v1/messages`)  | `https://api.anthropic.com`     | required | `claude-haiku-5-5`  |
| `OpenAi`           | Chat Completions, SSE               | `https://api.openai.com/v1`     | required | `gpt-5-mini`        |
| `OpenRouter`       | Chat Completions, SSE               | `https://openrouter.ai/api/v1`  | required | `openrouter/auto`   |
| `Ollama`           | Chat Completions via `/v1`, SSE     | `http://localhost:11434`        | none     | `llama3.2`          |
| `OpenAiCompatible` | Chat Completions, SSE               | user must set (e.g. LM Studio)  | optional | user must set       |

`default_providers()` returns ids `anthropic`, `openai`, `openrouter`, `ollama`. Anthropic requests
send `anthropic-version: 2026-10-21`; the current Claude lineup (`ANTHROPIC_MODELS`) is Haiku 5.5
(default, fast and cheap), Sonnet 5.5, Opus 5.5 and Fable 5.1. Live lists come from
`list_models` (Anthropic `/v1/models` with pagination, OpenAI-style `/models` filtered to chat
models, Ollama `/api/tags` = installed models).

Base-URL convention: Anthropic and Ollama take the server root; OpenAI-style kinds take the URL
that `/chat/completions` hangs off (including `/v1`), like the official SDKs. A trailing slash or
a stray `/v1` on Anthropic/Ollama is tolerated.

## Public API

```rust
// Providers
pub enum ProviderKind { Anthropic, OpenAi, OpenRouter, Ollama, OpenAiCompatible }
pub struct ProviderConfig { id, kind, display_name, base_url: Option<String>, default_model, extra_headers: Vec<(String, String)> }
pub fn default_providers() -> Vec<ProviderConfig>;
impl ProviderKind { fn label(); fn default_base_url(); fn key_requirement(); fn uses_key(); fn key_url(); fn suggested_models(); }

// Secrets (Windows Credential Manager, CRED_TYPE_GENERIC, CRED_PERSIST_LOCAL_MACHINE)
pub mod secrets { fn set_key(provider_id, key) -> Result<()>; fn get_key(provider_id) -> Result<Option<String>>;
                  fn delete_key(provider_id) -> Result<()>; fn has_key(provider_id) -> bool; fn target_name(provider_id) -> String; }

// Requests & events
pub struct ChatRequest { provider_id, model: Option<String>, system: Option<String>, messages: Vec<Message>, max_tokens: u32, temperature: Option<f32> }
impl ChatRequest { fn new(provider_id, messages); fn quick(provider_id, question); fn with_model(m); fn with_system(s); }
pub struct Message { role: Role, content: String }   // Message::user(..), Message::assistant(..)
pub enum Role { User, Assistant }
pub enum AiEvent { Delta(String), Done { stop_reason: Option<String>, usage: Option<Usage> }, Error(String) }
pub struct Usage { input_tokens: u64, output_tokens: u64 }
pub struct ModelInfo { id: String, display_name: String }

// Client (Clone + Send + Sync; clones share providers/timeouts)
impl AiClient {
    fn new(providers: Vec<ProviderConfig>) -> AiClient;
    fn with_key_resolver(self, impl Fn(&ProviderConfig) -> Result<Option<String>>) -> AiClient; // tests / env keys
    fn set_providers(&self, Vec<ProviderConfig>);  fn providers(&self);  fn provider(&self, id);
    fn set_timeouts(&self, Timeouts);              fn timeouts(&self);
    fn stream(&self, ChatRequest) -> AiStream;
    fn stream_with_waker(&self, ChatRequest, impl Fn() + Send + Sync) -> AiStream; // e.g. ctx.request_repaint()
    fn complete(&self, ChatRequest) -> Result<String>;          // blocking; background threads only
    fn list_models(&self, provider_id) -> Result<Vec<ModelInfo>>; // blocking
    fn test_connection(&self, provider_id) -> Result<()>;         // blocking, spends no tokens
}
pub struct Timeouts { connect: Duration /*10 s*/, read: Duration /*120 s idle*/, request: Duration /*30 s*/ }
impl AiStream {
    fn try_recv(&mut self) -> Option<AiEvent>;                    // never blocks
    fn recv_timeout(&mut self, Duration) -> Option<AiEvent>;
    fn recv(&mut self) -> Option<AiEvent>;                        // blocking
    fn cancel(&self);  fn canceller(&self) -> Canceller;          // Canceller: Clone + Send, cancel from anywhere
    fn is_cancelled(&self);  fn is_finished(&self);  fn error(&self) -> Option<&Error>;
}
// Dropping an unfinished AiStream cancels it.

// Chats: <dir>/chats/<id>.json, atomic temp+rename
pub struct Chat { id, title, provider_id, model, messages: Vec<Message>, created: u64, updated: u64, pinned: bool }
impl ChatStore {
    fn open(dir) -> Result<ChatStore>;             // dir = data dir, e.g. %APPDATA%\Sauron
    fn create(provider_id, model) -> Result<Chat>; fn save(&Chat);
    fn list() -> Result<Vec<Chat>>;                // pinned first, then newest
    fn get(id); fn append(id, Message); fn update_last_assistant(id, content);
    fn rename(id, title); fn pin(id, bool); fn set_model(id, provider_id, model); fn delete(id);
}
impl Chat { fn request(system, max_tokens) -> ChatRequest; fn title_request() -> Option<ChatRequest>; }
pub fn title_prompt(first_user_message) -> ChatRequest;  // ≤ 6-word title; set provider_id before sending
pub fn clean_title(raw) -> String;                       // strips quotes/markdown, caps at 6 words

// AI Commands: user commands + built-in overrides in <dir>/ai_commands.json
pub struct AiCommand { id, name, icon: Option<String>, prompt_template, provider_id: Option<String>, model: Option<String>, output: CommandOutput, builtin: bool }
pub enum CommandOutput { ShowInChat, PasteResult, CopyResult }
impl AiCommand { fn new(name, template); fn placeholders() -> Vec<String>; fn request(rendered_prompt, default_provider_id) -> ChatRequest; }
pub fn builtin_commands() -> Vec<AiCommand>;
impl CommandStore { fn open(dir); fn list(); fn get(id); fn add(AiCommand) -> Result<AiCommand>; fn update(AiCommand); fn remove(id); fn reset_builtin(id); }

// Errors (Display is user-facing)
pub enum Error { UnknownProvider, MissingKey, Config, Auth{status}, NotFound, RateLimited{retry_after}, Server{status}, Http{status},
                 Connect, Timeout, Stream, Cancelled, Secrets, Store, Missing }
impl Error { fn status(); fn is_transient(); fn needs_key(); fn kind_name(); }
```

Built-in commands (ids `builtin.*`, all use `{selection}`): Fix Spelling and Grammar, Improve
Writing, Change Tone to Professional, Change Tone to Friendly, Explain This in Simple Terms,
Summarize, Find Bugs in Code, Translate to English. They can't be deleted; only their
provider/model/output can be changed (`CommandStore::update`), and `add` of a copy makes an
editable user command.

## Threading model

- `AiClient::stream` snapshots the provider config, timeouts and key resolver, spawns a
  `sauron-ai-stream` thread and returns an `AiStream` wrapping an `mpsc` receiver.
- The worker resolves the key, POSTs with `ureq` (blocking, rustls), reads the SSE body in 8 KB
  chunks, parses it incrementally and sends `AiEvent`s. Every failure, including a missing key or an
  unknown provider, arrives as `AiEvent::Error`; the structured `Error` is kept in `AiStream::error()`.
- `cancel()` sets a flag and calls `ureq::Agent::shutdown()` on the worker's private agent, which
  interrupts a blocked read and closes the socket right away; no further events are delivered.
- `complete`, `list_models` and `test_connection` block: call them from a background thread.
- One retry on connection reset/abort before a response arrives. Non-2xx statuses are mapped to
  `Error::{Auth, NotFound, RateLimited, Server, Http}` with the provider's message appended.
  Connection refused on Ollama says "Ollama isn't running on localhost:11434".
- `temperature` is sent to OpenAI-style providers only; API version 2026-10-21 rejects sampling
  parameters on Anthropic. OpenAI gets `max_completion_tokens` (reasoning models reject `max_tokens`).

## Integrating into the app

**Settings → AI.** List `client.providers()`; per provider show `display_name`, `kind.label()`,
base URL (editable; required for `OpenAiCompatible`), default model (text field plus a picker filled
from `list_models` on a background thread, falling back to `kind.suggested_models()`), and, when
`kind.uses_key()`, a password field: `secrets::has_key(id)` for the status, `secrets::set_key` /
`delete_key` on save/clear, `kind.key_url()` for a "Get a key" link. A "Test" button runs
`test_connection` off-thread and shows the `Error`'s `Display` text. Persist `Vec<ProviderConfig>`
in the app config (it never contains keys) and call `client.set_providers` after edits.

**Quick AI (search bar).** On `Tab`/Enter with no result, `client.stream_with_waker(
ChatRequest::quick(default_provider, query), move || ctx.request_repaint())`. Each frame, drain
`try_recv()` and append `Delta`s to a `String`; on `Done`, show usage if desired; on `Error`, show
the message and, if `stream.error().is_some_and(Error::needs_key)`, an "Add key" button to Settings.
Esc → `stream.cancel()`. "Continue in chat" → `ChatStore::create` + `append` the question and
`update_last_assistant` with the text so far.

**AI Chat.** `ChatStore::open(data_dir)`; `list()` for the sidebar. Sending: `append(id,
Message::user(text))`, then `stream(chat.request(system, max_tokens))`; accumulate deltas in memory
and call `update_last_assistant` when the stream ends (or throttled, e.g. every 500 ms). After the
first exchange, run `chat.title_request()` through `complete` on a background thread and
`rename(id, &clean_title(&reply))`. Keep the trailing message a user message when sending (current
Claude models reject a trailing assistant turn), and drop empty assistant placeholders (empty
messages are skipped automatically).

**AI Commands.** `CommandStore::open(data_dir)`; expose `list()` in root search. On run,
`cmd.placeholders()` tells the app what to gather (`selection`, `clipboard`, `argument`, …); the app
renders `prompt_template` with Sauron's placeholder engine (this crate does no rendering), then
streams `cmd.request(rendered, default_provider)`. `output` decides what to do with the final text:
`ShowInChat` (stream into a new chat), `PasteResult` (restore focus, replace selection) or
`CopyResult`.

## Testing

```powershell
$env:Path = "$HOME\.cargo\bin;" + $env:Path
cargo test --manifest-path C:\Users\paras\sauron\crates\ai\Cargo.toml
```

Unit tests cover SSE parsing (both API styles, keep-alive pings, comments, `[DONE]`, CRLF/CR,
events split across arbitrary chunk boundaries, UTF-8 split mid-character), request bodies for every
provider, model-list parsing, error mapping, chat and command store round-trips.
`tests/mock_server.rs` runs the real client against a `TcpListener` on 127.0.0.1 replaying the
fixtures slowly: streaming, `Done`/usage, HTTP error mapping, connection reset retry, cancel/drop
closing the socket, model listing and connection tests.

Nothing in the default run touches the network or the Credential Manager. Opt-in tests:

```powershell
cargo test --manifest-path crates\ai\Cargo.toml -- --ignored credential_manager_round_trip  # writes/deletes Sauron/ai/__sauron_ai_selftest__
cargo test --manifest-path crates\ai\Cargo.toml --test mock_server -- --ignored real_local_ollama  # needs `ollama serve`
cargo test --manifest-path crates\ai\Cargo.toml --test mock_server -- --ignored real_anthropic     # paid; uses the stored anthropic key
```

## Known limitations

- Text only: no images, files, tool use or extended-thinking display (thinking deltas are skipped).
- No proxy configuration beyond ureq's defaults (system/env proxy for remote hosts, none for localhost).
- Anthropic `refusal` stop reasons arrive as `Done { stop_reason: Some("refusal") }`; the app should
  show a notice. Stream errors after partial text keep the text already delivered.
- `secrets` is Windows-only (other platforms return `Error::Secrets`).
