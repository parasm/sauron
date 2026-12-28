//! End-to-end tests against a tiny HTTP/1.1 server on 127.0.0.1 that replays recorded SSE
//! fixtures (slowly, in small chunks) or canned error responses. No real provider is contacted.

use std::io::{Read, Write};
use std::net::{Shutdown, TcpListener, TcpStream};
use std::sync::mpsc::{self, Receiver};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use sauron_ai::{AiClient, AiEvent, ChatRequest, Error, Message, ProviderConfig, ProviderKind, Timeouts, Usage};

/// One captured request: head (request line + headers) and body.
#[derive(Clone, Debug)]
struct Captured {
    request_line: String,
    headers: Vec<(String, String)>,
    body: String,
}

impl Captured {
    fn header(&self, name: &str) -> Option<&str> {
        self.headers.iter().find(|(k, _)| k.eq_ignore_ascii_case(name)).map(|(_, v)| v.as_str())
    }

    fn json(&self) -> serde_json::Value {
        serde_json::from_str(&self.body).unwrap_or(serde_json::Value::Null)
    }
}

/// How the mock answers a connection.
#[derive(Clone)]
enum Reply {
    /// `200 text/event-stream`, body sent in `chunk` byte pieces with `delay` between them.
    Sse { body: Vec<u8>, chunk: usize, delay: Duration },
    /// A fixed status with a JSON (or other) body and optional extra headers.
    Status { status: u16, body: String, headers: Vec<(String, String)> },
    /// Accept the connection, read the request, then close without answering (connection reset).
    Drop,
    /// Send these raw bytes (none, or the beginning of a response), then fall silent and keep the
    /// connection open until the client closes it.
    Hang(Vec<u8>),
}

/// Head of a streaming response; the body follows in chunks.
const SSE_HEAD: &str = "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\ncache-control: no-cache\r\n\
                        transfer-encoding: chunked\r\nconnection: close\r\n\r\n";

struct MockServer {
    url: String,
    captured: Receiver<Captured>,
    /// Number of connections the server has closed (either side).
    closed: Arc<Mutex<u32>>,
}

impl MockServer {
    /// Serves `replies` in order (the last one repeats); each connection gets one reply.
    fn start(replies: Vec<Reply>) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let (tx, captured) = mpsc::channel();
        let closed = Arc::new(Mutex::new(0u32));
        let closed_srv = closed.clone();
        thread::spawn(move || {
            for (i, stream) in listener.incoming().enumerate() {
                let Ok(stream) = stream else { break };
                let reply = replies[i.min(replies.len() - 1)].clone();
                let tx = tx.clone();
                let closed = closed_srv.clone();
                thread::spawn(move || {
                    handle(stream, reply, &tx);
                    *closed.lock().unwrap() += 1;
                });
            }
        });
        Self { url, captured, closed }
    }

    fn next_request(&self) -> Captured {
        self.captured.recv_timeout(Duration::from_secs(10)).expect("mock server saw no request")
    }

    fn closed_connections(&self) -> u32 {
        *self.closed.lock().unwrap()
    }
}

