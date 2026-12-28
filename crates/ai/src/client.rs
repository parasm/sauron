//! [`AiClient`]: the entry point for streaming chats, one-shot completions, model listing and
//! connection tests. All network I/O for streams runs on worker threads.

use std::io::Read;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender, TryRecvError};
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant};

use ureq::Agent;

use crate::error::{Error, Result};
use crate::http::{self, HttpRequest, Mode};
use crate::provider::{KeyRequirement, ProviderConfig, ProviderKind, default_providers};
use crate::sse::{SseEvent, SseParser};
use crate::types::{AiEvent, ChatRequest, ModelInfo};
use crate::{anthropic, openai, secrets};

/// Largest model-list body accepted (OpenRouter's list is a few MB).
const MODEL_LIST_LIMIT: u64 = 32 * 1024 * 1024;

/// Network timeouts. Cheap to copy; change them with [`AiClient::set_timeouts`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Timeouts {
    /// DNS + TCP + TLS setup, and sending the request. Default 10 s.
    pub connect: Duration,
    /// Streaming: longest silence allowed while waiting for the response headers or between
    /// chunks of the body. Default 120 s (local models can take a while to load).
    pub read: Duration,
    /// Total time for non-streaming calls ([`AiClient::list_models`], [`AiClient::test_connection`]).
    /// Default 30 s.
    pub request: Duration,
}

impl Default for Timeouts {
    fn default() -> Self {
        Self { connect: Duration::from_secs(10), read: Duration::from_secs(120), request: Duration::from_secs(30) }
    }
}

/// Looks up the API key for a provider. The default reads the system's credential store.
type KeyResolver = Arc<dyn Fn(&ProviderConfig) -> Result<Option<String>> + Send + Sync>;
type Waker = Arc<dyn Fn() + Send + Sync>;

struct Shared {
    providers: Vec<ProviderConfig>,
    timeouts: Timeouts,
    keys: KeyResolver,
}

/// Bring-your-own-key AI client. Cheap to clone; clones share providers, timeouts and the key
/// resolver, so `set_providers` on one is seen by all.
///
/// ```no_run
/// use sauron_ai::{AiClient, AiEvent, ChatRequest, default_providers};
///
/// let client = AiClient::new(default_providers());
/// let mut stream = client.stream(ChatRequest::quick("anthropic", "Capital of Peru?"));
/// // In the UI loop (never blocks):
/// while let Some(event) = stream.try_recv() {
///     match event {
///         AiEvent::Delta(text) => print!("{text}"),
///         AiEvent::Done { .. } => println!(),
///         AiEvent::Error(message) => eprintln!("{message}"),
///     }
/// }
/// ```
#[derive(Clone)]
pub struct AiClient {
    shared: Arc<RwLock<Shared>>,
}

impl std::fmt::Debug for AiClient {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let s = self.read();
        f.debug_struct("AiClient")
            .field("providers", &s.providers)
            .field("timeouts", &s.timeouts)
            .finish_non_exhaustive()
    }
}

impl Default for AiClient {
    /// A client with [`default_providers`].
    fn default() -> Self {
        Self::new(default_providers())
    }
}

impl AiClient {
    /// A client for these providers, reading keys from Windows Credential Manager or the macOS
    /// Keychain ([`secrets::get_key`]). Ollama never looks up a key.
    pub fn new(providers: Vec<ProviderConfig>) -> Self {
        let keys: KeyResolver =
            Arc::new(|cfg: &ProviderConfig| if cfg.kind.uses_key() { secrets::get_key(&cfg.id) } else { Ok(None) });
        Self { shared: Arc::new(RwLock::new(Shared { providers, timeouts: Timeouts::default(), keys })) }
    }

    /// Replaces the key lookup (e.g. environment variables in development, or fixed keys in tests).
    /// Returning `Ok(None)` means "no key". An error ends the request, unless the provider's key is
    /// optional: then it is sent without one, and the error is reported if the server refuses that.
    pub fn with_key_resolver<F>(self, resolver: F) -> Self
    where
        F: Fn(&ProviderConfig) -> Result<Option<String>> + Send + Sync + 'static,
    {
        self.write().keys = Arc::new(resolver);
        self
    }

