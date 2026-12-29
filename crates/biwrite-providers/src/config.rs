//! Provider configuration (persisted in the app settings; never contains keys).

use serde::{Deserialize, Serialize};

/// Highest temperature offered in settings (translation wants low variance).
pub const MAX_TEMPERATURE: f32 = 0.3;
/// Highest per-key request limit offered in settings.
pub const MAX_KEY_CONCURRENCY: u32 = 16;
/// Most retries a provider may ask for.
pub const MAX_RETRIES: u32 = 100;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProviderKind {
    /// `POST {base_url}/chat/completions` (OpenAI, DeepSeek, Qwen, Kimi, OpenRouter, …).
    OpenaiCompatible,
    /// Anthropic Messages API, `POST {base_url}/v1/messages`.
    Anthropic,
    /// Offline mock (reverses text). Needs no key.
    #[default]
    Mock,
}

impl ProviderKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::OpenaiCompatible => "openai",
            Self::Anthropic => "anthropic",
            Self::Mock => "mock",
        }
    }

    pub fn needs_key(self) -> bool {
        !matches!(self, Self::Mock)
    }
}

/// Which OpenAI endpoint an OpenAI-compatible provider speaks.
///
/// Stored next to [`ProviderKind`] instead of as a new kind so that a
/// settings file written by this version still loads in older versions,
/// which ignore unknown fields but reject unknown enum values.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WireApi {
    /// `POST {base_url}/chat/completions`.
    #[default]
    Chat,
    /// `POST {base_url}/responses` (OpenAI Responses API, also used by Codex relays).
    Responses,
}

impl WireApi {
    pub fn is_chat(&self) -> bool {
        *self == Self::Chat
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Chat => "chat",
            Self::Responses => "responses",
        }
    }
}

/// OpenAI `service_tier`. `Priority` is the fast lane ("fast" in Codex).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ServiceTier {
    Priority,
    Flex,
    Default,
}

impl ServiceTier {
    pub fn as_param(self) -> &'static str {
        match self {
            Self::Priority => "priority",
            Self::Flex => "flex",
            Self::Default => "default",
        }
    }
}

/// Anthropic `output_config.effort` and OpenAI Responses `reasoning.effort`.
/// Translation is a simple task, so `low` is the default; `Default` sends
/// nothing (the model's own default).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Effort {
    #[default]
    Low,
    Medium,
    High,
    /// Above high, for models that take it (a relay's GPT, say).
    #[serde(rename = "xhigh")]
    XHigh,
    /// The most a model takes.
    Max,
    /// Don't send the parameter.
    Default,
}

