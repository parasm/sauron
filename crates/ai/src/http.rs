//! HTTP plumbing on top of `ureq`: agents, headers, one retry on connection reset, and
//! mapping of statuses / transport failures to user-facing [`Error`]s.

use std::io;
use std::time::Duration;

use ureq::Agent;
use ureq::http::Response;

use crate::client::Timeouts;
use crate::error::{Error, Result};
use crate::provider::{ANTHROPIC_API_VERSION, ProviderConfig, ProviderKind};

/// Largest error body we read to extract a message.
const ERROR_BODY_LIMIT: u64 = 64 * 1024;

/// What an agent is used for; decides which timeouts apply.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Mode {
    /// Long-lived SSE response: idle (per-read) timeout, no total limit.
    Stream,
    /// Short JSON request: total limit.
    Request,
}

/// A fully prepared request.
pub(crate) struct HttpRequest {
    pub url: String,
    pub headers: Vec<(String, String)>,
    /// `Some` → POST with this JSON body, `None` → GET.
    pub body: Option<Vec<u8>>,
}

/// Builds an agent for one provider. Streams get their own agent so `cancel()` can shut it down.
pub(crate) fn agent(cfg: &ProviderConfig, t: &Timeouts, mode: Mode) -> Agent {
    let mut b = Agent::config_builder()
        .http_status_as_error(false)
        .user_agent(concat!("Sauron/", env!("CARGO_PKG_VERSION")))
        .timeout_resolve(Some(t.connect))
        .timeout_connect(Some(t.connect))
        .timeout_send_request(Some(t.connect))
        .timeout_send_body(Some(t.request));
    b = match mode {
        Mode::Stream => b.timeout_recv_response(Some(t.read)).timeout_per_read(Some(t.read)),
        Mode::Request => b.timeout_global(Some(t.request)),
    };
    if cfg.is_local() {
        // Never send localhost traffic (Ollama, LM Studio) through a system/env proxy.
        b = b.proxy(None);
    }
    b.build().new_agent()
}

/// Provider-specific auth/version headers plus the user's extra headers (which win).
pub(crate) fn headers(cfg: &ProviderConfig, key: Option<&str>, mode: Mode, has_body: bool) -> Vec<(String, String)> {
    let mut h: Vec<(String, String)> = Vec::new();
    let accept = if mode == Mode::Stream { "text/event-stream" } else { "application/json" };
    h.push(("accept".into(), accept.into()));
    if has_body {
        h.push(("content-type".into(), "application/json".into()));
    }
    match cfg.kind {
        ProviderKind::Anthropic => {
            h.push(("anthropic-version".into(), ANTHROPIC_API_VERSION.into()));
            if let Some(key) = key {
                h.push(("x-api-key".into(), key.into()));
            }
        }
        _ => {
            if let Some(key) = key {
                h.push(("authorization".into(), format!("Bearer {key}")));
            }
        }
    }
    for (name, value) in &cfg.extra_headers {
        h.retain(|(n, _)| !n.eq_ignore_ascii_case(name));
        h.push((name.clone(), value.clone()));
    }
    h
}

/// Sends `req`. Retries once if the connection is reset before a response arrives.
/// Non-2xx statuses are turned into errors (reading up to 64 KB of the body for a message).
pub(crate) fn send(
    agent: &Agent,
    req: &HttpRequest,
    cfg: &ProviderConfig,
    model: Option<&str>,
    t: &Timeouts,
    cancelled: &dyn Fn() -> bool,
) -> Result<Response<ureq::Body>> {
    let mut attempt = 0;
    let response = loop {
        attempt += 1;
        match send_once(agent, req) {
            Ok(r) => break r,
            Err(e) if cancelled() => {
                log::debug!("ai: request to {} interrupted by cancel ({e})", cfg.id);
                return Err(Error::Cancelled);
            }
            Err(e) if attempt == 1 && is_reset(&e) => {
                log::info!("ai: connection to {} reset; retrying once", cfg.id);
            }
            Err(e) => return Err(transport_error(cfg, t, &e)),
        }
    };
    let status = response.status().as_u16();
    if (200..300).contains(&status) {
        return Ok(response);
    }
    let retry_after = response
        .headers()
        .get("retry-after")
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.trim().parse::<f64>().ok())
        .map(|s| s.max(0.0).ceil() as u64);
    let mut body = response.into_body();
    let text = body.with_config().limit(ERROR_BODY_LIMIT).lossy_utf8(true).read_to_string().unwrap_or_default();
    Err(status_error(cfg, model, status, retry_after, &text))
}

