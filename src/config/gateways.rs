//! Gateway Group schema types (`[gateways.<id>]`)

use super::{
    default_enabled, default_priority, default_weight, ApiKeyStrategy, AutoRoutingRule, LlmConfig,
    LlmModelConfig, LlmModelTarget, LlmProviderConfig, LlmRoutingStrategy, ProviderApiKeyConfig,
    ProviderFormat, TaskAdapter, TaskGatewayConfig, TaskOutputMode, TaskPipelineConfig,
    TaskTargetConfig, TaskType, UpstreamKeyLimits,
};
use indexmap::IndexMap;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;

pub(crate) const MAX_COMBO_DEPTH: usize = 3;

/// Functional kind of a Gateway Group.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GatewayKind {
    #[default]
    Llm,
    Embedding,
    Decision,
    Stt,
    Tts,
    Image,
    Rerank,
    Live,
}

impl GatewayKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Llm => "llm",
            Self::Embedding => "embedding",
            Self::Decision => "decision",
            Self::Stt => "stt",
            Self::Tts => "tts",
            Self::Image => "image",
            Self::Rerank => "rerank",
            Self::Live => "live",
        }
    }

    pub fn default_ingress(self) -> Vec<String> {
        match self {
            Self::Llm => vec!["openai".to_string(), "anthropic".to_string()],
            Self::Embedding => vec!["openai".to_string()],
            Self::Decision => vec!["decisions".to_string()],
            Self::Stt | Self::Tts | Self::Image => vec!["openai".to_string()],
            Self::Rerank => vec!["rerank".to_string()],
            Self::Live => vec!["gemini_live".to_string()],
        }
    }

    pub fn valid_formats(self) -> &'static [GatewayProviderFormat] {
        use GatewayProviderFormat::*;
        match self {
            Self::Llm => &[Openai, Anthropic, Gemini, GeminiCli, GeminiInteractions],
            Self::Embedding => &[Openai, Gemini, OpenaiEmbedding, GeminiEmbedding, Template],
            Self::Decision => &[
                GeminiDecision,
                Gemini,
                Jev,
                JevSystemone,
                CloudflareClef,
                Openai,
                Anthropic,
                Template,
            ],
            Self::Stt => &[
                Openai,
                Gemini,
                OpenaiStt,
                GroqStt,
                DeepgramStt,
                GeminiStt,
                GcloudStt,
                GeminiLiveStt,
                GeminiLiveTranscribeStt,
                DeepgramLiveStt,
                Template,
            ],
            Self::Tts => &[
                Openai,
                Gemini,
                OpenaiTts,
                ElevenlabsTts,
                GeminiTts,
                EdgeTts,
                GoogleTts,
                Template,
            ],
            Self::Image => &[Openai, Gemini, OpenaiImage, GeminiImage, Template],
            Self::Rerank => &[CohereRerank, JinaRerank, Decision, Template],
            Self::Live => &[Gemini, Openai],
        }
    }
}

/// Unified provider format/adapter valid inside a Gateway Group.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GatewayProviderFormat {
    #[default]
    Openai,
    Anthropic,
    Gemini,
    /// Gemini CLI (Google Code Assist, `cloudcode-pa`) with a Google OAuth pool.
    GeminiCli,
    /// Google Gemini Antigravity Agent Interactions API (`/v1beta/interactions`).
    GeminiInteractions,
    GeminiDecision,
    Jev,
    CloudflareClef,
    OpenaiTts,
    ElevenlabsTts,
    GeminiTts,
    EdgeTts,
    GoogleTts,
    OpenaiStt,
    GroqStt,
    DeepgramStt,
    GeminiStt,
    GcloudStt,
    GeminiLiveStt,
    GeminiLiveTranscribeStt,
    DeepgramLiveStt,
    OpenaiImage,
    GeminiImage,
    OpenaiEmbedding,
    GeminiEmbedding,
    CohereRerank,
    JinaRerank,
    Decision,
    JevSystemone,
    Template,
}

impl GatewayProviderFormat {
    pub fn is_valid_for_kind(self, kind: GatewayKind) -> bool {
        kind.valid_formats().contains(&self)
    }

