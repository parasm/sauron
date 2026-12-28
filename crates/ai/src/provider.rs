//! Provider configuration: which APIs Sauron can talk to and where they live.

use std::fmt;
use std::net::IpAddr;

use serde::{Deserialize, Serialize};

use crate::error::{Error, Result};
use crate::types::ModelInfo;

/// Anthropic API version sent in the `anthropic-version` header.
///
/// `2026-10-21` rejects `temperature`/`top_p`/`top_k`, so they are never sent to Anthropic.
pub const ANTHROPIC_API_VERSION: &str = "2026-10-21";

/// Default Anthropic model: Claude Haiku 5.5, the fast, low-cost current model.
pub const ANTHROPIC_DEFAULT_MODEL: &str = "claude-haiku-5-5";

/// Current Claude lineup (as of 2026-12), fastest first. Shown in pickers before
/// [`crate::AiClient::list_models`] has fetched the live list.
pub const ANTHROPIC_MODELS: &[(&str, &str)] = &[
    ("claude-haiku-5-5", "Claude Haiku 5.5"),
    ("claude-sonnet-5-5", "Claude Sonnet 5.5"),
    ("claude-opus-5-5", "Claude Opus 5.5"),
    ("claude-fable-5-1", "Claude Fable 5.1"),
];

/// Default OpenAI model. Editable; use [`crate::AiClient::list_models`] for the live list.
pub const OPENAI_DEFAULT_MODEL: &str = "gpt-5-mini";

/// Default OpenRouter model: OpenRouter's automatic router, which always exists.
pub const OPENROUTER_DEFAULT_MODEL: &str = "openrouter/auto";

/// Default Ollama model. The user must have pulled it (`ollama pull llama3.2`);
/// the app should offer the installed models from [`crate::AiClient::list_models`].
pub const OLLAMA_DEFAULT_MODEL: &str = "llama3.2";

/// Which wire protocol a provider speaks and how it authenticates.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProviderKind {
    /// Anthropic Messages API (`POST /v1/messages`, `x-api-key`).
    Anthropic,
    /// OpenAI Chat Completions (`POST /chat/completions`, bearer key).
    OpenAi,
    /// OpenRouter (OpenAI-compatible, bearer key).
    OpenRouter,
    /// Local Ollama via its OpenAI-compatible `/v1/chat/completions`. No key.
    Ollama,
    /// Any other OpenAI-compatible server (LM Studio, llama.cpp, vLLM, Groq, …). Key optional.
    OpenAiCompatible,
}

/// Whether a provider needs an API key.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum KeyRequirement {
    /// Requests fail with [`Error::MissingKey`] without one.
    Required,
    /// Sent as a bearer token when stored, otherwise omitted.
    Optional,
}

impl ProviderKind {
    /// Every kind, for settings pickers.
    pub const ALL: [ProviderKind; 5] = [
        ProviderKind::Anthropic,
        ProviderKind::OpenAi,
        ProviderKind::OpenRouter,
        ProviderKind::Ollama,
        ProviderKind::OpenAiCompatible,
    ];