    /// Replaces the provider list (after the user edits Settings). In-flight streams keep the
    /// configuration they started with.
    pub fn set_providers(&self, providers: Vec<ProviderConfig>) {
        self.write().providers = providers;
    }

    /// Current providers.
    pub fn providers(&self) -> Vec<ProviderConfig> {
        self.read().providers.clone()
    }

    /// One provider by id.
    pub fn provider(&self, id: &str) -> Option<ProviderConfig> {
        self.read().providers.iter().find(|p| p.id == id).cloned()
    }

    /// Replaces the timeouts used by subsequent requests.
    pub fn set_timeouts(&self, timeouts: Timeouts) {
        self.write().timeouts = timeouts;
    }

    /// Current timeouts.
    pub fn timeouts(&self) -> Timeouts {
        self.read().timeouts
    }

    /// Starts a streaming chat on a worker thread and returns immediately.
    ///
    /// Every failure (unknown provider, missing key, HTTP error, …) arrives as an
    /// [`AiEvent::Error`] on the stream; this never blocks or panics.
    pub fn stream(&self, request: ChatRequest) -> AiStream {
        self.start(request, None)
    }

    /// Like [`stream`](Self::stream), but calls `waker` after every event is queued, e.g.
    /// `move || ctx.request_repaint()` in egui. The waker runs on the worker thread.
    pub fn stream_with_waker(&self, request: ChatRequest, waker: impl Fn() + Send + Sync + 'static) -> AiStream {
        self.start(request, Some(Arc::new(waker)))
    }

    /// Blocking helper: runs a request to completion and returns the full text.
    /// Call it from a background thread, never the UI thread.
    pub fn complete(&self, request: ChatRequest) -> Result<String> {
        let mut stream = self.stream(request);
        let mut out = String::new();
        loop {
            match stream.recv() {
                Some(AiEvent::Delta(text)) => out.push_str(&text),
                Some(AiEvent::Done { .. }) => return Ok(out),
                Some(AiEvent::Error(message)) => return Err(stream.error.take().unwrap_or(Error::Stream(message))),
                None => return Err(Error::Cancelled),
            }
        }
    }

    /// Models the provider offers (Anthropic `/v1/models`, OpenAI-style `/models`,
    /// Ollama `/api/tags` = installed models). Blocking; call from a background thread.
    pub fn list_models(&self, provider_id: &str) -> Result<Vec<ModelInfo>> {
        let (cfg, t, keys) = self.snapshot(provider_id)?;
        let key = lookup_key(&cfg, &keys)?;
        let started = Instant::now();
        let base = cfg.models_url()?;
        let models = match cfg.kind {
            ProviderKind::Anthropic => {
                let mut all = Vec::new();
                let mut after: Option<String> = None;
                for _ in 0..20 {
                    let url = match &after {
                        Some(id) => format!("{base}?limit=1000&after_id={id}"),
                        None => format!("{base}?limit=1000"),
                    };
                    let (page, more, last) = anthropic::parse_models_page(&get_text(&cfg, &t, &url, &key)?)?;
                    all.extend(page);
                    match last {
                        Some(last) if more => after = Some(last),
                        _ => break,
                    }
                }
                all
            }
            ProviderKind::Ollama => openai::parse_ollama_tags(&get_text(&cfg, &t, &base, &key)?)?,
            kind => openai::parse_models(kind, &get_text(&cfg, &t, &base, &key)?)?,
        };
        log::info!("ai: {} listed {} models in {} ms", cfg.id, models.len(), started.elapsed().as_millis());
        Ok(models)
    }