    pub fn from_provider_format(fmt: ProviderFormat) -> Self {
        match fmt {
            ProviderFormat::Openai => Self::Openai,
            ProviderFormat::Anthropic => Self::Anthropic,
            ProviderFormat::Gemini => Self::Gemini,
            ProviderFormat::GeminiDecision => Self::GeminiDecision,
            ProviderFormat::Jev => Self::Jev,
            ProviderFormat::CloudflareClef => Self::CloudflareClef,
            ProviderFormat::GeminiInteractions => Self::GeminiInteractions,
        }
    }

    pub fn from_task_adapter(adapter: TaskAdapter) -> Self {
        match adapter {
            TaskAdapter::OpenaiTts => Self::OpenaiTts,
            TaskAdapter::ElevenlabsTts => Self::ElevenlabsTts,
            TaskAdapter::GeminiTts => Self::GeminiTts,
            TaskAdapter::EdgeTts => Self::EdgeTts,
            TaskAdapter::GoogleTts => Self::GoogleTts,
            TaskAdapter::OpenaiStt => Self::OpenaiStt,
            TaskAdapter::GroqStt => Self::GroqStt,
            TaskAdapter::DeepgramStt => Self::DeepgramStt,
            TaskAdapter::GeminiStt => Self::GeminiStt,
            TaskAdapter::GcloudStt => Self::GcloudStt,
            TaskAdapter::GeminiLiveStt => Self::GeminiLiveStt,
            TaskAdapter::GeminiLiveTranscribeStt => Self::GeminiLiveTranscribeStt,
            TaskAdapter::DeepgramLiveStt => Self::DeepgramLiveStt,
            TaskAdapter::OpenaiImage => Self::OpenaiImage,
            TaskAdapter::GeminiImage => Self::GeminiImage,
            TaskAdapter::OpenaiEmbedding => Self::OpenaiEmbedding,
            TaskAdapter::GeminiEmbedding => Self::GeminiEmbedding,
            TaskAdapter::CohereRerank => Self::CohereRerank,
            TaskAdapter::JinaRerank => Self::JinaRerank,
            TaskAdapter::DecisionRerank => Self::Decision,
            TaskAdapter::JevSystemone => Self::JevSystemone,
            TaskAdapter::Template => Self::Template,
        }
    }

    pub fn to_provider_format(self) -> ProviderFormat {
        match self {
            Self::Anthropic => ProviderFormat::Anthropic,
            Self::Gemini
            | Self::GeminiCli
            | Self::GeminiTts
            | Self::GoogleTts
            | Self::GeminiStt
            | Self::GcloudStt
            | Self::GeminiLiveStt
            | Self::GeminiLiveTranscribeStt
            | Self::GeminiImage
            | Self::GeminiEmbedding => ProviderFormat::Gemini,
            Self::GeminiDecision => ProviderFormat::GeminiDecision,
            Self::Jev | Self::JevSystemone => ProviderFormat::Jev,
            Self::CloudflareClef => ProviderFormat::CloudflareClef,
            Self::GeminiInteractions => ProviderFormat::GeminiInteractions,
            _ => ProviderFormat::Openai,
        }
    }

