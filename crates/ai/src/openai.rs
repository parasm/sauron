//! OpenAI-style Chat Completions (OpenAI, OpenRouter, Ollama's `/v1`, other compatible servers):
//! request bodies, SSE stream decoding and model listing.
//!
//! Stream shape: `data: {chunk}` lines whose `choices[0].delta.content` carries text, a chunk
//! with `finish_reason`, optionally a usage-only chunk (`stream_options.include_usage`), then
//! `data: [DONE]`. A chunk with a top-level `error` object (OpenRouter) is a mid-stream failure.
//! Comment lines (`: OPENROUTER PROCESSING`) are keep-alives.

use serde_json::{Value, json};

use crate::error::{Error, Result};
use crate::provider::ProviderKind;
use crate::sse::SseEvent;
use crate::types::{AiEvent, ChatRequest, ModelInfo, Usage};

/// Request body for `POST …/chat/completions` with `stream: true`.
pub(crate) fn build_body(kind: ProviderKind, req: &ChatRequest, model: &str) -> Value {
    let mut messages = Vec::new();
    if let Some(system) = req.system_prompt() {
        messages.push(json!({ "role": "system", "content": system }));
    }
    messages.extend(req.sendable_messages().map(|m| json!({ "role": m.role.as_str(), "content": m.content })));
    let mut body = json!({ "model": model, "messages": messages, "stream": true });
    // OpenAI's reasoning models only accept `max_completion_tokens`; everyone else knows `max_tokens`.
    let max_key = if kind == ProviderKind::OpenAi { "max_completion_tokens" } else { "max_tokens" };
    body[max_key] = json!(req.effective_max_tokens());
    // Generic servers may reject unknown fields, so only ask the ones known to support it.
    if kind != ProviderKind::OpenAiCompatible {
        body["stream_options"] = json!({ "include_usage": true });
    }
    if let Some(t) = req.temperature {
        body["temperature"] = json!(t);
    }
    body
}

/// Turns Chat Completions chunks into [`AiEvent`]s.
pub(crate) struct Decoder {
    name: String,
    finish_reason: Option<String>,
    usage: Option<Usage>,
}

impl Decoder {
    pub fn new(provider_name: &str) -> Self {
        Self { name: provider_name.to_owned(), finish_reason: None, usage: None }
    }

    pub fn handle(&mut self, ev: &SseEvent) -> Result<Option<AiEvent>> {
        let data = ev.data.trim();
        if data == "[DONE]" {
            return Ok(Some(self.done()));
        }
        let v: Value = match serde_json::from_str(data) {
            Ok(v) => v,
            Err(_) if ev.event.as_deref() == Some("error") => {
                return Err(Error::Stream(format!("{} reported an error: {}", self.name, crate::http::snippet(data))));
            }
            Err(_) => {
                log::debug!("ai: ignoring non-JSON stream event from {}", self.name);
                return Ok(None);
            }
        };
        if let Some(err) = v.get("error").filter(|e| !e.is_null()) {
            let message = err["message"].as_str().or(err.as_str()).unwrap_or("unknown error");
            return Err(Error::Stream(format!(
                "{} stopped with an error: {}",
                self.name,
                crate::http::snippet(message)
            )));
        }
        if let Some(u) = v.get("usage").filter(|u| u.is_object()) {
            self.usage = Some(Usage {
                input_tokens: u["prompt_tokens"].as_u64().unwrap_or(0),
                output_tokens: u["completion_tokens"].as_u64().unwrap_or(0),
            });
        }
        let choice = &v["choices"][0];
        if let Some(reason) = choice["finish_reason"].as_str() {
            self.finish_reason = Some(reason.to_owned());
        }
        match choice["delta"]["content"].as_str() {
            Some(text) if !text.is_empty() => Ok(Some(AiEvent::Delta(text.to_owned()))),
            _ => Ok(None),
        }
    }

    /// The connection closed without `[DONE]`; fine if a finish reason was seen.
    pub fn finish(&mut self) -> Result<AiEvent> {
        if self.finish_reason.is_some() {
            return Ok(self.done());
        }
        Err(Error::Stream(format!("The connection to {} closed before the response finished.", self.name)))
    }

    fn done(&self) -> AiEvent {
        AiEvent::Done { stop_reason: self.finish_reason.clone(), usage: self.usage }
    }
}