    /// Checks that the provider is reachable and the key works, without spending tokens:
    /// Anthropic `GET /v1/models?limit=1`, OpenAI-style `GET /models`, OpenRouter `GET /key`,
    /// Ollama `GET /api/tags` (and that the default model is installed). Blocking.
    pub fn test_connection(&self, provider_id: &str) -> Result<()> {
        let (cfg, t, keys) = self.snapshot(provider_id)?;
        let key = lookup_key(&cfg, &keys)?;
        let started = Instant::now();
        let result = match cfg.kind {
            ProviderKind::Anthropic => get_text(&cfg, &t, &format!("{}?limit=1", cfg.models_url()?), &key).map(drop),
            ProviderKind::OpenRouter => {
                get_text(&cfg, &t, &format!("{}/key", cfg.effective_base_url()?), &key).map(drop)
            }
            ProviderKind::Ollama => {
                let installed = openai::parse_ollama_tags(&get_text(&cfg, &t, &cfg.models_url()?, &Key::default())?)?;
                let model = cfg.resolve_model(None)?;
                if openai::ollama_has_model(&installed, &model) {
                    Ok(())
                } else {
                    Err(Error::NotFound(format!(
                        "Ollama is running, but the model \"{model}\" isn't installed. Run `ollama pull {model}` or pick an installed model."
                    )))
                }
            }
            ProviderKind::OpenAi | ProviderKind::OpenAiCompatible => {
                get_text(&cfg, &t, &cfg.models_url()?, &key).map(drop)
            }
        };
        match &result {
            Ok(()) => log::info!("ai: {} connection OK in {} ms", cfg.id, started.elapsed().as_millis()),
            Err(e) => log::info!("ai: {} connection test failed: {} {:?}", cfg.id, e.kind_name(), e.status()),
        }
        result
    }

    fn start(&self, request: ChatRequest, waker: Option<Waker>) -> AiStream {
        let (tx, rx) = mpsc::channel();
        let cancel = Arc::new(CancelState::default());
        let stream = AiStream { rx, cancel: cancel.clone(), finished: false, error: None };
        match self.snapshot(&request.provider_id) {
            Err(e) => {
                let _ = tx.send(Err(e));
                if let Some(w) = &waker {
                    w();
                }
            }
            Ok((cfg, t, keys)) => {
                let fail_tx = tx.clone();
                let spawned = std::thread::Builder::new()
                    .name("sauron-ai-stream".into())
                    .spawn(move || run_stream(cfg, request, t, keys, tx, cancel, waker));
                if let Err(e) = spawned {
                    let _ = fail_tx.send(Err(Error::Stream(format!("Couldn't start the AI worker thread: {e}"))));
                }
            }
        }
        stream
    }

    fn snapshot(&self, provider_id: &str) -> Result<(ProviderConfig, Timeouts, KeyResolver)> {
        let s = self.read();
        let cfg = s
            .providers
            .iter()
            .find(|p| p.id == provider_id)
            .cloned()
            .ok_or_else(|| Error::UnknownProvider(provider_id.to_owned()))?;
        Ok((cfg, s.timeouts, s.keys.clone()))
    }

    fn read(&self) -> std::sync::RwLockReadGuard<'_, Shared> {
        self.shared.read().unwrap_or_else(|e| e.into_inner())
    }

    fn write(&self) -> std::sync::RwLockWriteGuard<'_, Shared> {
        self.shared.write().unwrap_or_else(|e| e.into_inner())
    }
}

/// What the key lookup for a request found. Not `Debug`, so that a key can't end up in a log.
#[derive(Default)]
struct Key {
    value: Option<String>,
    /// Why the lookup failed, for a provider that may work without a key.
    unread: Option<Error>,
}

impl Key {
    fn as_deref(&self) -> Option<&str> {
        self.value.as_deref()
    }

    /// The error to show for a failed request. If the server wants a key and we sent none because it
    /// couldn't be read (the user said no to the Keychain, say), then that is the problem, not the key.
    fn explain(&self, e: Error) -> Error {
        match (&self.unread, &e) {
            (Some(why), Error::Auth { .. }) => why.clone(),
            _ => e,
        }
    }
}