    pub fn to_task_adapter(self, kind: GatewayKind) -> TaskAdapter {
        match self {
            Self::Openai => match kind {
                GatewayKind::Embedding => TaskAdapter::OpenaiEmbedding,
                GatewayKind::Stt => TaskAdapter::OpenaiStt,
                GatewayKind::Tts => TaskAdapter::OpenaiTts,
                GatewayKind::Image => TaskAdapter::OpenaiImage,
                _ => TaskAdapter::Template,
            },
            Self::Gemini | Self::GeminiCli => match kind {
                GatewayKind::Embedding => TaskAdapter::GeminiEmbedding,
                GatewayKind::Stt => TaskAdapter::GeminiStt,
                GatewayKind::Tts => TaskAdapter::GeminiTts,
                GatewayKind::Image => TaskAdapter::GeminiImage,
                _ => TaskAdapter::Template,
            },
            Self::Jev | Self::JevSystemone => TaskAdapter::JevSystemone,
            Self::OpenaiTts => TaskAdapter::OpenaiTts,
            Self::ElevenlabsTts => TaskAdapter::ElevenlabsTts,
            Self::GeminiTts => TaskAdapter::GeminiTts,
            Self::EdgeTts => TaskAdapter::EdgeTts,
            Self::GoogleTts => TaskAdapter::GoogleTts,
            Self::OpenaiStt => TaskAdapter::OpenaiStt,
            Self::GroqStt => TaskAdapter::GroqStt,
            Self::DeepgramStt => TaskAdapter::DeepgramStt,
            Self::GeminiStt => TaskAdapter::GeminiStt,
            Self::GcloudStt => TaskAdapter::GcloudStt,
            Self::GeminiLiveStt => TaskAdapter::GeminiLiveStt,
            Self::GeminiLiveTranscribeStt => TaskAdapter::GeminiLiveTranscribeStt,
            Self::DeepgramLiveStt => TaskAdapter::DeepgramLiveStt,
            Self::OpenaiImage => TaskAdapter::OpenaiImage,
            Self::GeminiImage => TaskAdapter::GeminiImage,
            Self::OpenaiEmbedding => TaskAdapter::OpenaiEmbedding,
            Self::GeminiEmbedding => TaskAdapter::GeminiEmbedding,
            Self::CohereRerank => TaskAdapter::CohereRerank,
            Self::JinaRerank => TaskAdapter::JinaRerank,
            Self::Decision => TaskAdapter::DecisionRerank,
            Self::Anthropic
            | Self::GeminiDecision
            | Self::CloudflareClef
            | Self::GeminiInteractions
            | Self::Template => TaskAdapter::Template,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Openai => "openai",
            Self::Anthropic => "anthropic",
            Self::Gemini => "gemini",
            Self::GeminiCli => "gemini_cli",
            Self::GeminiInteractions => "gemini_interactions",
            Self::GeminiDecision => "gemini_decision",
            Self::Jev => "jev",
            Self::CloudflareClef => "cloudflare_clef",
            Self::OpenaiTts => "openai_tts",
            Self::ElevenlabsTts => "elevenlabs_tts",
            Self::GeminiTts => "gemini_tts",
            Self::EdgeTts => "edge_tts",
            Self::GoogleTts => "google_tts",
            Self::OpenaiStt => "openai_stt",
            Self::GroqStt => "groq_stt",
            Self::DeepgramStt => "deepgram_stt",
            Self::GeminiStt => "gemini_stt",
            Self::GcloudStt => "gcloud_stt",
            Self::GeminiLiveStt => "gemini_live_stt",
            Self::GeminiLiveTranscribeStt => "gemini_live_transcribe_stt",
            Self::DeepgramLiveStt => "deepgram_live_stt",
            Self::OpenaiImage => "openai_image",
            Self::GeminiImage => "gemini_image",
            Self::OpenaiEmbedding => "openai_embedding",
            Self::GeminiEmbedding => "gemini_embedding",
            Self::CohereRerank => "cohere_rerank",
            Self::JinaRerank => "jina_rerank",
            Self::Decision => "decision",
            Self::JevSystemone => "jev_systemone",
            Self::Template => "template",
        }
    }
}

/// Scoring mode for the `decision` rerank provider.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DecisionRerankMode {
    #[default]
    Binary,
    Graded,
}

impl DecisionRerankMode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Binary => "binary",
            Self::Graded => "graded",
        }
    }
}

/// Document batching strategy for the `decision` rerank provider.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DecisionRerankIsolation {
    #[default]
    PerDocument,
    Batch,
}

impl DecisionRerankIsolation {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::PerDocument => "per_document",
            Self::Batch => "batch",
        }
    }
}

fn default_decision_rerank_concurrency() -> usize {
    8
}
fn default_decision_rerank_max_documents() -> usize {
    1000
}
fn default_decision_rerank_max_doc_chars() -> usize {
    8000
}
fn default_decision_rerank_batch_max_questions() -> usize {
    32
}
fn default_decision_rerank_batch_max_chars() -> usize {
    48_000
}
fn default_decision_rerank_instructions() -> String {
    "Is this document relevant and useful for answering the query?".to_string()
}
fn default_decision_rerank_levels() -> Vec<String> {
    vec![
        "Irrelevant".to_string(),
        "Related but does not answer".to_string(),
        "Partially answers".to_string(),
        "Fully answers".to_string(),
    ]
}

/// Optional settings on `[gateways.rerank.providers.<name>.decision_rerank]`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DecisionRerankConfig {
    #[serde(default)]
    pub mode: DecisionRerankMode,
    #[serde(default)]
    pub isolation: DecisionRerankIsolation,
    #[serde(default = "default_decision_rerank_concurrency")]
    pub concurrency: usize,
    #[serde(default = "default_decision_rerank_max_documents")]
    pub max_documents: usize,
    #[serde(default = "default_decision_rerank_max_doc_chars")]
    pub max_doc_chars: usize,
    #[serde(default = "default_decision_rerank_batch_max_questions")]
    pub batch_max_questions: usize,
    #[serde(default = "default_decision_rerank_batch_max_chars")]
    pub batch_max_chars: usize,
    #[serde(default = "default_decision_rerank_instructions")]
    pub instructions: String,
    #[serde(default = "default_decision_rerank_levels")]
    pub levels: Vec<String>,
}