fn send_once(agent: &Agent, req: &HttpRequest) -> Result<Response<ureq::Body>, ureq::Error> {
    match &req.body {
        Some(body) => {
            let mut rb = agent.post(&req.url);
            for (k, v) in &req.headers {
                rb = rb.header(k.as_str(), v.as_str());
            }
            rb.send(&body[..])
        }
        None => {
            let mut rb = agent.get(&req.url);
            for (k, v) in &req.headers {
                rb = rb.header(k.as_str(), v.as_str());
            }
            rb.call()
        }
    }
}

fn is_reset_kind(kind: io::ErrorKind) -> bool {
    matches!(
        kind,
        io::ErrorKind::ConnectionReset
            | io::ErrorKind::ConnectionAborted
            | io::ErrorKind::BrokenPipe
            | io::ErrorKind::UnexpectedEof
    )
}

/// `EPROTOTYPE` on macOS, which sends it instead of `EPIPE` or `ECONNRESET` when a write meets a
/// connection the other side is just closing. The standard library has no `ErrorKind` for it.
const MACOS_CLOSING: i32 = 41;

fn is_reset_error(e: &io::Error) -> bool {
    is_reset_kind(e.kind()) || (cfg!(target_os = "macos") && e.raw_os_error() == Some(MACOS_CLOSING))
}

fn is_reset(e: &ureq::Error) -> bool {
    matches!(e, ureq::Error::Io(io) if is_reset_error(io))
}

/// Collapses whitespace and truncates provider text for display.
pub(crate) fn snippet(s: &str) -> String {
    const MAX: usize = 300;
    let collapsed = s.split_whitespace().collect::<Vec<_>>().join(" ");
    if collapsed.chars().count() <= MAX {
        return collapsed;
    }
    let mut out: String = collapsed.chars().take(MAX).collect();
    out.push('…');
    out
}

/// Pulls a human-readable message out of an error body (Anthropic, OpenAI, Ollama shapes),
/// falling back to short plain text. HTML pages are ignored.
pub(crate) fn error_detail(body: &str) -> Option<String> {
    let body = body.trim();
    if body.is_empty() {
        return None;
    }
    if let Ok(v) = serde_json::from_str::<serde_json::Value>(body) {
        let msg = v["error"]["message"]
            .as_str()
            .or(v["error"].as_str())
            .or(v["message"].as_str())
            .or(v["detail"].as_str())
            .filter(|m| !m.trim().is_empty())?;
        return Some(snippet(msg));
    }
    if body.starts_with('<') {
        return None;
    }
    Some(snippet(body))
}