/// Resolves the key, enforcing [`KeyRequirement::Required`]. Where a key is optional, a failed lookup
/// isn't fatal (many local servers ignore the key); it is reported if the server turns us away.
fn lookup_key(cfg: &ProviderConfig, keys: &KeyResolver) -> Result<Key> {
    let required = cfg.kind.key_requirement() == KeyRequirement::Required;
    let (value, unread) = match keys(cfg) {
        Ok(k) => (k.map(|k| k.trim().to_owned()).filter(|k| !k.is_empty()), None),
        Err(e) if !required => {
            log::warn!("ai: key lookup for {} failed ({}); continuing without a key", cfg.id, e.kind_name());
            (None, Some(e))
        }
        Err(e) => return Err(e),
    };
    if value.is_none() && required {
        return Err(Error::MissingKey {
            provider_id: cfg.id.clone(),
            message: format!("No API key for {}. Add one in Settings → AI.", cfg.display_name),
        });
    }
    Ok(Key { value, unread })
}

/// GET returning the body text (non-2xx mapped to errors).
fn get_text(cfg: &ProviderConfig, t: &Timeouts, url: &str, key: &Key) -> Result<String> {
    let agent = http::agent(cfg, t, Mode::Request);
    let headers = http::headers(cfg, key.as_deref(), Mode::Request, false);
    let req = HttpRequest { url: url.to_owned(), headers, body: None };
    let response = http::send(&agent, &req, cfg, None, t, &|| false).map_err(|e| key.explain(e))?;
    let mut body = response.into_body();
    body.with_config().limit(MODEL_LIST_LIMIT).read_to_string().map_err(|e| http::transport_error(cfg, t, &e))
}

/// Shared between an [`AiStream`] (and its [`Canceller`]s) and the worker thread.
#[derive(Default)]
struct CancelState {
    cancelled: AtomicBool,
    /// The worker's agent while a request is in flight; shut down on cancel.
    agent: Mutex<Option<Agent>>,
}

impl CancelState {
    fn is_cancelled(&self) -> bool {
        self.cancelled.load(Ordering::SeqCst)
    }

    /// Registers the worker's agent. Returns `false` if already cancelled.
    fn arm(&self, agent: &Agent) -> bool {
        let mut slot = self.agent.lock().unwrap_or_else(|e| e.into_inner());
        if self.is_cancelled() {
            return false;
        }
        *slot = Some(agent.clone());
        true
    }

    fn disarm(&self) {
        self.agent.lock().unwrap_or_else(|e| e.into_inner()).take();
    }

    fn cancel(&self) {
        self.cancelled.store(true, Ordering::SeqCst);
        let agent = self.agent.lock().unwrap_or_else(|e| e.into_inner()).take();
        if let Some(agent) = agent {
            // Interrupts a blocked read and closes the socket immediately.
            agent.shutdown();
        }
    }
}

/// A handle that can cancel an [`AiStream`] from elsewhere (e.g. an Esc handler).
#[derive(Clone)]
pub struct Canceller(Arc<CancelState>);

impl Canceller {
    /// Same as [`AiStream::cancel`].
    pub fn cancel(&self) {
        self.0.cancel();
    }
}

impl std::fmt::Debug for Canceller {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Canceller").field("cancelled", &self.0.is_cancelled()).finish()
    }
}

/// A response being streamed by a worker thread.
///
/// Poll it with [`try_recv`](Self::try_recv) from the UI loop. Dropping the stream cancels
/// the request, so the provider stops generating (and billing) tokens nobody will read.
pub struct AiStream {
    rx: Receiver<Result<AiEvent>>,
    cancel: Arc<CancelState>,
    finished: bool,
    error: Option<Error>,
}

impl std::fmt::Debug for AiStream {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AiStream")
            .field("finished", &self.finished)
            .field("cancelled", &self.cancel.is_cancelled())
            .field("error", &self.error)
            .finish()
    }
}

impl AiStream {
    /// Next event if one is ready; never blocks. `None` means "nothing yet" or "stream over"
    /// (check [`is_finished`](Self::is_finished)).
    pub fn try_recv(&mut self) -> Option<AiEvent> {
        if self.finished || self.cancel.is_cancelled() {
            return None;
        }
        match self.rx.try_recv() {
            Ok(item) => Some(self.accept(item)),
            Err(TryRecvError::Empty) => None,
            Err(TryRecvError::Disconnected) => Some(self.accept(Err(worker_gone()))),
        }
    }