impl Default for DecisionRerankConfig {
    fn default() -> Self {
        Self {
            mode: DecisionRerankMode::Binary,
            isolation: DecisionRerankIsolation::PerDocument,
            concurrency: default_decision_rerank_concurrency(),
            max_documents: default_decision_rerank_max_documents(),
            max_doc_chars: default_decision_rerank_max_doc_chars(),
            batch_max_questions: default_decision_rerank_batch_max_questions(),
            batch_max_chars: default_decision_rerank_batch_max_chars(),
            instructions: default_decision_rerank_instructions(),
            levels: default_decision_rerank_levels(),
        }
    }
}

/// Provider scoped to a single Gateway Group.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GatewayProviderConfig {
    #[serde(default)]
    pub format: GatewayProviderFormat,
    #[serde(default)]
    pub base_url: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub host: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub api_key: Option<String>,
    #[serde(default, skip_serializing_if = "UpstreamKeyLimits::is_empty")]
    pub api_key_limits: UpstreamKeyLimits,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub api_keys: Vec<ProviderApiKeyConfig>,
    #[serde(default)]
    pub key_strategy: ApiKeyStrategy,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub api_key_pool: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub oauth_pool: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auth_header: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auth_prefix: Option<String>,
    #[serde(default, skip_serializing_if = "HashMap::is_empty")]
    pub headers: HashMap<String, String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub api_revision: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub poll_interval_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_poll_timeout_seconds: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeout_seconds: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub decision_gateway: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub decision_rerank: Option<DecisionRerankConfig>,
    /// Default upstream-native tools for OpenAI chat requests.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub native_tools: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub chromium_version: Option<String>,
    #[serde(default = "default_enabled")]
    pub enabled: bool,
}

impl From<&LlmProviderConfig> for GatewayProviderConfig {
    fn from(p: &LlmProviderConfig) -> Self {
        Self {
            format: if p.code_assist {
                GatewayProviderFormat::GeminiCli
            } else {
                GatewayProviderFormat::from_provider_format(p.format)
            },
            host: p.host.clone(),
            base_url: p.base_url.clone(),
            account_id: p.account_id.clone(),
            api_key: p.api_key.clone(),
            api_key_limits: p.api_key_limits,
            api_keys: p.api_keys.clone(),
            key_strategy: p.key_strategy.clone(),
            api_key_pool: p.api_key_pool.clone(),
            oauth_pool: p.oauth_pool.clone(),
            auth_header: p.auth_header.clone(),
            auth_prefix: p.auth_prefix.clone(),
            headers: p.headers.clone(),
            api_revision: p.api_revision.clone(),
            poll_interval_ms: p.poll_interval_ms,
            max_poll_timeout_seconds: p.max_poll_timeout_seconds,
            timeout_seconds: p.timeout_seconds,
            description: p.description.clone(),
            decision_gateway: None,
            decision_rerank: None,
            native_tools: p.native_tools.clone(),
            chromium_version: None,
            enabled: p.enabled,
        }
    }
}