fn handle(mut stream: TcpStream, reply: Reply, tx: &mpsc::Sender<Captured>) {
    stream.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
    let mut buf = Vec::new();
    let mut tmp = [0u8; 4096];
    let head_end = loop {
        let n = match stream.read(&mut tmp) {
            Ok(0) | Err(_) => return,
            Ok(n) => n,
        };
        buf.extend_from_slice(&tmp[..n]);
        if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            break pos + 4;
        }
    };
    let head = String::from_utf8_lossy(&buf[..head_end]).into_owned();
    let mut lines = head.split("\r\n");
    let request_line = lines.next().unwrap_or_default().to_owned();
    let headers: Vec<(String, String)> =
        lines.filter_map(|l| l.split_once(':')).map(|(k, v)| (k.trim().to_owned(), v.trim().to_owned())).collect();
    let len: usize = headers
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case("content-length"))
        .and_then(|(_, v)| v.parse().ok())
        .unwrap_or(0);
    while buf.len() < head_end + len {
        let n = match stream.read(&mut tmp) {
            Ok(0) | Err(_) => return,
            Ok(n) => n,
        };
        buf.extend_from_slice(&tmp[..n]);
    }
    let body = String::from_utf8_lossy(&buf[head_end..head_end + len]).into_owned();
    let _ = tx.send(Captured { request_line, headers, body });

    match reply {
        Reply::Drop => {
            let _ = stream.shutdown(Shutdown::Both);
        }
        Reply::Status { status, body, headers } => {
            let mut extra = String::new();
            for (k, v) in headers {
                extra.push_str(&format!("{k}: {v}\r\n"));
            }
            let head = format!(
                "HTTP/1.1 {status} X\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n{extra}\r\n",
                body.len()
            );
            let _ = stream.write_all(head.as_bytes());
            let _ = stream.write_all(body.as_bytes());
            let _ = stream.flush();
        }
        Reply::Sse { body, chunk, delay } => {
            if stream.write_all(SSE_HEAD.as_bytes()).is_err() {
                return;
            }
            for piece in body.chunks(chunk.max(1)) {
                let framed = format!("{:x}\r\n", piece.len());
                if stream.write_all(framed.as_bytes()).is_err()
                    || stream.write_all(piece).is_err()
                    || stream.write_all(b"\r\n").is_err()
                    || stream.flush().is_err()
                {
                    return; // client went away (cancel)
                }
                thread::sleep(delay);
            }
            let _ = stream.write_all(b"0\r\n\r\n");
            let _ = stream.flush();
        }
        Reply::Hang(start) => {
            let _ = stream.write_all(&start);
            let _ = stream.flush();
            // Returns when the client is gone (or after the read timeout, which fails the test).
            let _ = stream.read(&mut tmp);
        }
    }
}

fn fixture(name: &str) -> Vec<u8> {
    std::fs::read(format!("{}/tests/fixtures/{name}", env!("CARGO_MANIFEST_DIR"))).unwrap()
}

fn sse(name: &str, chunk: usize, delay_ms: u64) -> Reply {
    Reply::Sse { body: fixture(name), chunk, delay: Duration::from_millis(delay_ms) }
}

fn status(status: u16, body: &str) -> Reply {
    Reply::Status { status, body: body.to_owned(), headers: Vec::new() }
}

/// A client whose only provider points at the mock, with a fixed key (the real credential store
/// isn't touched).
fn client_for(server: &MockServer, kind: ProviderKind, key: Option<&str>) -> AiClient {
    let key = key.map(str::to_owned);
    let mut cfg = ProviderConfig::new("mock", kind, "Mock", "test-model");
    // OpenAI-style kinds expect the base URL to include the version prefix.
    cfg.base_url = Some(match kind {
        ProviderKind::Anthropic | ProviderKind::Ollama => server.url.clone(),
        _ => format!("{}/v1", server.url),
    });
    cfg.extra_headers.push(("X-Title".into(), "Sauron tests".into()));
    let client = AiClient::new(vec![cfg]).with_key_resolver(move |_| Ok(key.clone()));
    client.set_timeouts(Timeouts {
        connect: Duration::from_secs(5),
        read: Duration::from_secs(5),
        request: Duration::from_secs(5),
    });
    client
}

/// Collects a whole stream, polling with `try_recv` like a UI would.
fn collect(stream: &mut sauron_ai::AiStream) -> (String, Vec<AiEvent>) {
    let deadline = Instant::now() + Duration::from_secs(20);
    let mut text = String::new();
    let mut terminal = Vec::new();
    while Instant::now() < deadline {
        match stream.try_recv() {
            Some(AiEvent::Delta(t)) => text.push_str(&t),
            Some(ev) => {
                terminal.push(ev);
                break;
            }
            None if stream.is_finished() => break,
            None => thread::sleep(Duration::from_millis(5)),
        }
    }
    (text, terminal)
}