    /// Human-readable name of the kind.
    pub fn label(self) -> &'static str {
        match self {
            ProviderKind::Anthropic => "Anthropic",
            ProviderKind::OpenAi => "OpenAI",
            ProviderKind::OpenRouter => "OpenRouter",
            ProviderKind::Ollama => "Ollama",
            ProviderKind::OpenAiCompatible => "OpenAI-compatible",
        }
    }

    /// Base URL used when [`ProviderConfig::base_url`] is `None`.
    ///
    /// Conventions: Anthropic and Ollama take the server root; OpenAI-style providers take
    /// the URL that `/chat/completions` hangs off (i.e. including `/v1`), like the official SDKs.
    pub fn default_base_url(self) -> Option<&'static str> {
        match self {
            ProviderKind::Anthropic => Some("https://api.anthropic.com"),
            ProviderKind::OpenAi => Some("https://api.openai.com/v1"),
            ProviderKind::OpenRouter => Some("https://openrouter.ai/api/v1"),
            ProviderKind::Ollama => Some("http://localhost:11434"),
            ProviderKind::OpenAiCompatible => None,
        }
    }

    /// Whether this kind needs an API key.
    pub fn key_requirement(self) -> KeyRequirement {
        match self {
            ProviderKind::Anthropic | ProviderKind::OpenAi | ProviderKind::OpenRouter => KeyRequirement::Required,
            ProviderKind::Ollama | ProviderKind::OpenAiCompatible => KeyRequirement::Optional,
        }
    }

    /// Whether the app should show an API-key field for this kind in Settings.
    pub fn uses_key(self) -> bool {
        self != ProviderKind::Ollama
    }

    /// Where users get a key, for a "Get a key" link in Settings.
    pub fn key_url(self) -> Option<&'static str> {
        match self {
            ProviderKind::Anthropic => Some("https://platform.claude.com/settings/keys"),
            ProviderKind::OpenAi => Some("https://platform.openai.com/api-keys"),
            ProviderKind::OpenRouter => Some("https://openrouter.ai/settings/keys"),
            ProviderKind::Ollama | ProviderKind::OpenAiCompatible => None,
        }
    }

    /// Models to offer before the live list has been fetched.
    pub fn suggested_models(self) -> Vec<ModelInfo> {
        match self {
            ProviderKind::Anthropic => ANTHROPIC_MODELS.iter().map(|(id, name)| ModelInfo::new(*id, *name)).collect(),
            ProviderKind::OpenAi => vec![ModelInfo::new(OPENAI_DEFAULT_MODEL, OPENAI_DEFAULT_MODEL)],
            ProviderKind::OpenRouter => vec![ModelInfo::new(OPENROUTER_DEFAULT_MODEL, "Auto (OpenRouter picks)")],
            ProviderKind::Ollama => vec![ModelInfo::new(OLLAMA_DEFAULT_MODEL, OLLAMA_DEFAULT_MODEL)],
            ProviderKind::OpenAiCompatible => Vec::new(),
        }
    }
}

impl fmt::Display for ProviderKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.label())
    }
}

/// One configured provider. Lives in the app's config file; **never** holds a key
/// (keys are in Windows Credential Manager or the macOS Keychain, see [`crate::secrets`]).
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProviderConfig {
    /// Stable id, also the end of the key's name in the credential store (`Sauron/ai/<id>`).
    pub id: String,
    /// Wire protocol.
    pub kind: ProviderKind,
    /// Name shown in the UI and in error messages.
    pub display_name: String,
    /// Override of [`ProviderKind::default_base_url`]. Required for `OpenAiCompatible`.
    #[serde(default)]
    pub base_url: Option<String>,
    /// Model used when a request doesn't name one.
    pub default_model: String,
    /// Extra HTTP headers sent with every request (e.g. OpenRouter's `X-Title`).
    #[serde(default)]
    pub extra_headers: Vec<(String, String)>,
}

impl fmt::Debug for ProviderConfig {
    // Header values may carry credentials, so only their names are printed.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let header_names: Vec<&str> = self.extra_headers.iter().map(|(k, _)| k.as_str()).collect();
        f.debug_struct("ProviderConfig")
            .field("id", &self.id)
            .field("kind", &self.kind)
            .field("display_name", &self.display_name)
            .field("base_url", &self.base_url)
            .field("default_model", &self.default_model)
            .field("extra_headers", &header_names)
            .finish()
    }
}

impl ProviderConfig {
    /// A provider with the kind's default base URL and no extra headers.
    pub fn new(
        id: impl Into<String>,
        kind: ProviderKind,
        display_name: impl Into<String>,
        default_model: impl Into<String>,
    ) -> Self {
        Self {
            id: id.into(),
            kind,
            display_name: display_name.into(),
            base_url: None,
            default_model: default_model.into(),
            extra_headers: Vec::new(),
        }
    }

    /// Builder-style base URL override.
    pub fn with_base_url(mut self, base_url: impl Into<String>) -> Self {
        self.base_url = Some(base_url.into());
        self
    }