impl GatewayProviderConfig {
    pub fn to_llm_provider(&self) -> LlmProviderConfig {
        LlmProviderConfig {
            host: self.host.clone(),
            format: self.format.to_provider_format(),
            base_url: if self.format == GatewayProviderFormat::GeminiCli
                && self.base_url.trim().is_empty()
            {
                crate::llm::code_assist::DEFAULT_BASE_URL.to_string()
            } else if self.format == GatewayProviderFormat::EdgeTts
                && self.base_url.trim().is_empty()
            {
                crate::tasks::edge_tts::DEFAULT_BASE_URL.to_string()
            } else if self.format == GatewayProviderFormat::GoogleTts
                && self.base_url.trim().is_empty()
            {
                crate::tasks::google_tts::DEFAULT_BASE_URL.to_string()
            } else if self.format == GatewayProviderFormat::GeminiInteractions
                && self.base_url.trim().is_empty()
            {
                crate::llm::interactions::DEFAULT_BASE_URL.to_string()
            } else {
                self.base_url.clone()
            },
            account_id: self.account_id.clone(),
            api_key: self.api_key.clone(),
            api_key_limits: self.api_key_limits,
            api_keys: self.api_keys.clone(),
            key_strategy: self.key_strategy.clone(),
            api_key_pool: self.api_key_pool.clone(),
            oauth_pool: self.oauth_pool.clone(),
            auth_header: self.auth_header.clone(),
            auth_prefix: self.auth_prefix.clone(),
            headers: self.headers.clone(),
            code_assist: self.format == GatewayProviderFormat::GeminiCli,
            native_tools: self.native_tools.clone(),
            api_revision: self.api_revision.clone(),
            poll_interval_ms: self.poll_interval_ms,
            max_poll_timeout_seconds: self.max_poll_timeout_seconds,
            timeout_seconds: self.timeout_seconds,
            description: self.description.clone(),
            enabled: self.enabled,
        }
    }
}

/// Auto-routing classification mode on a combo with `strategy = "auto"`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ComboAutoMode {
    #[default]
    Difficulty,
    Rules,
}

fn default_auto_decision_gateway() -> String {
    "decision".to_string()
}

fn default_auto_threshold() -> f64 {
    0.85
}

fn default_auto_timeout() -> u64 {
    750
}

/// Configuration block `[gateways.<id>.combos.auto]` when `combo.strategy = "auto"`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ComboAutoConfig {
    pub decision_combo: String,
    #[serde(default = "default_auto_decision_gateway")]
    pub decision_gateway: String,
    #[serde(default)]
    pub mode: ComboAutoMode,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fast_combo: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub strong_combo: Option<String>,
    #[serde(default = "default_auto_threshold")]
    pub fast_threshold: f64,
    #[serde(default = "default_auto_timeout")]
    pub timeout_ms: u64,
    #[serde(default)]
    pub shadow: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub rules: Vec<AutoRoutingRule>,
}

fn is_true(v: &bool) -> bool {
    *v
}

fn is_false(v: &bool) -> bool {
    !*v
}

/// Context window compression mode for `live` gateway targets.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LiveContextCompression {
    #[default]
    Auto,
    Off,
}

/// Target deployment inside a Gateway Group combo.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GatewayTargetConfig {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub combo: Option<String>,
    #[serde(default)]
    pub provider: String,
    #[serde(default)]
    pub model: String,
    #[serde(default = "default_priority")]
    pub priority: u32,
    #[serde(default = "default_weight")]
    pub weight: u32,
    #[serde(default)]
    pub input_cost_per_million: f64,
    #[serde(default)]
    pub output_cost_per_million: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unit_cost: Option<f64>,
    #[serde(default = "default_enabled", skip_serializing_if = "is_true")]
    pub supports_vision: bool,
    #[serde(default, skip_serializing_if = "is_false")]
    pub supports_audio: bool,
    #[serde(default = "default_enabled", skip_serializing_if = "is_true")]
    pub supports_tools: bool,
    /// Optional native tool override. An empty list disables provider defaults.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub native_tools: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub adapter: Option<TaskAdapter>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub method: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub endpoint_path: Option<String>,
    #[serde(default, skip_serializing_if = "HashMap::is_empty")]
    pub headers: HashMap<String, String>,
    #[serde(default, skip_serializing_if = "HashMap::is_empty")]
    pub static_params: HashMap<String, serde_json::Value>,
    #[serde(default, skip_serializing_if = "HashMap::is_empty")]
    pub param_value_map: HashMap<String, HashMap<String, String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub request_template: Option<serde_json::Value>,
    #[serde(default, skip_serializing_if = "HashMap::is_empty")]
    pub response_map: HashMap<String, String>,
    #[serde(default)]
    pub output_mode: TaskOutputMode,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeout_seconds: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_concurrent_sessions: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub audio_input_cost_per_million: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub audio_output_cost_per_million: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub video_input_cost_per_million: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_voice: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context_compression: Option<LiveContextCompression>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub transparent_resume: Option<bool>,
    #[serde(default = "default_enabled")]
    pub enabled: bool,
}