impl Effort {
    pub fn as_param(self) -> Option<&'static str> {
        match self {
            Self::Low => Some("low"),
            Self::Medium => Some("medium"),
            Self::High => Some("high"),
            Self::XHigh => Some("xhigh"),
            Self::Max => Some("max"),
            Self::Default => None,
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProviderConfig {
    /// Stable identifier (also the keychain account name).
    pub id: String,
    pub name: String,
    pub kind: ProviderKind,
    pub base_url: String,
    pub model: String,
    #[serde(default)]
    pub temperature: f32,
    /// Anthropic and OpenAI Responses only.
    #[serde(default)]
    pub effort: Effort,
    /// OpenAI-compatible only. Omitted from the file when it is the default.
    #[serde(default, skip_serializing_if = "WireApi::is_chat")]
    pub wire_api: WireApi,
    /// OpenAI-compatible only. `None` sends nothing.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub service_tier: Option<ServiceTier>,
    /// Most requests one key may have in flight (relays often allow two).
    /// `None`: no limit.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub key_concurrency: Option<u32>,
    /// Retries for transient errors (rate limits, 5xx, network). `None`:
    /// the engine's default.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_retries: Option<u32>,
    /// Claude models get the 1M-token context window (the default, unset),
    /// or not.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub long_context: Option<bool>,
}

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum ConfigError {
    #[error("give the provider a name")]
    MissingName,
    #[error("choose a model")]
    MissingModel,
    #[error("the base URL is not valid: {0}")]
    BadUrl(String),
    #[error("the base URL must use https (http is only allowed for localhost)")]
    InsecureUrl,
    #[error("the base URL must not contain credentials; the key goes in the key field")]
    CredentialsInUrl,
}

impl ProviderConfig {
    /// Normalize and check a config coming from the settings form.
    pub fn validated(mut self) -> Result<Self, ConfigError> {
        self.name = self.name.trim().to_owned();
        self.model = self.model.trim().to_owned();
        if self.name.is_empty() {
            return Err(ConfigError::MissingName);
        }
        if self.kind != ProviderKind::Mock && self.model.is_empty() {
            return Err(ConfigError::MissingModel);
        }
        self.validated_for_models()
    }

    /// Normalize and check the endpoint fields needed to list models (before a
    /// name or a model is chosen).
    pub fn validated_for_models(mut self) -> Result<Self, ConfigError> {
        self.name = self.name.trim().to_owned();
        self.model = self.model.trim().to_owned();
        self.base_url = self.base_url.trim().trim_end_matches('/').to_owned();
        self.temperature = if self.temperature.is_finite() {
            self.temperature.clamp(0.0, MAX_TEMPERATURE)
        } else {
            0.0
        };
        if self.kind != ProviderKind::OpenaiCompatible {
            self.wire_api = WireApi::Chat;
            self.service_tier = None;
        }
        self.key_concurrency = self
            .key_concurrency
            .map(|n| n.clamp(1, MAX_KEY_CONCURRENCY));
        self.max_retries = self.max_retries.map(|n| n.min(MAX_RETRIES));
        if self.kind == ProviderKind::Mock {
            return Ok(self);
        }
        let url =
            reqwest::Url::parse(&self.base_url).map_err(|e| ConfigError::BadUrl(e.to_string()))?;
        if !url.username().is_empty() || url.password().is_some() {
            return Err(ConfigError::CredentialsInUrl);
        }
        match url.scheme() {
            "https" => {}
            "http" if is_loopback(&url) => {}
            "http" => return Err(ConfigError::InsecureUrl),
            other => return Err(ConfigError::BadUrl(format!("unsupported scheme {other}"))),
        }
        Ok(self)
    }

    /// Only the local presets accept an empty pool.
    pub fn allows_anonymous(&self) -> bool {
        self.kind == ProviderKind::OpenaiCompatible
            && is_loopback_url(&self.base_url)
            && presets()
                .iter()
                .any(|p| p.group == "local" && p.base_url == self.base_url.trim_end_matches('/'))
    }

    /// Identity used in cache keys: same model name on another host is a
    /// different provider.
    pub fn cache_identity(&self) -> String {
        match self.kind {
            ProviderKind::Mock => "mock".to_owned(),
            kind => format!("{}:{}", kind.as_str(), self.base_url),
        }
    }

    /// The endpoint family the requests go to, for the request log.
    pub fn wire_label(&self) -> &'static str {
        match (self.kind, self.wire_api) {
            (ProviderKind::Mock, _) => "mock",
            (ProviderKind::Anthropic, _) => "anthropic",
            (ProviderKind::OpenaiCompatible, wire) => wire.as_str(),
        }
    }
}

pub(crate) fn is_loopback(url: &reqwest::Url) -> bool {
    matches!(
        url.host_str(),
        Some("localhost" | "127.0.0.1" | "[::1]" | "::1")
    )
}

/// Whether `base_url` points to a loopback address (such as a local Ollama or
/// LM Studio server).
pub fn is_loopback_url(base_url: &str) -> bool {
    reqwest::Url::parse(base_url.trim())
        .is_ok_and(|u| matches!(u.scheme(), "http" | "https") && is_loopback(&u))
}

/// A starting point offered by "Add provider".
#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Preset {
    pub group: &'static str,
    pub name: &'static str,
    pub kind: ProviderKind,
    pub wire_api: WireApi,
    pub base_url: &'static str,
    /// Suggested model; empty means "fetch the list and pick one".
    pub model: &'static str,
    pub effort: Effort,
    pub service_tier: Option<ServiceTier>,
    pub key_concurrency: Option<u32>,
    pub max_retries: Option<u32>,
}

impl Preset {
    const fn new(name: &'static str, kind: ProviderKind, base_url: &'static str) -> Self {
        Self {
            group: "official",
            name,
            kind,
            wire_api: WireApi::Chat,
            base_url,
            model: "",
            effort: Effort::Low,
            service_tier: None,
            key_concurrency: None,
            max_retries: None,
        }
    }