    /// The base URL in use, without a trailing slash.
    pub fn effective_base_url(&self) -> Result<String> {
        let raw = self.base_url.as_deref().map(str::trim).filter(|s| !s.is_empty()).or(self.kind.default_base_url());
        let Some(raw) = raw else {
            return Err(Error::Config(format!(
                "{} needs a base URL (e.g. http://localhost:1234/v1).",
                self.display_name
            )));
        };
        if !(raw.starts_with("http://") || raw.starts_with("https://")) {
            return Err(Error::Config(format!(
                "{}'s base URL must start with http:// or https:// (got \"{raw}\").",
                self.display_name
            )));
        }
        let mut url = raw.trim_end_matches('/').to_owned();
        // Anthropic and Ollama paths include their own version prefix.
        if matches!(self.kind, ProviderKind::Anthropic | ProviderKind::Ollama) && url.ends_with("/v1") {
            url.truncate(url.len() - 3);
        }
        Ok(url)
    }

    /// The streaming chat endpoint.
    pub(crate) fn chat_url(&self) -> Result<String> {
        let base = self.effective_base_url()?;
        Ok(match self.kind {
            ProviderKind::Anthropic => format!("{base}/v1/messages"),
            ProviderKind::Ollama => format!("{base}/v1/chat/completions"),
            _ => format!("{base}/chat/completions"),
        })
    }

    /// The model-listing endpoint.
    pub(crate) fn models_url(&self) -> Result<String> {
        let base = self.effective_base_url()?;
        Ok(match self.kind {
            ProviderKind::Anthropic => format!("{base}/v1/models"),
            ProviderKind::Ollama => format!("{base}/api/tags"),
            _ => format!("{base}/models"),
        })
    }

    /// `host:port` of the base URL, for error messages ("Ollama isn't running on localhost:11434").
    pub(crate) fn host_port(&self) -> String {
        let base = self.effective_base_url().unwrap_or_default();
        let rest = base.split_once("://").map(|(_, r)| r).unwrap_or(&base);
        let authority = rest.split('/').next().unwrap_or(rest);
        let authority = authority.rsplit_once('@').map(|(_, a)| a).unwrap_or(authority);
        if authority.contains(':') && !authority.ends_with(']') {
            authority.to_owned()
        } else if base.starts_with("https://") {
            format!("{authority}:443")
        } else {
            format!("{authority}:80")
        }
    }

    /// Host of the base URL; an IPv6 address keeps its brackets.
    fn host(&self) -> String {
        let hp = self.host_port();
        hp.rsplit_once(':').map(|(h, _)| h.to_owned()).unwrap_or(hp)
    }

    /// Whether the base URL points at this machine (no proxy, friendlier errors).
    pub(crate) fn is_local(&self) -> bool {
        let host = self.host();
        matches!(host.as_str(), "localhost" | "[::1]") || host.starts_with("127.")
    }

    /// The host in lower case, without an IPv6 address's brackets or a name's closing dot.
    fn plain_host(&self) -> String {
        self.host().trim_matches(['[', ']']).trim_end_matches('.').to_ascii_lowercase()
    }

    /// Whether the base URL points at another machine on the local network, such as an Ollama
    /// server at home. macOS lets the user refuse an app access to those.
    ///
    /// `None` if the host doesn't tell: a router's own names (`nas.fritz.box`, `gpu.home.arpa`) look
    /// like any other, and some networks give their computers public addresses.
    pub(crate) fn is_on_local_network(&self) -> Option<bool> {
        let is_provider_default = self.base_url.as_deref().is_none_or(|url| url.trim().is_empty());
        if self.is_local() || is_provider_default {
            return Some(false);
        }
        let host = self.plain_host();
        let certainly = match host.parse::<IpAddr>() {
            Ok(IpAddr::V4(ip)) => ip.is_private() || ip.is_link_local(),
            Ok(IpAddr::V6(ip)) => ip.is_unique_local() || ip.is_unicast_link_local(),
            // A Bonjour name, or a bare one that the router or a search domain completes.
            Err(_) => self.has_bonjour_name() || !host.contains('.'),
        };
        certainly.then_some(true)
    }

    /// Whether the host is a Bonjour name (`Studio.local`), which only the local network can look up.
    pub(crate) fn has_bonjour_name(&self) -> bool {
        self.plain_host().ends_with(".local")
    }