impl From<&LlmModelTarget> for GatewayTargetConfig {
    fn from(t: &LlmModelTarget) -> Self {
        Self {
            combo: t.combo.clone(),
            provider: t.provider.clone(),
            model: t.model.clone(),
            priority: t.priority,
            weight: t.weight,
            input_cost_per_million: t.input_cost_per_million,
            output_cost_per_million: t.output_cost_per_million,
            unit_cost: None,
            supports_vision: t.supports_vision,
            supports_audio: t.supports_audio,
            supports_tools: t.supports_tools,
            native_tools: t.native_tools.clone(),
            adapter: None,
            method: None,
            endpoint_path: None,
            headers: HashMap::new(),
            static_params: HashMap::new(),
            param_value_map: HashMap::new(),
            request_template: None,
            response_map: HashMap::new(),
            output_mode: TaskOutputMode::default(),
            timeout_seconds: None,
            max_concurrent_sessions: None,
            audio_input_cost_per_million: None,
            audio_output_cost_per_million: None,
            video_input_cost_per_million: None,
            default_voice: None,
            context_compression: None,
            transparent_resume: None,
            enabled: t.enabled,
        }
    }
}

impl GatewayTargetConfig {
    pub fn effective_transparent_resume(&self) -> bool {
        self.transparent_resume.unwrap_or(true)
    }

    pub fn effective_context_compression(&self) -> LiveContextCompression {
        self.context_compression.unwrap_or_default()
    }
    pub fn to_llm_target(&self) -> LlmModelTarget {
        LlmModelTarget {
            combo: self.combo.clone(),
            provider: self.provider.clone(),
            model: self.model.clone(),
            priority: self.priority,
            weight: self.weight,
            input_cost_per_million: self.input_cost_per_million,
            output_cost_per_million: self.output_cost_per_million,
            supports_vision: self.supports_vision,
            supports_audio: self.supports_audio,
            supports_tools: self.supports_tools,
            native_tools: self.native_tools.clone(),
            enabled: self.enabled,
        }
    }
}

#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum SplitMerge {
    #[default]
    Aggregate,
    Join,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ComboSplitConfig {
    pub planner: String,
    pub worker: String,
    #[serde(default)]
    pub merge: SplitMerge,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub aggregator: Option<String>,
    #[serde(default = "split_default_subtasks")]
    pub max_subtasks: usize,
    #[serde(default = "split_default_parallel")]
    pub max_parallel: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subtask_max_tokens: Option<u64>,
    #[serde(default = "split_default_timeout")]
    pub timeout_secs: u64,
}

fn split_default_subtasks() -> usize {
    8
}
fn split_default_parallel() -> usize {
    4
}
fn split_default_timeout() -> u64 {
    300
}

/// Combo / virtual model configured inside a Gateway Group.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct ResponseCacheConfig {
    pub enabled: bool,
    pub ttl_secs: u64,
    pub semantic: bool,
    pub embedding_gateway: Option<String>,
    pub embedding_combo: Option<String>,
    pub similarity_threshold: f64,
    pub max_entries: u32,
    pub allow_nonzero_temperature: bool,
}

impl Default for ResponseCacheConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            ttl_secs: 3600,
            semantic: false,
            embedding_gateway: None,
            embedding_combo: None,
            similarity_threshold: 0.95,
            max_entries: 5000,
            allow_nonzero_temperature: false,
        }
    }
}

#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum JsonGuardRepairStrategy {
    #[default]
    SameThenNext,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
#[serde(default)]
pub struct JsonGuardConfig {
    pub enabled: bool,
    pub max_repairs: u8,
    pub repair_strategy: JsonGuardRepairStrategy,
}

impl Default for JsonGuardConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            max_repairs: 2,
            repair_strategy: JsonGuardRepairStrategy::SameThenNext,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct McpToolLoopConfig {
    pub servers: Vec<String>,
    pub tools: Vec<String>,
    pub max_steps: u32,
    pub step_timeout_seconds: u64,
    pub parallel_tool_calls: bool,
    pub expose_trace: bool,
}

impl McpToolLoopConfig {
    pub(crate) const MAX_STEPS: u32 = 32;
    pub(crate) const MAX_SERVERS: usize = 16;
    pub(crate) const MAX_STEP_TIMEOUT_SECONDS: u64 = 120;
}