    /// Waits up to `timeout` for the next event.
    pub fn recv_timeout(&mut self, timeout: Duration) -> Option<AiEvent> {
        if self.finished || self.cancel.is_cancelled() {
            return None;
        }
        match self.rx.recv_timeout(timeout) {
            Ok(item) => Some(self.accept(item)),
            Err(RecvTimeoutError::Timeout) => None,
            Err(RecvTimeoutError::Disconnected) => Some(self.accept(Err(worker_gone()))),
        }
    }

    /// Blocks until the next event; `None` once the stream is over or cancelled.
    /// For background threads only.
    pub fn recv(&mut self) -> Option<AiEvent> {
        if self.finished || self.cancel.is_cancelled() {
            return None;
        }
        match self.rx.recv() {
            Ok(item) => Some(self.accept(item)),
            Err(_) if self.cancel.is_cancelled() => None,
            Err(_) => Some(self.accept(Err(worker_gone()))),
        }
    }

    /// Stops the request: the worker stops reading and the connection is closed right away
    /// (a blocked read is interrupted). No further events are delivered. Idempotent.
    pub fn cancel(&self) {
        self.cancel.cancel();
    }

    /// A cloneable handle that can cancel this stream from elsewhere.
    pub fn canceller(&self) -> Canceller {
        Canceller(self.cancel.clone())
    }

    /// Whether [`cancel`](Self::cancel) was called.
    pub fn is_cancelled(&self) -> bool {
        self.cancel.is_cancelled()
    }

    /// Whether a `Done` or `Error` has been delivered.
    pub fn is_finished(&self) -> bool {
        self.finished
    }

    /// The structured error behind a delivered [`AiEvent::Error`] (e.g. to show an
    /// "Add key" button for [`Error::MissingKey`]).
    pub fn error(&self) -> Option<&Error> {
        self.error.as_ref()
    }

    fn accept(&mut self, item: Result<AiEvent>) -> AiEvent {
        match item {
            Ok(event) => {
                self.finished = event.is_terminal();
                event
            }
            Err(e) => {
                self.finished = true;
                let message = e.to_string();
                self.error = Some(e);
                AiEvent::Error(message)
            }
        }
    }
}

impl Drop for AiStream {
    fn drop(&mut self) {
        if !self.finished {
            self.cancel.cancel();
        }
    }
}

fn worker_gone() -> Error {
    Error::Stream("The AI request stopped unexpectedly.".into())
}

enum Decoder {
    Anthropic(anthropic::Decoder),
    OpenAi(openai::Decoder),
}

impl Decoder {
    fn for_provider(cfg: &ProviderConfig) -> Self {
        match cfg.kind {
            ProviderKind::Anthropic => Decoder::Anthropic(anthropic::Decoder::new(&cfg.display_name)),
            _ => Decoder::OpenAi(openai::Decoder::new(&cfg.display_name)),
        }
    }

    fn handle(&mut self, ev: &SseEvent) -> Result<Option<AiEvent>> {
        match self {
            Decoder::Anthropic(d) => d.handle(ev),
            Decoder::OpenAi(d) => d.handle(ev),
        }
    }

    fn finish(&mut self) -> Result<AiEvent> {
        match self {
            Decoder::Anthropic(d) => d.finish(),
            Decoder::OpenAi(d) => d.finish(),
        }
    }
}