/// Maps a non-2xx status to an [`Error`].
pub(crate) fn status_error(
    cfg: &ProviderConfig,
    model: Option<&str>,
    status: u16,
    retry_after: Option<u64>,
    body: &str,
) -> Error {
    let name = &cfg.display_name;
    let suffix = match error_detail(body) {
        Some(d) => format!(" (HTTP {status}: {d})"),
        None => format!(" (HTTP {status})"),
    };
    match status {
        401 => Error::Auth {
            status,
            message: format!("{name} rejected the API key. Check it in Settings → AI.{suffix}"),
        },
        403 => Error::Auth {
            status,
            message: format!(
                "{name} refused the request; the key may not have access to this model or feature.{suffix}"
            ),
        },
        404 => Error::NotFound(match (cfg.kind, model) {
            (ProviderKind::Ollama, Some(m)) => {
                format!(
                    "Model \"{m}\" isn't installed in Ollama. Run `ollama pull {m}` or pick an installed model.{suffix}"
                )
            }
            (_, Some(m)) => format!(
                "{name} couldn't find the model \"{m}\". Check the model name and base URL in Settings → AI.{suffix}"
            ),
            (_, None) => {
                format!("{name} doesn't recognise this endpoint. Check the base URL in Settings → AI.{suffix}")
            }
        }),
        429 => Error::RateLimited {
            retry_after,
            message: match retry_after {
                Some(s) => format!("{name} is rate-limiting requests. Try again in {s} s.{suffix}"),
                None => format!(
                    "{name} is rate-limiting requests (or the account is out of credit). Try again shortly.{suffix}"
                ),
            },
        },
        402 => Error::Http { status, message: format!("{name} reports a billing problem with this account.{suffix}") },
        413 => {
            Error::Http { status, message: format!("The request is too large for {name}. Try a shorter chat.{suffix}") }
        }
        529 => {
            Error::Server { status, message: format!("{name} is overloaded right now. Try again in a moment.{suffix}") }
        }
        500..=599 => {
            Error::Server { status, message: format!("{name} had a server error. Try again in a moment.{suffix}") }
        }
        _ => Error::Http { status, message: format!("{name} rejected the request.{suffix}") },
    }
}

/// Maps a `ureq` failure (no response) to an [`Error`].
pub(crate) fn transport_error(cfg: &ProviderConfig, t: &Timeouts, e: &ureq::Error) -> Error {
    let name = &cfg.display_name;
    let hp = cfg.host_port();
    match e {
        ureq::Error::Io(io) => io_error(cfg, t, io, false),
        ureq::Error::HostNotFound => {
            Error::Connect(format!("Couldn't find {hp}. Check your internet connection and {name}'s base URL."))
        }
        ureq::Error::Timeout(which) => {
            use ureq::Timeout as T;
            Error::Timeout(match which {
                T::Resolve | T::Connect => format!("Timed out connecting to {name} ({hp})."),
                T::RecvResponse | T::PerRead => {
                    format!("{name} didn't respond within {}.", secs(t.read))
                }
                T::Global | T::PerCall | T::RecvBody => {
                    format!("{name} took longer than {} to answer.", secs(t.request))
                }
                _ => format!("Timed out talking to {name}."),
            })
        }
        ureq::Error::Tls(_) | ureq::Error::Rustls(_) | ureq::Error::Pem(_) => Error::Connect(format!(
            "Secure connection to {hp} failed ({e}). A proxy or antivirus may be intercepting HTTPS."
        )),
        ureq::Error::Http(err) => Error::Config(format!("Invalid request for {name} (check extra headers): {err}")),
        ureq::Error::BadUri(u) => Error::Config(format!("Invalid base URL for {name}: {u}")),
        ureq::Error::Protocol(p) => Error::Connect(format!("{name} sent an invalid HTTP response ({p}).")),
        other => Error::Connect(format!("Couldn't reach {name} ({hp}): {other}")),
    }
}

/// Maps an I/O error while reading a streaming body to an [`Error`].
pub(crate) fn read_error(cfg: &ProviderConfig, t: &Timeouts, e: &io::Error) -> Error {
    if let Some(inner) = e.get_ref().and_then(|i| i.downcast_ref::<ureq::Error>()) {
        if let ureq::Error::Timeout(_) = inner {
            return Error::Timeout(format!("{} stopped sending data for {}.", cfg.display_name, secs(t.read)));
        }
        return transport_error(cfg, t, inner);
    }
    io_error(cfg, t, e, true)
}