impl Default for McpToolLoopConfig {
    fn default() -> Self {
        Self {
            servers: Vec::new(),
            tools: Vec::new(),
            max_steps: 8,
            step_timeout_seconds: 60,
            parallel_tool_calls: true,
            expose_trace: false,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GatewayComboConfig {
    pub id: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub aliases: Vec<String>,
    #[serde(default)]
    pub strategy: LlmRoutingStrategy,
    #[serde(default)]
    pub targets: Vec<GatewayTargetConfig>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auto: Option<ComboAutoConfig>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub split: Option<ComboSplitConfig>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cache: Option<ResponseCacheConfig>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mcp_tools: Option<McpToolLoopConfig>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub json_guard: Option<JsonGuardConfig>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub vision_fallback_model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub audio_fallback_model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub vision_bridge_prompt: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub audio_bridge_prompt: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cooldown_seconds: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_retries: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub nested_timeout_seconds: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub nested_max_sends: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(default = "default_enabled")]
    pub enabled: bool,
}

impl From<&LlmModelConfig> for GatewayComboConfig {
    fn from(m: &LlmModelConfig) -> Self {
        Self {
            id: m.id.clone(),
            aliases: m.aliases.clone(),
            strategy: m.strategy,
            targets: m.targets.iter().map(GatewayTargetConfig::from).collect(),
            auto: m.auto.clone(),
            split: m.split.clone(),
            cache: None,
            mcp_tools: None,
            json_guard: None,
            vision_fallback_model: m.vision_fallback_model.clone(),
            audio_fallback_model: m.audio_fallback_model.clone(),
            vision_bridge_prompt: m.vision_bridge_prompt.clone(),
            audio_bridge_prompt: m.audio_bridge_prompt.clone(),
            cooldown_seconds: m.cooldown_seconds,
            max_retries: m.max_retries,
            nested_timeout_seconds: m.nested_timeout_seconds,
            nested_max_sends: m.nested_max_sends,
            description: m.description.clone(),
            enabled: m.enabled,
        }
    }
}

impl GatewayComboConfig {
    pub fn to_llm_model(&self) -> LlmModelConfig {
        LlmModelConfig {
            id: self.id.clone(),
            aliases: self.aliases.clone(),
            strategy: self.strategy,
            targets: self
                .targets
                .iter()
                .map(GatewayTargetConfig::to_llm_target)
                .collect(),
            vision_fallback_model: self.vision_fallback_model.clone(),
            audio_fallback_model: self.audio_fallback_model.clone(),
            vision_bridge_prompt: self.vision_bridge_prompt.clone(),
            audio_bridge_prompt: self.audio_bridge_prompt.clone(),
            cooldown_seconds: self.cooldown_seconds,
            max_retries: self.max_retries,
            nested_timeout_seconds: self.nested_timeout_seconds,
            nested_max_sends: self.nested_max_sends,
            auto: self.auto.clone(),
            split: self.split.clone(),
            description: self.description.clone(),
            enabled: self.enabled,
        }
    }
}

/// A named Gateway Group `[gateways.<id>]`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GatewayGroupConfig {
    #[serde(default)]
    pub kind: GatewayKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub ingress: Vec<String>,
    #[serde(default = "default_enabled")]
    pub enabled: bool,
    #[serde(default)]
    pub default: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(default)]
    pub providers: IndexMap<String, GatewayProviderConfig>,
    #[serde(default)]
    pub combos: Vec<GatewayComboConfig>,
    /// Set when normalization supplies a group absent from the input config.
    #[serde(skip)]
    pub(crate) implicit_default: bool,
}

impl Default for GatewayGroupConfig {
    fn default() -> Self {
        Self {
            kind: GatewayKind::Llm,
            path: None,
            ingress: Vec::new(),
            enabled: true,
            default: false,
            description: None,
            providers: IndexMap::new(),
            combos: Vec::new(),
            implicit_default: false,
        }
    }
}

impl GatewayGroupConfig {
    /// Effective HTTP mount prefix without trailing slash (defaults to `/{id}/v1`).
    pub fn effective_path(&self, id: &str) -> String {
        match self.path.as_deref() {
            Some(raw) => {
                let trimmed = raw.trim();
                if trimmed == "/" {
                    "/".to_string()
                } else {
                    trimmed.trim_end_matches('/').to_string()
                }
            }
            None => format!("/{}/v1", id),
        }
    }

    pub fn effective_ingress(&self) -> Vec<String> {
        if self.ingress.is_empty() {
            self.kind.default_ingress()
        } else {
            self.ingress.clone()
        }
    }
}