#[test]
fn anthropic_stream_end_to_end() {
    let server = MockServer::start(vec![sse("anthropic_basic.sse", 7, 2)]);
    let client = client_for(&server, ProviderKind::Anthropic, Some("sk-ant-test"));
    let mut req = ChatRequest::quick("mock", "Say hello");
    req.max_tokens = 123;
    req.temperature = Some(0.3); // must not be sent to Anthropic
    let mut stream = client.stream(req);
    assert!(!stream.is_finished());

    let (text, terminal) = collect(&mut stream);
    assert_eq!(text, "Hello, world — ünïcödé 🎉\nline two");
    assert_eq!(
        terminal,
        vec![AiEvent::Done {
            stop_reason: Some("end_turn".into()),
            usage: Some(Usage { input_tokens: 25, output_tokens: 15 })
        }]
    );
    assert!(stream.is_finished());
    assert_eq!(stream.try_recv(), None);
    assert!(stream.error().is_none());

    let captured = server.next_request();
    assert_eq!(captured.request_line, "POST /v1/messages HTTP/1.1");
    assert_eq!(captured.header("x-api-key"), Some("sk-ant-test"));
    assert_eq!(captured.header("anthropic-version"), Some("2026-10-21"));
    assert_eq!(captured.header("accept"), Some("text/event-stream"));
    assert_eq!(captured.header("content-type"), Some("application/json"));
    assert_eq!(captured.header("x-title"), Some("Sauron tests"));
    assert!(captured.header("authorization").is_none());
    let body = captured.json();
    assert_eq!(body["model"], "test-model");
    assert_eq!(body["max_tokens"], 123);
    assert_eq!(body["stream"], true);
    assert!(body.get("temperature").is_none());
    assert_eq!(body["messages"][0]["content"], "Say hello");
    assert!(body["system"].as_str().unwrap().contains("Quick AI"));
}

#[test]
fn openai_style_stream_and_complete_helper() {
    let server = MockServer::start(vec![sse("openai_basic.sse", 5, 1), sse("ollama_basic.sse", 64, 0)]);
    let client = client_for(&server, ProviderKind::OpenAi, Some("sk-openai"));
    let req = ChatRequest::new("mock", vec![Message::user("Hi")]).with_model("gpt-override").with_system("Be nice");
    assert_eq!(client.complete(req).unwrap(), "Hello there! ✨");
    let captured = server.next_request();
    assert_eq!(captured.request_line, "POST /v1/chat/completions HTTP/1.1");
    assert_eq!(captured.header("authorization"), Some("Bearer sk-openai"));
    assert!(captured.header("x-api-key").is_none());
    let body = captured.json();
    assert_eq!(body["model"], "gpt-override");
    assert_eq!(body["messages"][0], serde_json::json!({"role": "system", "content": "Be nice"}));
    assert_eq!(body["max_completion_tokens"], 4096);
    assert_eq!(body["stream_options"]["include_usage"], true);

    // Same server, Ollama kind: /v1/chat/completions on the root, no auth header.
    let ollama = client_for(&server, ProviderKind::Ollama, None);
    let mut stream = ollama.stream(ChatRequest::new("mock", vec![Message::user("sky?")]));
    let (text, terminal) = collect(&mut stream);
    assert_eq!(text, "The sky is blue.");
    assert!(
        matches!(terminal[0], AiEvent::Done { ref stop_reason, usage: Some(_) } if stop_reason.as_deref() == Some("stop"))
    );
    let captured = server.next_request();
    assert_eq!(captured.request_line, "POST /v1/chat/completions HTTP/1.1");
    assert!(captured.header("authorization").is_none());
    assert_eq!(captured.json()["max_tokens"], 4096);
}

