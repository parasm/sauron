//! Anthropic Messages API: request bodies, SSE stream decoding and model listing.
//!
//! Stream events handled: `message_start` (input usage), `content_block_start`,
//! `content_block_delta` (`text_delta` → [`AiEvent::Delta`]; `thinking_delta`,
//! `signature_delta` and `input_json_delta` are ignored), `content_block_stop`,
//! `message_delta` (stop reason + output usage), `message_stop` (→ [`AiEvent::Done`]),
//! `ping`, and `error`. Unknown event types are ignored for forward compatibility.

use serde_json::{Value, json};

use crate::error::{Error, Result};
use crate::sse::SseEvent;
use crate::types::{AiEvent, ChatRequest, ModelInfo, Usage};

/// Request body for `POST /v1/messages` with `stream: true`.
///
/// `temperature` is intentionally not sent: API version 2026-10-21 rejects sampling parameters.
pub(crate) fn build_body(req: &ChatRequest, model: &str) -> Value {
    let messages: Vec<Value> =
        req.sendable_messages().map(|m| json!({ "role": m.role.as_str(), "content": m.content })).collect();
    let mut body = json!({
        "model": model,
        "max_tokens": req.effective_max_tokens(),
        "stream": true,
        "messages": messages,
    });
    if let Some(system) = req.system_prompt() {
        body["system"] = Value::String(system.to_owned());
    }
    body
}

/// Turns Anthropic SSE events into [`AiEvent`]s.
pub(crate) struct Decoder {
    name: String,
    input_tokens: Option<u64>,
    output_tokens: Option<u64>,
    stop_reason: Option<String>,
}

impl Decoder {
    pub fn new(provider_name: &str) -> Self {
        Self { name: provider_name.to_owned(), input_tokens: None, output_tokens: None, stop_reason: None }
    }

    pub fn handle(&mut self, ev: &SseEvent) -> Result<Option<AiEvent>> {
        let v: Value = match serde_json::from_str(&ev.data) {
            Ok(v) => v,
            Err(_) if ev.event.as_deref() == Some("error") => {
                return Err(Error::Stream(format!(
                    "{} reported an error: {}",
                    self.name,
                    crate::http::snippet(&ev.data)
                )));
            }
            Err(_) => {
                log::debug!("ai: ignoring non-JSON stream event from {}", self.name);
                return Ok(None);
            }
        };
        let kind = v["type"].as_str().or(ev.event.as_deref()).unwrap_or_default();
        match kind {
            "message_start" => {
                self.read_usage(&v["message"]["usage"]);
                Ok(None)
            }
            "content_block_start" => {
                let block = &v["content_block"];
                match (block["type"].as_str(), block["text"].as_str()) {
                    (Some("text"), Some(text)) if !text.is_empty() => Ok(Some(AiEvent::Delta(text.to_owned()))),
                    _ => Ok(None),
                }
            }
            "content_block_delta" => {
                let delta = &v["delta"];
                match (delta["type"].as_str(), delta["text"].as_str()) {
                    (Some("text_delta"), Some(text)) if !text.is_empty() => Ok(Some(AiEvent::Delta(text.to_owned()))),
                    _ => Ok(None),
                }
            }
            "message_delta" => {
                if let Some(reason) = v["delta"]["stop_reason"].as_str() {
                    self.stop_reason = Some(reason.to_owned());
                }
                self.read_usage(&v["usage"]);
                Ok(None)
            }
            "message_stop" => Ok(Some(self.done())),
            "error" => Err(stream_error(&self.name, &v["error"])),
            _ => Ok(None), // ping, content_block_stop, future event types
        }
    }

    /// The connection closed. Without `message_stop` the response is incomplete.
    pub fn finish(&mut self) -> Result<AiEvent> {
        if self.stop_reason.is_some() {
            return Ok(self.done());
        }
        Err(Error::Stream(format!("The connection to {} closed before the response finished.", self.name)))
    }

    fn done(&self) -> AiEvent {
        let usage = match (self.input_tokens, self.output_tokens) {
            (None, None) => None,
            (i, o) => Some(Usage { input_tokens: i.unwrap_or(0), output_tokens: o.unwrap_or(0) }),
        };
        AiEvent::Done { stop_reason: self.stop_reason.clone(), usage }
    }