    const fn group(mut self, group: &'static str) -> Self {
        self.group = group;
        self
    }

    const fn model(mut self, model: &'static str) -> Self {
        self.model = model;
        self
    }
}

/// AnyRouter relays Codex traffic: GPT models are served only on the
/// Responses API, at high effort on the priority tier (Codex "fast").
/// Each key carries two requests at a time and the upstream rate-limits
/// often, so requests spread over the pool and retry more.
pub const ANYROUTER: Preset = Preset {
    group: "platform",
    name: "AnyRouter (GPT-6 Astra)",
    kind: ProviderKind::OpenaiCompatible,
    wire_api: WireApi::Responses,
    base_url: "https://anyrouter.top/v1",
    model: "gpt-6-astra",
    effort: Effort::High,
    service_tier: Some(ServiceTier::Priority),
    key_concurrency: Some(2),
    max_retries: Some(10),
};

/// [`ANYROUTER`] with GPT-6.1 Sol.
pub const ANYROUTER_SOL: Preset = Preset {
    name: "AnyRouter (GPT-6.1 Sol)",
    model: "gpt-6.1-sol",
    ..ANYROUTER
};

/// AnyRouter's Claude Fable 5.1, on the Messages API (Claude format) with
/// the 1M-token context window.
pub const ANYROUTER_FABLE: Preset = Preset {
    name: "AnyRouter (Claude Fable 5.1)",
    kind: ProviderKind::Anthropic,
    wire_api: WireApi::Chat,
    base_url: "https://anyrouter.top",
    model: "claude-fable-5-1-reversed",
    service_tier: None,
    ..ANYROUTER
};

/// The base of the Messages API for `base_url`: an address that ends in
/// the API version (`…/v1`, as a relay's OpenAI address does) without it.
pub fn anthropic_base(base_url: &str) -> &str {
    base_url.strip_suffix("/v1").unwrap_or(base_url)
}