impl GatewayKind {
    pub fn to_task_type(self) -> TaskType {
        match self {
            Self::Tts => TaskType::TextToAudio,
            Self::Stt => TaskType::AudioToText,
            Self::Image => TaskType::TextToImage,
            Self::Embedding => TaskType::Embedding,
            Self::Rerank => TaskType::Rerank,
            Self::Decision => TaskType::JevDecision,
            Self::Llm | Self::Live => TaskType::Custom,
        }
    }
}

impl GatewayComboConfig {
    pub fn to_task_pipeline(
        &self,
        kind: GatewayKind,
        providers: &IndexMap<String, GatewayProviderConfig>,
    ) -> TaskPipelineConfig {
        let targets = self
            .targets
            .iter()
            .map(|t| {
                let prov_cfg = providers.get(&t.provider);
                let prov_fmt = prov_cfg
                    .map(|p| p.format)
                    .unwrap_or(GatewayProviderFormat::Openai);
                let mut static_params = t.static_params.clone();
                if let Some(ver) = prov_cfg
                    .and_then(|p| p.chromium_version.as_deref())
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    static_params
                        .entry("chromium_version".to_string())
                        .or_insert_with(|| serde_json::Value::String(ver.to_string()));
                }
                TaskTargetConfig {
                    provider: Some(t.provider.clone()),
                    url: None,
                    api_key: None,
                    api_keys: Vec::new(),
                    key_strategy: ApiKeyStrategy::default(),
                    api_key_pool: None,
                    oauth_pool: None,
                    auth_header: prov_cfg.and_then(|p| p.auth_header.clone()),
                    auth_prefix: prov_cfg.and_then(|p| p.auth_prefix.clone()),
                    adapter: t.adapter.unwrap_or_else(|| prov_fmt.to_task_adapter(kind)),
                    model: t.model.clone(),
                    priority: t.priority,
                    weight: t.weight,
                    method: t.method.clone(),
                    endpoint_path: t.endpoint_path.clone(),
                    headers: t.headers.clone(),
                    static_params,
                    param_value_map: t.param_value_map.clone(),
                    request_template: t.request_template.clone(),
                    response_map: t.response_map.clone(),
                    output_mode: t.output_mode,
                    timeout_seconds: t.timeout_seconds,
                    enabled: t.enabled,
                }
            })
            .collect();
        TaskPipelineConfig {
            id: self.id.clone(),
            task_type: kind.to_task_type(),
            description: self.description.clone(),
            strategy: self.strategy,
            input_schema: None,
            output_schema: None,
            targets,
            cooldown_seconds: self.cooldown_seconds,
            max_retries: self.max_retries,
            enabled: self.enabled,
        }
    }
}

impl LlmConfig {
    /// Build a group-scoped `LlmConfig` inheriting global defaults/pricing/db settings.
    pub fn from_gateway_group(id: &str, group: &GatewayGroupConfig, global: &LlmConfig) -> Self {
        let providers = group
            .providers
            .iter()
            .map(|(k, v)| (k.clone(), v.to_llm_provider()))
            .collect();
        let models = group
            .combos
            .iter()
            .map(GatewayComboConfig::to_llm_model)
            .collect();
        Self {
            enabled: group.enabled,
            path_prefix: group.effective_path(id),
            db_path: global.db_path.clone(),
            default_timeout_seconds: global.default_timeout_seconds,
            default_cooldown_seconds: global.default_cooldown_seconds,
            default_max_retries: global.default_max_retries,
            default_vision_fallback_model: global.default_vision_fallback_model.clone(),
            default_audio_fallback_model: global.default_audio_fallback_model.clone(),
            providers,
            prompt_cache_pricing: global.prompt_cache_pricing.clone(),
            auto_routing: None,
            models,
        }
    }
}

impl TaskGatewayConfig {
    /// Build a group-scoped `TaskGatewayConfig` inheriting global defaults.
    pub fn from_gateway_group(
        id: &str,
        group: &GatewayGroupConfig,
        global: &TaskGatewayConfig,
    ) -> Self {
        let pipelines = group
            .combos
            .iter()
            .map(|c| c.to_task_pipeline(group.kind, &group.providers))
            .collect();
        Self {
            enabled: group.enabled,
            path_prefix: group.effective_path(id),
            default_timeout_seconds: global.default_timeout_seconds,
            default_cooldown_seconds: global.default_cooldown_seconds,
            default_max_retries: global.default_max_retries,
            pipelines,
        }
    }
}