/// Parses `GET …/models` (OpenAI, OpenRouter and compatible servers).
///
/// For OpenAI the list is filtered to chat-capable models (no embeddings, audio, image, …).
/// OpenRouter's `name` is used as the display name when present.
pub(crate) fn parse_models(kind: ProviderKind, body: &str) -> Result<Vec<ModelInfo>> {
    let v: Value = serde_json::from_str(body).map_err(|e| Error::Stream(format!("Unexpected model list: {e}")))?;
    let Some(data) = v["data"].as_array().or(v.as_array()) else {
        return Err(Error::Stream("Unexpected model list: no `data` array.".into()));
    };
    const NOT_CHAT: &[&str] = &[
        "embedding",
        "tts",
        "whisper",
        "dall-e",
        "moderation",
        "davinci",
        "babbage",
        "transcribe",
        "realtime",
        "audio",
        "image",
        "sora",
    ];
    let mut models: Vec<ModelInfo> = data
        .iter()
        .filter_map(|m| {
            let id = m["id"].as_str()?;
            if kind == ProviderKind::OpenAi && NOT_CHAT.iter().any(|bad| id.contains(bad)) {
                return None;
            }
            let name = m["name"].as_str().or(m["display_name"].as_str()).filter(|s| !s.is_empty()).unwrap_or(id);
            Some(ModelInfo::new(id, name))
        })
        .collect();
    if kind == ProviderKind::OpenAi {
        models.sort_by(|a, b| a.id.cmp(&b.id));
    }
    Ok(models)
}

/// Parses Ollama's `GET /api/tags` (installed models).
pub(crate) fn parse_ollama_tags(body: &str) -> Result<Vec<ModelInfo>> {
    let v: Value =
        serde_json::from_str(body).map_err(|e| Error::Stream(format!("Unexpected Ollama model list: {e}")))?;
    let Some(models) = v["models"].as_array() else {
        return Err(Error::Stream("Unexpected Ollama model list: no `models` array.".into()));
    };
    Ok(models
        .iter()
        .filter_map(|m| {
            let id = m["name"].as_str().or(m["model"].as_str())?;
            let short = id.strip_suffix(":latest").unwrap_or(id);
            let display = match m["details"]["parameter_size"].as_str().filter(|s| !s.is_empty()) {
                Some(size) => format!("{short} ({size})"),
                None => short.to_owned(),
            };
            Some(ModelInfo::new(id, display))
        })
        .collect())
}