    fn read_usage(&mut self, usage: &Value) {
        // input_tokens excludes cached tokens; report everything the prompt cost.
        let input = ["input_tokens", "cache_creation_input_tokens", "cache_read_input_tokens"]
            .iter()
            .filter_map(|k| usage[*k].as_u64())
            .reduce(|a, b| a + b);
        if let Some(input) = input {
            self.input_tokens = Some(input);
        }
        if let Some(out) = usage["output_tokens"].as_u64() {
            self.output_tokens = Some(out); // cumulative
        }
    }
}

/// Maps an Anthropic `error` object (from a stream event or an error body) to an [`Error`].
pub(crate) fn stream_error(name: &str, err: &Value) -> Error {
    let message = err["message"].as_str().unwrap_or("unknown error");
    match err["type"].as_str().unwrap_or_default() {
        "overloaded_error" => {
            Error::Server { status: 529, message: format!("{name} is overloaded right now. Try again in a moment.") }
        }
        "api_error" => Error::Server { status: 500, message: format!("{name} had an internal error. Try again.") },
        "rate_limit_error" => Error::RateLimited {
            retry_after: None,
            message: format!("{name} is rate-limiting requests. Wait a moment and try again."),
        },
        other => Error::Stream(format!("{name} stopped with an error ({other}): {}", crate::http::snippet(message))),
    }
}