/// Worker thread body. Logs only provider, model, status, timing and token counts.
fn run_stream(
    cfg: ProviderConfig,
    req: ChatRequest,
    t: Timeouts,
    keys: KeyResolver,
    tx: Sender<Result<AiEvent>>,
    cancel: Arc<CancelState>,
    waker: Option<Waker>,
) {
    let started = Instant::now();
    let model = cfg.resolve_model(req.model.as_deref()).unwrap_or_default();
    let deliver = |item: Result<AiEvent>| -> bool {
        if cancel.is_cancelled() {
            return false;
        }
        let ok = tx.send(item).is_ok();
        if let Some(w) = &waker {
            w();
        }
        ok
    };
    let mut deltas = 0usize;
    let outcome = stream_body(&cfg, &req, &t, &keys, &cancel, &mut |text| {
        deltas += 1;
        deliver(Ok(AiEvent::Delta(text)))
    });
    cancel.disarm();
    let ms = started.elapsed().as_millis();
    match outcome {
        Ok(done) => {
            if let AiEvent::Done { stop_reason, usage } = &done {
                let (input, output) = usage.map(|u| (u.input_tokens, u.output_tokens)).unwrap_or_default();
                log::info!(
                    "ai: {} {model} done in {ms} ms ({deltas} deltas, stop={}, tokens in={input} out={output})",
                    cfg.id,
                    stop_reason.as_deref().unwrap_or("-")
                );
            }
            deliver(Ok(done));
        }
        Err(Error::Cancelled) => log::info!("ai: {} {model} cancelled after {ms} ms", cfg.id),
        Err(e) if cancel.is_cancelled() => {
            log::info!("ai: {} {model} cancelled after {ms} ms ({})", cfg.id, e.kind_name());
        }
        Err(e) => {
            log::warn!("ai: {} {model} failed after {ms} ms: {} {:?}", cfg.id, e.kind_name(), e.status());
            deliver(Err(e));
        }
    }
}