    /// Model to use for a request: the request's (if non-empty) or the default.
    pub(crate) fn resolve_model(&self, requested: Option<&str>) -> Result<String> {
        let model = requested.map(str::trim).filter(|m| !m.is_empty()).unwrap_or(self.default_model.trim());
        if model.is_empty() {
            return Err(Error::Config(format!(
                "No model selected for {}. Pick one in Settings → AI.",
                self.display_name
            )));
        }
        Ok(model.to_owned())
    }
}

/// Providers Sauron ships with: Anthropic, OpenAI, OpenRouter and local Ollama.
///
/// Ids are `anthropic`, `openai`, `openrouter`, `ollama`. OpenAI-compatible servers (LM Studio,
/// llama.cpp, Groq, …) are added by the user with [`ProviderKind::OpenAiCompatible`] and a base URL.
pub fn default_providers() -> Vec<ProviderConfig> {
    vec![
        ProviderConfig::new("anthropic", ProviderKind::Anthropic, "Anthropic", ANTHROPIC_DEFAULT_MODEL),
        ProviderConfig::new("openai", ProviderKind::OpenAi, "OpenAI", OPENAI_DEFAULT_MODEL),
        ProviderConfig::new("openrouter", ProviderKind::OpenRouter, "OpenRouter", OPENROUTER_DEFAULT_MODEL),
        ProviderConfig::new("ollama", ProviderKind::Ollama, "Ollama", OLLAMA_DEFAULT_MODEL),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cfg(kind: ProviderKind, base: Option<&str>) -> ProviderConfig {
        let mut c = ProviderConfig::new("p", kind, "P", "m");
        c.base_url = base.map(str::to_owned);
        c
    }

    #[test]
    fn default_endpoints() {
        let urls: Vec<(String, String)> =
            default_providers().iter().map(|p| (p.chat_url().unwrap(), p.models_url().unwrap())).collect();
        assert_eq!(
            urls,
            vec![
                ("https://api.anthropic.com/v1/messages".into(), "https://api.anthropic.com/v1/models".into()),
                ("https://api.openai.com/v1/chat/completions".into(), "https://api.openai.com/v1/models".into()),
                ("https://openrouter.ai/api/v1/chat/completions".into(), "https://openrouter.ai/api/v1/models".into()),
                ("http://localhost:11434/v1/chat/completions".into(), "http://localhost:11434/api/tags".into()),
            ]
        );
    }

    #[test]
    fn base_url_normalisation() {
        assert_eq!(
            cfg(ProviderKind::Anthropic, Some("https://proxy.example/v1/")).chat_url().unwrap(),
            "https://proxy.example/v1/messages"
        );
        assert_eq!(
            cfg(ProviderKind::Ollama, Some(" http://box:11434/v1 ")).chat_url().unwrap(),
            "http://box:11434/v1/chat/completions"
        );
        assert_eq!(
            cfg(ProviderKind::OpenAiCompatible, Some("http://localhost:1234/v1/")).chat_url().unwrap(),
            "http://localhost:1234/v1/chat/completions"
        );
        assert!(matches!(cfg(ProviderKind::OpenAiCompatible, None).chat_url(), Err(Error::Config(_))));
        assert!(matches!(cfg(ProviderKind::OpenAiCompatible, Some("  ")).chat_url(), Err(Error::Config(_))));
        assert!(matches!(cfg(ProviderKind::OpenAi, Some("api.openai.com")).chat_url(), Err(Error::Config(_))));
    }

    #[test]
    fn host_port_and_locality() {
        assert_eq!(cfg(ProviderKind::Ollama, None).host_port(), "localhost:11434");
        assert!(cfg(ProviderKind::Ollama, None).is_local());
        assert_eq!(cfg(ProviderKind::Anthropic, None).host_port(), "api.anthropic.com:443");
        assert!(!cfg(ProviderKind::Anthropic, None).is_local());
        assert_eq!(cfg(ProviderKind::OpenAiCompatible, Some("http://127.0.0.1:8080/v1")).host_port(), "127.0.0.1:8080");
        assert!(cfg(ProviderKind::OpenAiCompatible, Some("http://127.0.0.1:8080/v1")).is_local());
        assert_eq!(cfg(ProviderKind::OpenAiCompatible, Some("http://u:p@gpu-box/v1")).host_port(), "gpu-box:80");
    }

    #[test]
    fn local_network_hosts() {
        let on_network = |base: &str| cfg(ProviderKind::Ollama, Some(base)).is_on_local_network();
        for lan in [
            "http://192.168.1.20:11434",
            "http://10.0.0.5",
            "http://172.16.4.1:8080/v1",
            "http://169.254.10.1",
            "http://gpu-box:11434",
            "http://Studio.local:11434",
            "http://Studio.local.:11434",
            "http://[fe80::1]:11434",
            "http://[fd12:3456::1]",
        ] {
            assert_eq!(on_network(lan), Some(true), "{lan}");
        }
        for this_computer in ["http://localhost:11434", "http://127.0.0.1:11434", "http://[::1]:11434"] {
            assert_eq!(on_network(this_computer), Some(false), "{this_computer}");
        }
        for unclear in [
            "http://ollama.lan:11434",
            "http://nas.fritz.box:11434",
            "http://gpu.home.arpa",
            "https://api.example.com/v1",
            "http://8.8.8.8",
            "http://172.32.0.1",
            "http://[2606:4700::1111]",
        ] {
            assert_eq!(on_network(unclear), None, "{unclear}");
        }
        for provider in default_providers() {
            assert_eq!(provider.is_on_local_network(), Some(false), "{}", provider.id);
        }
        assert_eq!(cfg(ProviderKind::OpenAi, Some("  ")).is_on_local_network(), Some(false));
    }

    #[test]
    fn bonjour_names() {
        let bonjour = |base: &str| cfg(ProviderKind::Ollama, Some(base)).has_bonjour_name();
        for name in ["http://Studio.local:11434", "http://studio.LOCAL.", "https://u:p@a.b.local/v1"] {
            assert!(bonjour(name), "{name}");
        }
        for other in ["http://gpu-box:11434", "http://local", "http://studio.local.lan", "http://192.168.1.20"] {
            assert!(!bonjour(other), "{other}");
        }
    }

    #[test]
    fn model_resolution() {
        let c = cfg(ProviderKind::OpenAi, None);
        assert_eq!(c.resolve_model(None).unwrap(), "m");
        assert_eq!(c.resolve_model(Some(" ")).unwrap(), "m");
        assert_eq!(c.resolve_model(Some("gpt-x")).unwrap(), "gpt-x");
        let mut empty = c.clone();
        empty.default_model.clear();
        assert!(matches!(empty.resolve_model(None), Err(Error::Config(_))));
    }

    #[test]
    fn defaults_and_serde() {
        let p = default_providers();
        assert_eq!(
            p.iter().map(|p| p.id.as_str()).collect::<Vec<_>>(),
            ["anthropic", "openai", "openrouter", "ollama"]
        );
        assert_eq!(p[0].default_model, "claude-haiku-5-5");
        assert_eq!(ProviderKind::Anthropic.suggested_models()[0].id, "claude-haiku-5-5");
        let json = serde_json::to_string(&p[3]).unwrap();
        assert!(json.contains(r#""kind":"ollama""#), "{json}");
        let back: ProviderConfig = serde_json::from_str(
            r#"{"id":"lm","kind":"open_ai_compatible","display_name":"LM Studio","default_model":"qwen"}"#,
        )
        .unwrap();
        assert_eq!(back.kind, ProviderKind::OpenAiCompatible);
        assert!(back.extra_headers.is_empty() && back.base_url.is_none());
        assert_eq!(ProviderKind::Ollama.key_requirement(), KeyRequirement::Optional);
        assert!(!ProviderKind::Ollama.uses_key());
    }

    #[test]
    fn debug_redacts_header_values() {
        let mut c = cfg(ProviderKind::OpenAiCompatible, Some("http://x/v1"));
        c.extra_headers.push(("X-Secret".into(), "hunter2".into()));
        let dbg = format!("{c:?}");
        assert!(dbg.contains("X-Secret") && !dbg.contains("hunter2"), "{dbg}");
    }
}