/// A canned reply, a predicate on the mapped error, and text the message must contain.
type ErrorCase = (Reply, fn(&Error) -> bool, &'static str);

#[test]
fn http_errors_are_mapped() {
    let cases: Vec<ErrorCase> = vec![
        (
            status(401, r#"{"type":"error","error":{"type":"authentication_error","message":"invalid x-api-key"}}"#),
            |e| matches!(e, Error::Auth { status: 401, .. }) && e.needs_key(),
            "invalid x-api-key",
        ),
        (
            status(403, r#"{"error":{"message":"no access"}}"#),
            |e| matches!(e, Error::Auth { status: 403, .. }),
            "no access",
        ),
        (
            status(404, r#"{"error":{"type":"not_found_error","message":"model: nope"}}"#),
            |e| matches!(e, Error::NotFound(_)),
            "\"test-model\"",
        ),
        (
            Reply::Status {
                status: 429,
                body: r#"{"error":{"type":"rate_limit_error","message":"slow down"}}"#.into(),
                headers: vec![("retry-after".into(), "12".into())],
            },
            |e| matches!(e, Error::RateLimited { retry_after: Some(12), .. }) && e.is_transient(),
            "12 s",
        ),
        (
            status(529, r#"{"error":{"type":"overloaded_error","message":"Overloaded"}}"#),
            |e| matches!(e, Error::Server { status: 529, .. }),
            "overloaded",
        ),
        (status(500, "<html>boom</html>"), |e| matches!(e, Error::Server { status: 500, .. }), "HTTP 500"),
        (
            status(400, r#"{"error":{"message":"max_tokens: required"}}"#),
            |e| matches!(e, Error::Http { status: 400, .. }),
            "max_tokens",
        ),
    ];
    for (reply, check, expect_text) in cases {
        let server = MockServer::start(vec![reply]);
        let client = client_for(&server, ProviderKind::Anthropic, Some("k"));
        let mut stream = client.stream(ChatRequest::quick("mock", "hi"));
        let (text, terminal) = collect(&mut stream);
        assert_eq!(text, "");
        let AiEvent::Error(message) = &terminal[0] else { panic!("expected error, got {terminal:?}") };
        let err = stream.error().expect("structured error");
        assert!(check(err), "{err:?}");
        assert!(message.contains(expect_text), "{message}");
        assert_eq!(err.to_string(), *message);
        server.next_request();
    }
}

#[test]
fn mid_stream_error_event_after_partial_text() {
    let server = MockServer::start(vec![sse("anthropic_error.sse", 11, 1)]);
    let client = client_for(&server, ProviderKind::Anthropic, Some("k"));
    let mut stream = client.stream(ChatRequest::quick("mock", "hi"));
    let (text, terminal) = collect(&mut stream);
    assert_eq!(text, "Partial");
    assert!(matches!(terminal[0], AiEvent::Error(ref m) if m.contains("overloaded")), "{terminal:?}");
    assert!(matches!(stream.error(), Some(Error::Server { status: 529, .. })));
}

#[test]
fn truncated_stream_is_reported() {
    let server = MockServer::start(vec![sse("anthropic_truncated.sse", 32, 1)]);
    let client = client_for(&server, ProviderKind::Anthropic, Some("k"));
    let err = client.complete(ChatRequest::quick("mock", "hi")).unwrap_err();
    assert!(matches!(err, Error::Stream(ref m) if m.contains("closed before")), "{err:?}");
}

#[test]
fn connection_reset_is_retried_once_then_reported() {
    // First connection dropped → retried → second succeeds.
    let server = MockServer::start(vec![Reply::Drop, sse("openai_basic.sse", 64, 0)]);
    let client = client_for(&server, ProviderKind::OpenRouter, Some("k"));
    assert_eq!(client.complete(ChatRequest::quick("mock", "hi")).unwrap(), "Hello there! ✨");
    server.next_request();
    server.next_request();

    // Dropped twice → error (exactly two attempts).
    let server = MockServer::start(vec![Reply::Drop, Reply::Drop, sse("openai_basic.sse", 64, 0)]);
    let client = client_for(&server, ProviderKind::OpenRouter, Some("k"));
    let err = client.complete(ChatRequest::quick("mock", "hi")).unwrap_err();
    assert!(matches!(err, Error::Connect(_)), "{err:?}");
    server.next_request();
    server.next_request();
    assert!(server.captured.recv_timeout(Duration::from_millis(300)).is_err(), "more than one retry");
}

#[test]
fn connection_refused_gives_ollama_hint() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    drop(listener); // nothing listens here now
    let mut cfg = ProviderConfig::new("ollama", ProviderKind::Ollama, "Ollama", "llama3.2");
    cfg.base_url = Some(format!("http://127.0.0.1:{port}"));
    let client = AiClient::new(vec![cfg]).with_key_resolver(|_| Ok(None));
    let err = client.complete(ChatRequest::quick("ollama", "hi")).unwrap_err();
    assert_eq!(err.to_string(), format!("Ollama isn't running on 127.0.0.1:{port}. Start Ollama and try again."));
    assert!(matches!(client.test_connection("ollama"), Err(Error::Connect(_))));
}

/// `localhost` can be `::1` first (it is on macOS), while Ollama only listens on 127.0.0.1.
#[test]
fn localhost_finds_a_server_on_the_ipv4_loopback() {
    let server = MockServer::start(vec![sse("ollama_basic.sse", 64, 0)]);
    let port = server.url.rsplit_once(':').unwrap().1;
    let cfg = ProviderConfig::new("ollama", ProviderKind::Ollama, "Ollama", "llama3.2")
        .with_base_url(format!("http://localhost:{port}"));
    let client = AiClient::new(vec![cfg]).with_key_resolver(|_| Ok(None));
    assert_eq!(client.complete(ChatRequest::quick("ollama", "sky?")).unwrap(), "The sky is blue.");
}

/// Cancelling has to wake a read that is waiting for the server, before and within the response.
#[test]
fn cancel_interrupts_a_silent_server() {
    let delta = "data: {\"choices\":[{\"delta\":{\"content\":\"Hel\"}}]}\n\n";
    let started = format!("{SSE_HEAD}{:x}\r\n{delta}\r\n", delta.len());
    for start in [String::new(), started] {
        let server = MockServer::start(vec![Reply::Hang(start.clone().into_bytes())]);
        let client = client_for(&server, ProviderKind::OpenAi, Some("k"));
        let mut stream = client.stream(ChatRequest::quick("mock", "hi"));
        server.next_request();
        if !start.is_empty() {
            assert_eq!(stream.recv_timeout(Duration::from_secs(10)), Some(AiEvent::Delta("Hel".into())));
        }
        thread::sleep(Duration::from_millis(50)); // let the worker block in the read
        assert_eq!(server.closed_connections(), 0);

        let cancelled_at = Instant::now();
        stream.cancel();
        while server.closed_connections() == 0 && cancelled_at.elapsed() < Duration::from_secs(4) {
            thread::sleep(Duration::from_millis(5));
        }
        // The client's own read timeout is 5 s, so only the cancel can have ended it.
        assert_eq!(server.closed_connections(), 1, "the read wasn't interrupted (started: {})", !start.is_empty());
        assert_eq!(stream.try_recv(), None);
    }
}

#[test]
fn cancel_stops_reading_and_closes_the_connection() {
    // 1 ms per 4 bytes ≈ 300 ms for the whole fixture: long enough to cancel in the middle.
    let server = MockServer::start(vec![sse("anthropic_basic.sse", 4, 1)]);
    let client = client_for(&server, ProviderKind::Anthropic, Some("k"));
    let mut stream = client.stream(ChatRequest::quick("mock", "hi"));
    let canceller = stream.canceller();

    // Wait for the first delta so the body is mid-flight.
    let first = loop {
        match stream.recv_timeout(Duration::from_secs(10)) {
            Some(AiEvent::Delta(t)) => break t,
            Some(other) => panic!("unexpected {other:?}"),
            None => {}
        }
    };
    assert!(!first.is_empty());
    let cancelled_at = Instant::now();
    canceller.cancel();
    assert!(stream.is_cancelled());

    // No further events, and the server observes the closed socket promptly.
    assert_eq!(stream.recv_timeout(Duration::from_millis(100)), None);
    assert_eq!(stream.try_recv(), None);
    let deadline = Instant::now() + Duration::from_secs(5);
    while server.closed_connections() == 0 && Instant::now() < deadline {
        thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(server.closed_connections(), 1, "server should see the connection close");
    assert!(cancelled_at.elapsed() < Duration::from_millis(1500), "cancel took {:?}", cancelled_at.elapsed());
    stream.cancel(); // idempotent
}

#[test]
fn dropping_a_stream_cancels_it() {
    let server = MockServer::start(vec![sse("anthropic_basic.sse", 4, 2)]);
    let client = client_for(&server, ProviderKind::Anthropic, Some("k"));
    let stream = client.stream(ChatRequest::quick("mock", "hi"));
    server.next_request();
    drop(stream);
    let deadline = Instant::now() + Duration::from_secs(5);
    while server.closed_connections() == 0 && Instant::now() < deadline {
        thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(server.closed_connections(), 1);
}

#[test]
fn list_models_for_each_api_style() {
    let anthropic_page1 = r#"{"data":[{"id":"claude-opus-5-5","display_name":"Claude Opus 5.5"}],"has_more":true,"first_id":"claude-opus-5-5","last_id":"claude-opus-5-5"}"#;
    let anthropic_page2 = r#"{"data":[{"id":"claude-haiku-5-5","display_name":"Claude Haiku 5.5"}],"has_more":false,"first_id":"claude-haiku-5-5","last_id":"claude-haiku-5-5"}"#;
    let server = MockServer::start(vec![status(200, anthropic_page1), status(200, anthropic_page2)]);
    let client = client_for(&server, ProviderKind::Anthropic, Some("k"));
    let ids: Vec<String> = client.list_models("mock").unwrap().into_iter().map(|m| m.id).collect();
    assert_eq!(ids, ["claude-opus-5-5", "claude-haiku-5-5"]);
    let first = server.next_request();
    assert_eq!(first.request_line, "GET /v1/models?limit=1000 HTTP/1.1");
    assert_eq!(first.header("accept"), Some("application/json"));
    assert_eq!(server.next_request().request_line, "GET /v1/models?limit=1000&after_id=claude-opus-5-5 HTTP/1.1");

    let server =
        MockServer::start(vec![status(200, r#"{"object":"list","data":[{"id":"gpt-5-mini"},{"id":"whisper-1"}]}"#)]);
    let client = client_for(&server, ProviderKind::OpenAi, Some("k"));
    let ids: Vec<String> = client.list_models("mock").unwrap().into_iter().map(|m| m.id).collect();
    assert_eq!(ids, ["gpt-5-mini"]);
    assert_eq!(server.next_request().request_line, "GET /v1/models HTTP/1.1");

    let tags = r#"{"models":[{"name":"llama3.2:latest","details":{"parameter_size":"3.2B"}},{"name":"qwen3:8b"}]}"#;
    let server = MockServer::start(vec![status(200, tags), status(200, tags)]);
    let client = client_for(&server, ProviderKind::Ollama, None);
    let models = client.list_models("mock").unwrap();
    assert_eq!(models[0].display_name, "llama3.2 (3.2B)");
    assert_eq!(server.next_request().request_line, "GET /api/tags HTTP/1.1");
    // test_connection: Ollama up, but "test-model" isn't installed.
    let err = client.test_connection("mock").unwrap_err();
    assert!(matches!(err, Error::NotFound(ref m) if m.contains("ollama pull test-model")), "{err:?}");
}

#[test]
fn test_connection_paths() {
    let server = MockServer::start(vec![status(200, r#"{"data":[],"has_more":false}"#)]);
    let client = client_for(&server, ProviderKind::Anthropic, Some("k"));
    client.test_connection("mock").unwrap();
    assert_eq!(server.next_request().request_line, "GET /v1/models?limit=1 HTTP/1.1");

    let server = MockServer::start(vec![status(200, r#"{"data":{"label":"sk-or-v1-…","usage":0}}"#)]);
    let client = client_for(&server, ProviderKind::OpenRouter, Some("k"));
    client.test_connection("mock").unwrap();
    assert_eq!(server.next_request().request_line, "GET /v1/key HTTP/1.1");

    let server = MockServer::start(vec![status(401, r#"{"error":{"message":"Incorrect API key provided"}}"#)]);
    let client = client_for(&server, ProviderKind::OpenAi, Some("bad"));
    let err = client.test_connection("mock").unwrap_err();
    assert!(matches!(err, Error::Auth { status: 401, .. }) && err.to_string().contains("Incorrect API key"), "{err:?}");

    // A compatible server without a key is fine.
    let server = MockServer::start(vec![status(200, r#"{"data":[{"id":"local-model"}]}"#)]);
    let client = client_for(&server, ProviderKind::OpenAiCompatible, None);
    client.test_connection("mock").unwrap();
    assert!(server.next_request().header("authorization").is_none());
}

/// A compatible server may or may not want the key. If it does and the key couldn't be read, the
/// user must hear about the credential store, not about a "rejected" key.
#[test]
fn an_unreadable_optional_key_is_reported_when_the_server_wants_one() {
    let unreadable = Error::Secrets("Couldn't read the API key: access wasn't allowed.".into());
    let client_for = |server: &MockServer| {
        let e = unreadable.clone();
        client_for(server, ProviderKind::OpenAiCompatible, None).with_key_resolver(move |_| Err(e.clone()))
    };

    let refusal = status(401, r#"{"error":{"message":"missing api key"}}"#);
    let server = MockServer::start(vec![refusal]);
    let client = client_for(&server);
    let mut stream = client.stream(ChatRequest::quick("mock", "hi"));
    let (_, terminal) = collect(&mut stream);
    assert_eq!(terminal, vec![AiEvent::Error(unreadable.to_string())]);
    assert_eq!(stream.error(), Some(&unreadable));
    assert!(server.next_request().header("authorization").is_none());
    assert_eq!(client.test_connection("mock"), Err(unreadable.clone()));
    assert_eq!(client.list_models("mock"), Err(unreadable.clone()));

    // One that needs no key just works, and other failures keep their own message.
    let server = MockServer::start(vec![sse("openai_basic.sse", 64, 0), status(500, "")]);
    let client = client_for(&server);
    assert!(!client.complete(ChatRequest::quick("mock", "hi")).unwrap().is_empty());
    assert!(server.next_request().header("authorization").is_none());
    assert!(matches!(client.test_connection("mock"), Err(Error::Server { status: 500, .. })));
}

#[test]
fn stream_with_waker_fires_per_event() {
    let server = MockServer::start(vec![sse("openai_basic.sse", 16, 1)]);
    let client = client_for(&server, ProviderKind::OpenAi, Some("k"));
    let wakes = Arc::new(Mutex::new(0u32));
    let w = wakes.clone();
    let mut stream = client.stream_with_waker(ChatRequest::quick("mock", "hi"), move || *w.lock().unwrap() += 1);
    let (text, terminal) = collect(&mut stream);
    assert_eq!(text, "Hello there! ✨");
    assert!(matches!(terminal[0], AiEvent::Done { .. }));
    // Two deltas + Done (the empty first delta isn't delivered).
    assert_eq!(*wakes.lock().unwrap(), 3);
}

/// Calls a locally running Ollama (`ollama serve`) with its first installed model. Free, but
/// needs Ollama: `cargo test --manifest-path crates/ai/Cargo.toml --test mock_server -- --ignored ollama`
#[test]
#[ignore = "needs a running local Ollama"]
fn real_local_ollama() {
    let client = AiClient::new(sauron_ai::default_providers());
    let models = client.list_models("ollama").expect("Ollama running with /api/tags");
    let model = models.first().expect("at least one model pulled").id.clone();
    let req = ChatRequest::new("ollama", vec![Message::user("Reply with the single word: pong")]).with_model(model);
    let text = client.complete(req).unwrap();
    assert!(!text.trim().is_empty());
}

/// Spends a few tokens on the real Anthropic API using the key stored in Credential Manager or the
/// Keychain for provider `anthropic` (set one with `secrets::set_key`). macOS asks whether this test
/// may read a key that the app saved. Run manually:
/// `cargo test --manifest-path crates/ai/Cargo.toml --test mock_server -- --ignored real_anthropic`
#[test]
#[ignore = "calls the paid Anthropic API with the stored key"]
fn real_anthropic() {
    let client = AiClient::new(sauron_ai::default_providers());
    client.test_connection("anthropic").unwrap();
    let mut req = ChatRequest::new("anthropic", vec![Message::user("Reply with the single word: pong")]);
    req.max_tokens = 64;
    let text = client.complete(req).unwrap();
    assert!(text.to_lowercase().contains("pong"), "{text}");
}