fn io_error(cfg: &ProviderConfig, t: &Timeouts, e: &io::Error, mid_stream: bool) -> Error {
    let name = &cfg.display_name;
    let hp = cfg.host_port();
    match e.kind() {
        io::ErrorKind::ConnectionRefused if cfg.kind == ProviderKind::Ollama => {
            Error::Connect(format!("Ollama isn't running on {hp}. Start Ollama and try again."))
        }
        io::ErrorKind::ConnectionRefused if cfg.is_local() => {
            Error::Connect(format!("Nothing is listening on {hp}. Is {name} running?"))
        }
        io::ErrorKind::ConnectionRefused => {
            Error::Connect(format!("Couldn't connect to {name} ({hp}): connection refused."))
        }
        io::ErrorKind::TimedOut => Error::Timeout(format!("{name} didn't respond within {}.", secs(t.read))),
        _ if is_reset_error(e) && mid_stream => {
            Error::Connect(format!("The connection to {name} was lost mid-response. Try again."))
        }
        _ if is_reset_error(e) => Error::Connect(format!("The connection to {name} was interrupted. Try again.")),
        _ => {
            let blocked = if cfg!(target_os = "macos") && !mid_stream { local_network_message(cfg, e) } else { None };
            Error::Connect(blocked.unwrap_or_else(|| format!("Couldn't reach {name} ({hp}): {e}")))
        }
    }
}

/// The message for a failure that may be macOS (15 and later) keeping Sauron off the local network,
/// or `None` if it can't be that.
///
/// No error says so directly. A refused connection to the local network looks like a host that is
/// switched off (`EHOSTUNREACH`), a refused lookup of a Bonjour name like a name that doesn't exist.
/// macOS may also refuse the very first attempt while it is still asking the user, hence "try again".
fn local_network_message(cfg: &ProviderConfig, e: &io::Error) -> Option<String> {
    let maybe_refused = e.kind() == io::ErrorKind::HostUnreachable || (is_failed_lookup(e) && cfg.has_bonjour_name());
    if !maybe_refused {
        return None;
    }
    let name = &cfg.display_name;
    let hp = cfg.host_port();
    const PLACE: &str = "System Settings → Privacy & Security → Local Network";
    match cfg.is_on_local_network() {
        Some(true) => Some(format!(
            "Couldn't reach {name} ({hp}). Check that it is running and that Sauron is allowed under {PLACE}, \
             then try again."
        )),
        Some(false) => None,
        None => Some(format!(
            "Couldn't reach {name} ({hp}): {e}. If it is on your local network, check that Sauron is allowed \
             under {PLACE}, then try again."
        )),
    }
}

/// Whether the system couldn't find an address for a name. The standard library gives those errors
/// neither an errno nor a stable `ErrorKind`, only this text (on Unix).
fn is_failed_lookup(e: &io::Error) -> bool {
    e.raw_os_error().is_none() && e.to_string().starts_with("failed to lookup address information")
}