pub fn presets() -> Vec<Preset> {
    let openai = ProviderKind::OpenaiCompatible;
    vec![
        ANYROUTER,
        ANYROUTER_SOL,
        ANYROUTER_FABLE,
        Preset::new(
            "Anthropic",
            ProviderKind::Anthropic,
            "https://api.anthropic.com",
        )
        .model("claude-opus-5-5"),
        Preset {
            wire_api: WireApi::Responses,
            effort: Effort::Default,
            ..Preset::new("OpenAI (Responses)", openai, "https://api.openai.com/v1")
        },
        Preset::new("OpenAI", openai, "https://api.openai.com/v1"),
        Preset::new("DeepSeek", openai, "https://api.deepseek.com/v1")
            .group("domestic")
            .model("deepseek-chat"),
        Preset::new(
            "Qwen (DashScope)",
            openai,
            "https://dashscope.aliyuncs.com/compatible-mode/v1",
        )
        .group("domestic")
        .model("qwen-plus"),
        Preset::new("Kimi (Moonshot)", openai, "https://api.moonshot.cn/v1").group("domestic"),
        Preset::new("OpenRouter", openai, "https://openrouter.ai/api/v1").group("platform"),
        Preset::new(
            "Local (OpenAI-compatible)",
            openai,
            "http://localhost:11434/v1",
        )
        .group("local"),
        Preset::new(
            "Google Gemini",
            openai,
            "https://generativelanguage.googleapis.com/v1beta/openai",
        )
        .group("official"),
        Preset::new("xAI", openai, "https://api.x.ai/v1").group("official"),
        Preset::new("Mistral", openai, "https://api.mistral.ai/v1").group("official"),
        Preset::new("智谱 GLM", openai, "https://open.bigmodel.cn/api/paas/v4").group("domestic"),
        Preset::new("Z.ai", openai, "https://api.z.ai/api/paas/v4").group("domestic"),
        Preset::new(
            "豆包（火山方舟）",
            openai,
            "https://ark.cn-beijing.volces.com/api/v3",
        )
        .group("domestic"),
        Preset::new("MiniMax", openai, "https://api.minimaxi.com/v1").group("domestic"),
        Preset::new("MiniMax（国际）", openai, "https://api.minimax.io/v1").group("domestic"),
        Preset::new(
            "腾讯混元",
            openai,
            "https://api.hunyuan.cloud.tencent.com/v1",
        )
        .group("domestic"),
        Preset::new("百度千帆", openai, "https://qianfan.baidubce.com/v2").group("domestic"),
        Preset::new("阶跃星辰", openai, "https://api.stepfun.com/v1").group("domestic"),
        Preset::new(
            "通义千问（国际）",
            openai,
            "https://dashscope-intl.aliyuncs.com/compatible-mode/v1",
        )
        .group("domestic"),
        Preset::new("Kimi（国际）", openai, "https://api.moonshot.ai/v1").group("domestic"),
        Preset::new("硅基流动", openai, "https://api.siliconflow.cn/v1").group("platform"),
        Preset::new(
            "ModelScope",
            openai,
            "https://api-inference.modelscope.cn/v1",
        )
        .group("platform"),
        Preset::new("Groq", openai, "https://api.groq.com/openai/v1").group("platform"),
        Preset::new("Together", openai, "https://api.together.xyz/v1").group("platform"),
        Preset::new("Fireworks", openai, "https://api.fireworks.ai/inference/v1").group("platform"),
        Preset::new("Cerebras", openai, "https://api.cerebras.ai/v1").group("platform"),
        Preset::new("LM Studio", openai, "http://localhost:1234/v1").group("local"),
        Preset::new("vLLM", openai, "http://localhost:8000/v1").group("local"),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cfg(base_url: &str) -> ProviderConfig {
        ProviderConfig {
            id: "p1".into(),
            name: " DeepSeek ".into(),
            kind: ProviderKind::OpenaiCompatible,
            base_url: base_url.into(),
            model: "deepseek-chat".into(),
            temperature: 0.9,
            effort: Effort::Low,
            wire_api: WireApi::Chat,
            service_tier: None,
            key_concurrency: None,
            max_retries: None,
            long_context: None,
        }
    }

    #[test]
    fn validation_normalizes_and_rejects() {
        let ok = cfg("https://api.deepseek.com/v1/").validated().unwrap();
        assert_eq!(ok.base_url, "https://api.deepseek.com/v1");
        assert_eq!(ok.name, "DeepSeek");
        assert_eq!(ok.temperature, MAX_TEMPERATURE);
        assert!(cfg("http://localhost:11434/v1").validated().is_ok());
        assert!(cfg("http://127.0.0.1:8080/v1").validated().is_ok());
        assert_eq!(
            cfg("http://api.example.com/v1").validated(),
            Err(ConfigError::InsecureUrl)
        );
        assert_eq!(
            cfg("https://user:pw@api.example.com/v1").validated(),
            Err(ConfigError::CredentialsInUrl)
        );
        assert!(matches!(
            cfg("not a url").validated(),
            Err(ConfigError::BadUrl(_))
        ));
        assert!(matches!(
            cfg("ftp://x.com").validated(),
            Err(ConfigError::BadUrl(_))
        ));
    }

    #[test]
    fn cache_identity_includes_host() {
        let a = cfg("https://api.deepseek.com/v1").validated().unwrap();
        let b = cfg("https://openrouter.ai/api/v1").validated().unwrap();
        assert_ne!(a.cache_identity(), b.cache_identity());
    }

    #[test]
    fn config_serializes_without_secrets() {
        let json = serde_json::to_string(&cfg("https://x.com")).unwrap();
        assert!(json.contains("\"baseUrl\""));
        assert!(!json.to_lowercase().contains("key"));
    }

    /// Settings written before `wireApi` and `serviceTier` existed still load,
    /// and the defaults are not written back, so older versions keep reading
    /// the file this version saves.
    #[test]
    fn new_fields_are_additive() {
        let old = r#"{"id":"p","name":"n","kind":"openai_compatible","baseUrl":"https://x.com","model":"m","temperature":0.0,"effort":"low"}"#;
        let parsed: ProviderConfig = serde_json::from_str(old).unwrap();
        assert_eq!(parsed.wire_api, WireApi::Chat);
        assert_eq!(parsed.service_tier, None);
        let json = serde_json::to_string(&parsed).unwrap();
        assert!(
            !json.contains("wireApi") && !json.contains("serviceTier"),
            "{json}"
        );

        let mut any = cfg("https://anyrouter.top/v1");
        any.wire_api = WireApi::Responses;
        any.service_tier = Some(ServiceTier::Priority);
        let json = serde_json::to_string(&any).unwrap();
        assert!(json.contains(r#""wireApi":"responses""#), "{json}");
        assert!(json.contains(r#""serviceTier":"priority""#), "{json}");
        assert!(json.contains(r#""kind":"openai_compatible""#), "{json}");
        assert_eq!(serde_json::from_str::<ProviderConfig>(&json).unwrap(), any);
    }

    #[test]
    fn wire_and_tier_only_apply_to_openai_compatible() {
        let mut a = cfg("https://api.anthropic.com");
        a.kind = ProviderKind::Anthropic;
        a.wire_api = WireApi::Responses;
        a.service_tier = Some(ServiceTier::Flex);
        let a = a.validated().unwrap();
        assert_eq!((a.wire_api, a.service_tier), (WireApi::Chat, None));
        assert_eq!(a.wire_label(), "anthropic");
    }

    #[test]
    fn anyrouter_preset_matches_the_codex_setup() {
        let p = presets()
            .into_iter()
            .find(|p| p.base_url.contains("anyrouter"))
            .unwrap();
        assert_eq!(p.kind, ProviderKind::OpenaiCompatible);
        assert_eq!(p.wire_api, WireApi::Responses);
        assert_eq!(p.model, "gpt-6-astra");
        assert_eq!(p.effort, Effort::High);
        assert_eq!(p.service_tier, Some(ServiceTier::Priority));
    }

    #[test]
    fn anyrouter_offers_sol_and_fable() {
        let all = presets();
        let sol = all.iter().find(|p| p.model == "gpt-6.1-sol").unwrap();
        assert_eq!(
            (sol.kind, sol.wire_api),
            (ProviderKind::OpenaiCompatible, WireApi::Responses)
        );
        assert_eq!(sol.base_url, ANYROUTER.base_url);
        let fable = all
            .iter()
            .find(|p| p.model == "claude-fable-5-1-reversed")
            .unwrap();
        assert_eq!(fable.kind, ProviderKind::Anthropic);
        assert_eq!(fable.service_tier, None);
        assert_eq!(anthropic_base(fable.base_url), "https://anyrouter.top");
        assert_eq!(
            anthropic_base("https://anyrouter.top/v1"),
            "https://anyrouter.top"
        );
        assert_eq!(
            anthropic_base("https://api.anthropic.com"),
            "https://api.anthropic.com"
        );
    }

    #[test]
    fn efforts_above_high_are_sent_by_name() {
        assert_eq!(Effort::XHigh.as_param(), Some("xhigh"));
        assert_eq!(Effort::Max.as_param(), Some("max"));
        assert_eq!(Effort::Default.as_param(), None);
        let read: Effort = serde_json::from_str("\"xhigh\"").unwrap();
        assert_eq!(read, Effort::XHigh);
        assert_eq!(serde_json::to_string(&Effort::Max).unwrap(), "\"max\"");
        // The relay preset stays at high.
        assert_eq!(ANYROUTER.effort, Effort::High);
    }

    #[test]
    fn model_listing_validation_allows_an_empty_model_and_checks_the_url() {
        let mut draft = cfg("https://openrouter.ai/api/v1/");
        draft.name.clear();
        draft.model.clear();
        assert_eq!(draft.clone().validated(), Err(ConfigError::MissingName));
        let ok = draft.validated_for_models().unwrap();
        assert_eq!(ok.base_url, "https://openrouter.ai/api/v1");
        assert!(ok.model.is_empty());

        let mut insecure = cfg("http://openrouter.ai/api/v1");
        insecure.model.clear();
        assert_eq!(
            insecure.validated_for_models(),
            Err(ConfigError::InsecureUrl)
        );

        assert!(is_loopback_url("http://localhost:11434/v1"));
        assert!(is_loopback_url("http://127.0.0.1:8080/v1"));
        assert!(!is_loopback_url("https://api.openai.com/v1"));
    }
}