/// Sends the request and pumps the SSE body through the decoder. Returns the `Done` event.
fn stream_body(
    cfg: &ProviderConfig,
    req: &ChatRequest,
    t: &Timeouts,
    keys: &KeyResolver,
    cancel: &CancelState,
    emit: &mut dyn FnMut(String) -> bool,
) -> Result<AiEvent> {
    let model = cfg.resolve_model(req.model.as_deref())?;
    let key = lookup_key(cfg, keys)?;
    if req.temperature.is_some() && cfg.kind == ProviderKind::Anthropic {
        log::debug!("ai: temperature is not sent to Anthropic (unsupported by API version 2026-10-21)");
    }
    let body = match cfg.kind {
        ProviderKind::Anthropic => anthropic::build_body(req, &model),
        kind => openai::build_body(kind, req, &model),
    };
    let http_req = HttpRequest {
        url: cfg.chat_url()?,
        headers: http::headers(cfg, key.as_deref(), Mode::Stream, true),
        body: Some(body.to_string().into_bytes()),
    };
    let agent = http::agent(cfg, t, Mode::Stream);
    if !cancel.arm(&agent) {
        return Err(Error::Cancelled);
    }
    let started = Instant::now();
    let response =
        http::send(&agent, &http_req, cfg, Some(&model), t, &|| cancel.is_cancelled()).map_err(|e| key.explain(e))?;
    log::info!("ai: {} {model} HTTP {} after {} ms", cfg.id, response.status().as_u16(), started.elapsed().as_millis());

    let mut reader = response.into_body().into_reader();
    let mut parser = SseParser::new();
    let mut decoder = Decoder::for_provider(cfg);
    let mut events: Vec<SseEvent> = Vec::new();
    let mut buf = vec![0u8; 8 * 1024];
    loop {
        if cancel.is_cancelled() {
            return Err(Error::Cancelled);
        }
        let n = match reader.read(&mut buf) {
            Ok(n) => n,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(_) if cancel.is_cancelled() => return Err(Error::Cancelled),
            Err(e) => return Err(http::read_error(cfg, t, &e)),
        };
        if n == 0 {
            parser.finish(&mut events);
        } else {
            parser.feed(&buf[..n], &mut events).map_err(Error::Stream)?;
        }
        for ev in events.drain(..) {
            match decoder.handle(&ev)? {
                Some(AiEvent::Delta(text)) => {
                    if !emit(text) {
                        return Err(Error::Cancelled);
                    }
                }
                Some(done) => return Ok(done),
                None => {}
            }
        }
        if n == 0 {
            return decoder.finish();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::Message;

    fn offline_client() -> AiClient {
        AiClient::new(default_providers()).with_key_resolver(|_| Ok(None))
    }

    #[test]
    fn unknown_provider_is_an_error_event() {
        let client = offline_client();
        let mut s = client.stream(ChatRequest::new("nope", vec![Message::user("hi")]));
        let ev = s.recv_timeout(Duration::from_secs(5)).unwrap();
        assert!(matches!(ev, AiEvent::Error(ref m) if m.contains("nope")), "{ev:?}");
        assert!(matches!(s.error(), Some(Error::UnknownProvider(_))));
        assert!(s.is_finished());
        assert_eq!(s.try_recv(), None);
    }

    #[test]
    fn missing_key_fails_without_network() {
        let client = offline_client();
        let err = client.complete(ChatRequest::quick("anthropic", "hi")).unwrap_err();
        assert!(matches!(err, Error::MissingKey { ref provider_id, .. } if provider_id == "anthropic"), "{err:?}");
        assert!(err.needs_key());
        assert!(matches!(client.list_models("openai"), Err(Error::MissingKey { .. })));
        assert!(matches!(client.test_connection("openrouter"), Err(Error::MissingKey { .. })));
    }

    #[test]
    fn key_resolver_errors_are_fatal_only_when_required() {
        let client = AiClient::new(vec![
            ProviderConfig::new("a", ProviderKind::Anthropic, "A", "m"),
            ProviderConfig::new("c", ProviderKind::OpenAiCompatible, "C", "m").with_base_url("http://127.0.0.1:9/v1"),
        ])
        .with_key_resolver(|_| Err(Error::Secrets("vault locked".into())));
        let (cfg, _, keys) = client.snapshot("a").unwrap();
        assert!(matches!(lookup_key(&cfg, &keys), Err(Error::Secrets(_))));
        let (cfg, _, keys) = client.snapshot("c").unwrap();
        let key = lookup_key(&cfg, &keys).unwrap();
        assert_eq!(key.as_deref(), None);
        assert_eq!(key.unread, Some(Error::Secrets("vault locked".into())));
    }

    #[test]
    fn an_unread_key_explains_only_refusals() {
        let refused = |status| Error::Auth { status, message: "rejected the API key".into() };
        let locked = Error::Secrets("vault locked".into());
        let unread = Key { value: None, unread: Some(locked.clone()) };
        assert_eq!(unread.explain(refused(401)), locked);
        assert_eq!(unread.explain(refused(403)), locked);
        assert_eq!(unread.explain(Error::Cancelled), Error::Cancelled);
        assert_eq!(unread.explain(Error::NotFound("model".into())), Error::NotFound("model".into()));
        for value in [None, Some("sk".to_owned())] {
            assert_eq!(Key { value, unread: None }.explain(refused(401)), refused(401));
        }
    }

    #[test]
    fn provider_management_is_shared_between_clones() {
        let a = offline_client();
        let b = a.clone();
        assert!(b.provider("ollama").is_some());
        a.set_providers(vec![ProviderConfig::new("x", ProviderKind::Ollama, "X", "m")]);
        assert_eq!(b.providers().len(), 1);
        assert!(b.provider("ollama").is_none());
        let t = Timeouts { connect: Duration::from_secs(1), ..Timeouts::default() };
        b.set_timeouts(t);
        assert_eq!(a.timeouts(), t);
        let dbg = format!("{a:?}");
        assert!(dbg.contains("AiClient"));
    }

    #[test]
    fn cancel_before_start_delivers_nothing() {
        let client = offline_client();
        let mut s = client.stream(ChatRequest::quick("anthropic", "hi"));
        s.cancel();
        assert!(s.is_cancelled());
        assert_eq!(s.recv_timeout(Duration::from_millis(200)), None);
        assert_eq!(s.recv(), None);
        s.canceller().cancel(); // idempotent
    }

    #[test]
    fn waker_is_called() {
        let client = offline_client();
        let hits = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let h = hits.clone();
        let mut s = client.stream_with_waker(ChatRequest::quick("missing", "hi"), move || {
            h.fetch_add(1, Ordering::SeqCst);
        });
        assert!(matches!(s.recv_timeout(Duration::from_secs(5)), Some(AiEvent::Error(_))));
        assert!(hits.load(Ordering::SeqCst) >= 1);
    }

    #[test]
    fn auto_send_sync() {
        fn assert_send_sync<T: Send + Sync + Clone>() {}
        fn assert_send<T: Send>() {}
        assert_send_sync::<AiClient>();
        assert_send_sync::<Canceller>();
        assert_send::<AiStream>();
    }
}