/// Whether `wanted` names one of the installed Ollama models (`llama3.2` matches `llama3.2:latest`).
pub(crate) fn ollama_has_model(installed: &[ModelInfo], wanted: &str) -> bool {
    let norm = |s: &str| s.strip_suffix(":latest").unwrap_or(s).to_owned();
    installed.iter().any(|m| norm(&m.id) == norm(wanted))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sse::tests::parse_chunked;
    use crate::types::Message;

    fn run(fixture: &str, sizes: &[usize]) -> (String, Result<AiEvent>) {
        let mut d = Decoder::new("Provider");
        let mut text = String::new();
        for ev in parse_chunked(fixture.as_bytes(), sizes) {
            match d.handle(&ev) {
                Ok(Some(AiEvent::Delta(t))) => text.push_str(&t),
                Ok(Some(done)) => return (text, Ok(done)),
                Ok(None) => {}
                Err(e) => return (text, Err(e)),
            }
        }
        (text, d.finish())
    }

    #[test]
    fn openai_stream_with_usage_and_done() {
        let fixture = include_str!("../tests/fixtures/openai_basic.sse");
        let crlf = fixture.replace('\n', "\r\n");
        for f in [fixture, crlf.as_str()] {
            for sizes in [&[usize::MAX][..], &[1], &[2, 9], &[31, 4, 100]] {
                let (text, end) = run(f, sizes);
                assert_eq!(text, "Hello there! ✨");
                assert_eq!(
                    end.unwrap(),
                    AiEvent::Done {
                        stop_reason: Some("stop".into()),
                        usage: Some(Usage { input_tokens: 12, output_tokens: 34 })
                    }
                );
            }
        }
    }

    #[test]
    fn openrouter_keepalive_comments() {
        let (text, end) = run(include_str!("../tests/fixtures/openrouter_comments.sse"), &[6]);
        assert_eq!(text, "Bonjour le monde");
        assert_eq!(
            end.unwrap(),
            AiEvent::Done {
                stop_reason: Some("length".into()),
                usage: Some(Usage { input_tokens: 7, output_tokens: 3 })
            }
        );
    }

    #[test]
    fn openrouter_mid_stream_error() {
        let (text, end) = run(include_str!("../tests/fixtures/openrouter_error.sse"), &[11]);
        assert_eq!(text, "Partial");
        assert!(matches!(end, Err(Error::Stream(ref m)) if m.contains("Provider returned error")), "{end:?}");
    }

    #[test]
    fn ollama_stream() {
        let (text, end) = run(include_str!("../tests/fixtures/ollama_basic.sse"), &[3]);
        assert_eq!(text, "The sky is blue.");
        assert_eq!(
            end.unwrap(),
            AiEvent::Done {
                stop_reason: Some("stop".into()),
                usage: Some(Usage { input_tokens: 26, output_tokens: 9 })
            }
        );
    }

    #[test]
    fn eof_without_done() {
        let with_finish = "data: {\"choices\":[{\"delta\":{\"content\":\"x\"},\"finish_reason\":\"stop\"}]}\n\n";
        let (text, end) = run(with_finish, &[5]);
        assert_eq!(text, "x");
        assert_eq!(end.unwrap(), AiEvent::Done { stop_reason: Some("stop".into()), usage: None });
        let cut = "data: {\"choices\":[{\"delta\":{\"content\":\"x\"},\"finish_reason\":null}]}\n\n";
        assert!(matches!(run(cut, &[5]).1, Err(Error::Stream(_))));
    }

    #[test]
    fn error_shapes() {
        let mut d = Decoder::new("P");
        let plain = SseEvent { event: None, data: r#"{"error":"model not loaded"}"#.into() };
        assert!(matches!(d.handle(&plain), Err(Error::Stream(m)) if m.contains("model not loaded")));
        let event = SseEvent { event: Some("error".into()), data: "boom".into() };
        assert!(matches!(d.handle(&event), Err(Error::Stream(m)) if m.contains("boom")));
        let null_error =
            SseEvent { event: None, data: r#"{"error":null,"choices":[{"delta":{"content":"ok"}}]}"#.into() };
        assert_eq!(d.handle(&null_error).unwrap(), Some(AiEvent::Delta("ok".into())));
    }

    #[test]
    fn request_bodies_per_kind() {
        let mut req = ChatRequest::new("x", vec![Message::user("Hi"), Message::assistant(""), Message::user("Again")])
            .with_system("Be brief.");
        req.max_tokens = 500;
        let openai = build_body(ProviderKind::OpenAi, &req, "gpt-5-mini");
        assert_eq!(
            openai,
            json!({
                "model": "gpt-5-mini",
                "stream": true,
                "stream_options": {"include_usage": true},
                "max_completion_tokens": 500,
                "messages": [
                    {"role": "system", "content": "Be brief."},
                    {"role": "user", "content": "Hi"},
                    {"role": "user", "content": "Again"}
                ]
            })
        );
        req.temperature = Some(0.5);
        req.system = None;
        for kind in [ProviderKind::OpenRouter, ProviderKind::Ollama] {
            let body = build_body(kind, &req, "m");
            assert_eq!(body["max_tokens"], 500);
            assert!(body.get("max_completion_tokens").is_none());
            assert_eq!(body["temperature"], 0.5);
            assert_eq!(body["stream_options"]["include_usage"], true);
            assert_eq!(body["messages"][0]["role"], "user");
        }
        let compat = build_body(ProviderKind::OpenAiCompatible, &req, "m");
        assert!(compat.get("stream_options").is_none());
        assert_eq!(compat["max_tokens"], 500);
    }

    #[test]
    fn model_lists() {
        let openai = r#"{"object":"list","data":[
            {"id":"gpt-5-mini","object":"model","created":1,"owned_by":"openai"},
            {"id":"text-embedding-3-large","object":"model"},
            {"id":"gpt-4o-mini-tts","object":"model"},
            {"id":"gpt-5","object":"model"},
            {"id":"whisper-1","object":"model"}
        ]}"#;
        let ids: Vec<String> = parse_models(ProviderKind::OpenAi, openai).unwrap().into_iter().map(|m| m.id).collect();
        assert_eq!(ids, ["gpt-5", "gpt-5-mini"]);

        let openrouter = r#"{"data":[{"id":"openrouter/auto","name":"Auto Router"},{"id":"x/y","name":""}]}"#;
        assert_eq!(
            parse_models(ProviderKind::OpenRouter, openrouter).unwrap(),
            vec![ModelInfo::new("openrouter/auto", "Auto Router"), ModelInfo::new("x/y", "x/y")]
        );
        // Compatible servers aren't filtered; a bare array is accepted too.
        assert_eq!(parse_models(ProviderKind::OpenAiCompatible, r#"[{"id":"whisper-local"}]"#).unwrap().len(), 1);
        assert!(parse_models(ProviderKind::OpenAi, r#"{"object":"list"}"#).is_err());
    }

    #[test]
    fn ollama_tags() {
        let body = r#"{"models":[
            {"name":"llama3.2:latest","model":"llama3.2:latest","size":2019393189,"details":{"family":"llama","parameter_size":"3.2B","quantization_level":"Q4_K_M"}},
            {"name":"qwen3:8b","model":"qwen3:8b","details":{}},
            {"model":"nameless:1b"}
        ]}"#;
        let models = parse_ollama_tags(body).unwrap();
        assert_eq!(
            models,
            vec![
                ModelInfo::new("llama3.2:latest", "llama3.2 (3.2B)"),
                ModelInfo::new("qwen3:8b", "qwen3:8b"),
                ModelInfo::new("nameless:1b", "nameless:1b"),
            ]
        );
        assert!(ollama_has_model(&models, "llama3.2"));
        assert!(ollama_has_model(&models, "llama3.2:latest"));
        assert!(ollama_has_model(&models, "qwen3:8b"));
        assert!(!ollama_has_model(&models, "qwen3"));
        assert!(parse_ollama_tags("{}").is_err());
    }
}