fn secs(d: Duration) -> String {
    format!("{} s", d.as_secs().max(1))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cfg(kind: ProviderKind) -> ProviderConfig {
        ProviderConfig::new("p", kind, kind.label(), "m")
    }

    #[test]
    fn detail_extraction() {
        assert_eq!(
            error_detail(r#"{"type":"error","error":{"type":"authentication_error","message":"invalid x-api-key"},"request_id":"req_1"}"#)
                .as_deref(),
            Some("invalid x-api-key")
        );
        assert_eq!(
            error_detail(r#"{"error":{"message":"Incorrect API key provided","type":"invalid_request_error","code":"invalid_api_key"}}"#)
                .as_deref(),
            Some("Incorrect API key provided")
        );
        assert_eq!(
            error_detail(r#"{"error":"model \"x\" not found, try pulling it first"}"#).as_deref(),
            Some("model \"x\" not found, try pulling it first")
        );
        assert_eq!(error_detail("<html><body>502 Bad Gateway</body></html>"), None);
        assert_eq!(error_detail("  plain   text\n error "), Some("plain text error".into()));
        assert_eq!(error_detail(""), None);
        assert_eq!(error_detail(r#"{"ok":false}"#), None);
        let long = "x".repeat(1000);
        assert_eq!(error_detail(&long).unwrap().chars().count(), 301);
    }

    #[test]
    fn status_mapping() {
        let a = cfg(ProviderKind::Anthropic);
        let e = status_error(&a, Some("m"), 401, None, r#"{"error":{"message":"invalid x-api-key"}}"#);
        assert!(matches!(e, Error::Auth { status: 401, .. }));
        assert_eq!(
            e.to_string(),
            "Anthropic rejected the API key. Check it in Settings → AI. (HTTP 401: invalid x-api-key)"
        );
        assert!(matches!(status_error(&a, None, 403, None, ""), Error::Auth { status: 403, .. }));
        let e = status_error(&a, Some("claude-nope"), 404, None, "");
        assert!(matches!(e, Error::NotFound(ref m) if m.contains("\"claude-nope\"")), "{e:?}");
        let e = status_error(&a, None, 429, Some(7), "");
        assert!(
            matches!(e, Error::RateLimited { retry_after: Some(7), ref message } if message.contains("7 s")),
            "{e:?}"
        );
        assert!(matches!(status_error(&a, None, 429, None, ""), Error::RateLimited { retry_after: None, .. }));
        assert!(
            matches!(status_error(&a, None, 529, None, ""), Error::Server { status: 529, ref message } if message.contains("overloaded"))
        );
        assert!(matches!(status_error(&a, None, 503, None, ""), Error::Server { status: 503, .. }));
        assert!(
            matches!(status_error(&a, None, 400, None, "bad"), Error::Http { status: 400, ref message } if message.contains("bad"))
        );
        assert!(matches!(status_error(&a, None, 402, None, ""), Error::Http { status: 402, .. }));
        let o = cfg(ProviderKind::Ollama);
        let e = status_error(&o, Some("llama9"), 404, None, r#"{"error":"model \"llama9\" not found"}"#);
        assert!(e.to_string().contains("ollama pull llama9"), "{e}");
    }

    #[test]
    fn connection_refused_messages() {
        let t = Timeouts::default();
        let refused = ureq::Error::Io(io::Error::from(io::ErrorKind::ConnectionRefused));
        assert_eq!(
            transport_error(&cfg(ProviderKind::Ollama), &t, &refused).to_string(),
            "Ollama isn't running on localhost:11434. Start Ollama and try again."
        );
        let lm = cfg(ProviderKind::OpenAiCompatible).with_base_url("http://127.0.0.1:1234/v1");
        assert!(transport_error(&lm, &t, &refused).to_string().contains("Nothing is listening on 127.0.0.1:1234"));
        let e = transport_error(&cfg(ProviderKind::OpenAi), &t, &ureq::Error::HostNotFound);
        assert!(matches!(e, Error::Connect(ref m) if m.contains("api.openai.com:443")), "{e:?}");
        let e = transport_error(&cfg(ProviderKind::OpenAi), &t, &ureq::Error::Timeout(ureq::Timeout::Connect));
        assert!(matches!(e, Error::Timeout(_)));
        let reset = ureq::Error::Io(io::Error::from(io::ErrorKind::ConnectionReset));
        assert!(is_reset(&reset) && !is_reset(&refused));
    }

    #[test]
    fn unreachable_local_network_hosts_mention_the_macos_permission() {
        let t = Timeouts::default();
        let unreachable = || io::Error::from(io::ErrorKind::HostUnreachable);
        let message = |c: &ProviderConfig| transport_error(c, &t, &ureq::Error::Io(unreachable())).to_string();
        let ollama = |base: &str| cfg(ProviderKind::Ollama).with_base_url(base);
        let lan = message(&ollama("http://gpu-box:11434"));
        assert!(lan.starts_with("Couldn't reach Ollama (gpu-box:11434)"), "{lan}");
        assert_eq!(lan.contains("Local Network"), cfg!(target_os = "macos"), "{lan}");
        assert!(!message(&cfg(ProviderKind::Anthropic)).contains("Local Network"));

        // These may be on the local network or not, so the message keeps the error and says "if".
        for unclear in ["http://ollama.lan:11434", "http://nas.fritz.box", "http://gpu.home.arpa", "http://8.8.8.8"] {
            let m = message(&ollama(unclear));
            assert!(m.contains(&unreachable().to_string()), "{m}");
            assert_eq!(m.contains("If it is on your local network"), cfg!(target_os = "macos"), "{m}");
        }

        // A connection that existed wasn't refused.
        let lost = read_error(&ollama("http://gpu-box:11434"), &t, &unreachable());
        assert!(!lost.to_string().contains("Local Network"), "{lost}");
    }

    /// macOS needs the permission to look up a Bonjour name, too. The failed lookup is a real one, to
    /// notice if the standard library words it differently one day. A label of 64 characters isn't
    /// allowed in a name, so it fails before anything is sent.
    #[cfg(target_os = "macos")]
    #[test]
    fn failed_lookups_of_bonjour_names_mention_the_permission() {
        use std::net::ToSocketAddrs;
        let t = Timeouts::default();
        let failure = || (format!("{}.invalid", "x".repeat(64)), 80).to_socket_addrs().unwrap_err();
        assert!(is_failed_lookup(&failure()), "{:?}", failure());

        let message = |c: ProviderConfig, e: io::Error| transport_error(&c, &t, &ureq::Error::Io(e)).to_string();
        let ollama = |base: &str| cfg(ProviderKind::Ollama).with_base_url(base);
        for name in ["http://Studio.local:11434", "http://Studio.local.:11434"] {
            let m = message(ollama(name), failure());
            assert!(m.starts_with("Couldn't reach Ollama (Studio.local") && m.contains("Local Network"), "{m}");
        }
        // Ordinary DNS needs no permission, so other names are just wrong (or the network is down).
        for other in ["http://ollama.lan:11434", "https://api.example.com", "http://gpu-box:11434"] {
            let m = message(ollama(other), failure());
            assert!(m.contains("failed to lookup") && !m.contains("Local Network"), "{m}");
        }
        // Other failures keep their own explanation.
        let certificate = io::Error::new(io::ErrorKind::InvalidData, "invalid peer certificate: UnknownIssuer");
        let m = message(ollama("https://Studio.local"), certificate);
        assert!(m.contains("UnknownIssuer") && !m.contains("Local Network"), "{m}");
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn a_write_to_a_closing_connection_is_a_reset() {
        let t = Timeouts::default();
        let closing = || io::Error::from_raw_os_error(MACOS_CLOSING);
        assert!(closing().to_string().starts_with("Protocol wrong type for socket"), "{}", closing());
        assert!(is_reset(&ureq::Error::Io(closing())));
        let e = transport_error(&cfg(ProviderKind::OpenAi), &t, &ureq::Error::Io(closing()));
        assert!(e.to_string().contains("was interrupted"), "{e}");
    }

    #[test]
    fn read_errors_unwrap_ureq_timeouts() {
        let t = Timeouts::default();
        let c = cfg(ProviderKind::OpenRouter);
        let wrapped = io::Error::other(ureq::Error::Timeout(ureq::Timeout::PerRead));
        assert!(matches!(read_error(&c, &t, &wrapped), Error::Timeout(ref m) if m.contains("stopped sending")));
        let reset = io::Error::from(io::ErrorKind::ConnectionReset);
        assert!(matches!(read_error(&c, &t, &reset), Error::Connect(ref m) if m.contains("mid-response")));
    }

    #[test]
    fn header_sets() {
        let mut a = cfg(ProviderKind::Anthropic);
        let h = headers(&a, Some("sk-ant"), Mode::Stream, true);
        assert!(h.contains(&("x-api-key".into(), "sk-ant".into())));
        assert!(h.contains(&("anthropic-version".into(), "2026-10-21".into())));
        assert!(h.contains(&("accept".into(), "text/event-stream".into())));
        assert!(!h.iter().any(|(k, _)| k == "authorization"));
        a.extra_headers.push(("Anthropic-Version".into(), "2099-01-01".into()));
        let h = headers(&a, None, Mode::Request, false);
        assert!(!h.iter().any(|(k, _)| k == "x-api-key" || k == "content-type"));
        assert_eq!(h.iter().filter(|(k, _)| k.eq_ignore_ascii_case("anthropic-version")).count(), 1);
        let o = cfg(ProviderKind::OpenAi);
        assert!(headers(&o, Some("sk"), Mode::Stream, true).contains(&("authorization".into(), "Bearer sk".into())));
        assert!(
            !headers(&cfg(ProviderKind::Ollama), None, Mode::Stream, true).iter().any(|(k, _)| k == "authorization")
        );
    }
}