/// Parses one page of `GET /v1/models`: `(models, has_more, last_id)`.
pub(crate) fn parse_models_page(body: &str) -> Result<(Vec<ModelInfo>, bool, Option<String>)> {
    let v: Value = serde_json::from_str(body).map_err(|e| Error::Stream(format!("Unexpected model list: {e}")))?;
    let Some(data) = v["data"].as_array() else {
        return Err(Error::Stream("Unexpected model list: no `data` array.".into()));
    };
    let models = data
        .iter()
        .filter_map(|m| {
            let id = m["id"].as_str()?;
            Some(ModelInfo::new(id, m["display_name"].as_str().filter(|s| !s.is_empty()).unwrap_or(id)))
        })
        .collect();
    let has_more = v["has_more"].as_bool().unwrap_or(false);
    Ok((models, has_more, v["last_id"].as_str().map(str::to_owned)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sse::tests::parse_chunked;
    use crate::types::Message;

    /// Runs a fixture through parser + decoder with the given chunk sizes.
    fn run(fixture: &str, sizes: &[usize]) -> (String, Result<AiEvent>) {
        let mut d = Decoder::new("Anthropic");
        let mut text = String::new();
        for ev in parse_chunked(fixture.as_bytes(), sizes) {
            match d.handle(&ev) {
                Ok(Some(AiEvent::Delta(t))) => text.push_str(&t),
                Ok(Some(done)) => return (text, Ok(done)),
                Ok(None) => {}
                Err(e) => return (text, Err(e)),
            }
        }
        let end = d.finish();
        (text, end)
    }

    const BASIC: &str = include_str!("../tests/fixtures/anthropic_basic.sse");

    #[test]
    fn basic_stream_any_chunking_and_line_endings() {
        let expected_done = AiEvent::Done {
            stop_reason: Some("end_turn".into()),
            usage: Some(Usage { input_tokens: 25, output_tokens: 15 }),
        };
        let crlf = BASIC.replace('\n', "\r\n");
        let cr = BASIC.replace('\n', "\r");
        for fixture in [BASIC, crlf.as_str(), cr.as_str()] {
            for sizes in [&[usize::MAX][..], &[1], &[2], &[3, 7, 1, 64], &[5, 1, 13]] {
                let (text, end) = run(fixture, sizes);
                assert_eq!(text, "Hello, world — ünïcödé 🎉\nline two", "sizes {sizes:?}");
                assert_eq!(end.unwrap(), expected_done);
            }
        }
    }

    #[test]
    fn thinking_blocks_and_unknown_events_are_ignored() {
        let (text, end) = run(include_str!("../tests/fixtures/anthropic_thinking.sse"), &[17]);
        assert_eq!(text, "42");
        assert_eq!(
            end.unwrap(),
            AiEvent::Done {
                stop_reason: Some("max_tokens".into()),
                usage: Some(Usage { input_tokens: 115, output_tokens: 64 })
            }
        );
    }

    #[test]
    fn error_event_after_partial_output() {
        let (text, end) = run(include_str!("../tests/fixtures/anthropic_error.sse"), &[9]);
        assert_eq!(text, "Partial");
        let err = end.unwrap_err();
        assert!(matches!(err, Error::Server { status: 529, .. }), "{err:?}");
        assert!(err.to_string().contains("overloaded"));
    }

    #[test]
    fn truncated_stream_is_an_error() {
        let (text, end) = run(include_str!("../tests/fixtures/anthropic_truncated.sse"), &[4]);
        assert_eq!(text, "Cut off mid");
        assert!(matches!(end, Err(Error::Stream(ref m)) if m.contains("closed before")), "{end:?}");
    }

    #[test]
    fn eof_after_message_delta_counts_as_done() {
        let mut d = Decoder::new("A");
        let ev = SseEvent {
            event: Some("message_delta".into()),
            data: r#"{"type":"message_delta","delta":{"stop_reason":"end_turn"},"usage":{"output_tokens":2}}"#.into(),
        };
        assert_eq!(d.handle(&ev).unwrap(), None);
        assert_eq!(
            d.finish().unwrap(),
            AiEvent::Done {
                stop_reason: Some("end_turn".into()),
                usage: Some(Usage { input_tokens: 0, output_tokens: 2 })
            }
        );
    }

    #[test]
    fn non_json_error_event_and_other_error_types() {
        let mut d = Decoder::new("A");
        let ev = SseEvent { event: Some("error".into()), data: "upstream exploded".into() };
        assert!(matches!(d.handle(&ev), Err(Error::Stream(m)) if m.contains("upstream exploded")));
        let ev = SseEvent { event: None, data: "not json".into() };
        assert_eq!(d.handle(&ev).unwrap(), None);
        let e = stream_error("A", &json!({"type":"invalid_request_error","message":"bad"}));
        assert!(matches!(e, Error::Stream(ref m) if m.contains("invalid_request_error") && m.contains("bad")), "{e:?}");
        assert!(matches!(stream_error("A", &json!({"type":"rate_limit_error"})), Error::RateLimited { .. }));
        assert!(matches!(stream_error("A", &json!({"type":"api_error"})), Error::Server { status: 500, .. }));
    }

    #[test]
    fn request_body() {
        let mut req = ChatRequest::new(
            "anthropic",
            vec![Message::user("Hi"), Message::assistant("Hello!"), Message::assistant(" "), Message::user("2+2?")],
        )
        .with_system("Be brief.");
        req.temperature = Some(0.2);
        req.max_tokens = 300;
        assert_eq!(
            build_body(&req, "claude-haiku-5-5"),
            json!({
                "model": "claude-haiku-5-5",
                "max_tokens": 300,
                "stream": true,
                "system": "Be brief.",
                "messages": [
                    {"role": "user", "content": "Hi"},
                    {"role": "assistant", "content": "Hello!"},
                    {"role": "user", "content": "2+2?"}
                ]
            })
        );
        req.system = None;
        req.max_tokens = 0;
        let body = build_body(&req, "m");
        assert!(body.get("system").is_none() && body.get("temperature").is_none());
        assert_eq!(body["max_tokens"], 4096);
    }

    #[test]
    fn models_page() {
        let body = r#"{"data":[
            {"type":"model","id":"claude-opus-5-5","display_name":"Claude Opus 5.5","created_at":"2026-11-01T00:00:00Z"},
            {"type":"model","id":"claude-haiku-5-5","display_name":"","created_at":"2026-10-01T00:00:00Z"},
            {"type":"model"}
        ],"has_more":true,"first_id":"claude-opus-5-5","last_id":"claude-haiku-5-5"}"#;
        let (models, more, last) = parse_models_page(body).unwrap();
        assert_eq!(
            models,
            vec![
                ModelInfo::new("claude-opus-5-5", "Claude Opus 5.5"),
                ModelInfo::new("claude-haiku-5-5", "claude-haiku-5-5")
            ]
        );
        assert!(more);
        assert_eq!(last.as_deref(), Some("claude-haiku-5-5"));
        assert!(parse_models_page("{}").is_err());
        assert!(parse_models_page("nope").is_err());
    }
}
