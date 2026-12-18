use super::*;

/// Wire format supported by an upstream LLM provider
#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ProviderFormat {
    /// OpenAI-compatible API (`/chat/completions`, `/embeddings`, `/models`)
    #[default]
    Openai,
    /// Anthropic Messages API (`/v1/messages`)
    Anthropic,
    /// Google Gemini API (`/v1beta/models/{model}:generateContent`)
    Gemini,
    /// Google Gemini Decision API (`/v1beta/decisions`)
    GeminiDecision,
    /// TypeSafe AI Jev System One structured decision API (`/v1/systemone`)
    Jev,
    /// Cloudflare Workers AI Clef structured decision models (`/accounts/{account_id}/ai/run/@cf/cloudflare/...`)
    CloudflareClef,
    /// Google Gemini Antigravity Agent Interactions API (`/v1beta/interactions`)
    GeminiInteractions,
}

/// Routing strategy across a virtual model's target deployments
#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum LlmRoutingStrategy {
    /// Ordered by `priority` ascending (lowest number = highest tier), falling back down the chain
    #[default]
    Priority,
    /// Rotate across healthy targets in round-robin order
    RoundRobin,
    /// Weighted random across healthy targets
    Weighted,
    /// Uniform random across healthy targets
    Random,
    /// Classifier-driven automatic routing across combos (LLM kind only)
    Auto,
    /// Decompose a chat request into parallel subtasks.
    Split,
}

/// Inline API key entry for an LLM provider
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProviderApiKeyConfig {
    /// Optional human-readable label (e.g., "team-a", "tier1-key")
    #[serde(default)]
    pub label: Option<String>,
    /// Literal API key or `$ENV_VAR` / `${ENV_VAR}` reference
    pub key: String,
    /// Optional account ID associated with this key (supports `$ENV_VAR` / `${ENV_VAR}`)
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account_id: Option<String>,
    /// Relative weight when `key_strategy = "weight"`
    #[serde(default = "default_weight")]
    pub weight: u32,
    /// Whether this key is enabled
    #[serde(default = "default_enabled")]
    pub enabled: bool,
    #[serde(default, skip_serializing_if = "UpstreamKeyLimits::is_empty")]
    pub limits: UpstreamKeyLimits,
}

/// Upstream LLM provider configuration
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LlmProviderConfig {
    /// Upstream wire format
    #[serde(default)]
    pub format: ProviderFormat,
    /// Base URL (e.g., "https://api.openai.com/v1" or "https://api.anthropic.com")
    #[serde(default)]
    pub base_url: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub host: Option<String>,
    /// Optional default account ID (used when a key does not specify its own `account_id`)
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account_id: Option<String>,
    /// Single API key (optional if `api_keys` or `api_key_pool` is used, or keyless local server like Ollama)
    #[serde(default)]
    pub api_key: Option<String>,
    #[serde(default, skip_serializing_if = "UpstreamKeyLimits::is_empty")]
    pub api_key_limits: UpstreamKeyLimits,
    /// Multiple inline API keys for per-provider load balancing and failover
    #[serde(default)]
    pub api_keys: Vec<ProviderApiKeyConfig>,
    /// Load-balancing strategy across `api_keys` (`round_robin`, `random`, `weight`)
    #[serde(default)]
    pub key_strategy: ApiKeyStrategy,
    /// Reference to `[api_key_pools.<name>]` for key rotation
    #[serde(default)]
    pub api_key_pool: Option<String>,
    /// Reference to `[oauth_pools.<name>]` (mutually exclusive with API keys / key pool)
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub oauth_pool: Option<String>,
    /// Optional header name used when injecting `api_key` / `api_keys` (e.g. `"api-key"` for Azure OpenAI)
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auth_header: Option<String>,
    /// Optional prefix applied before key value when injecting `auth_header` (e.g. `""` or `"Bearer "`)
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auth_prefix: Option<String>,
    /// Extra headers added when calling this provider
    #[serde(default)]
    pub headers: HashMap<String, String>,
    /// Gemini format over the Gemini CLI (Google Code Assist) transport; `account_id` is then an
    /// optional GCP project override. Set from gateway format `gemini_cli`.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub code_assist: bool,
    /// Default upstream-native tools for OpenAI chat requests.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub native_tools: Vec<String>,
    /// Optional `Api-Revision` header for Gemini Interactions (`gemini_interactions`), e.g. `"2026-05-20"`
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub api_revision: Option<String>,
    /// Optional polling interval (ms) for background Gemini Interactions wrapper (default 3000)
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub poll_interval_ms: Option<u64>,
    /// Optional max poll timeout (seconds) for background Gemini Interactions wrapper (default 900)
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_poll_timeout_seconds: Option<u64>,
    /// Optional per-provider timeout override in seconds
    #[serde(default)]
    pub timeout_seconds: Option<u64>,
    /// Optional human description
    #[serde(default)]
    pub description: Option<String>,
    /// Whether provider is enabled
    #[serde(default = "default_enabled")]
    pub enabled: bool,
}

/// One upstream deployment or child combo for a virtual model
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LlmModelTarget {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub combo: Option<String>,
    /// Provider key in `[llm.providers.<name>]`
    pub provider: String,
    /// Upstream model identifier sent to that provider
    pub model: String,
    /// Tier priority (1 = primary, 2 = secondary fallback, etc.)
    #[serde(default = "default_priority")]
    pub priority: u32,
    /// Weight for `weighted` routing strategy
    #[serde(default = "default_weight")]
    pub weight: u32,
    /// Estimated USD cost per 1M input/prompt tokens
    #[serde(default)]
    pub input_cost_per_million: f64,
    /// Estimated USD cost per 1M output/completion tokens
    #[serde(default)]
    pub output_cost_per_million: f64,
    /// Whether this target natively supports image/vision inputs
    #[serde(default = "default_enabled")]
    pub supports_vision: bool,
    /// Whether this target natively supports audio inputs
    #[serde(default)]
    pub supports_audio: bool,
    /// Whether this target accepts tool / function calling definitions
    #[serde(default = "default_enabled")]
    pub supports_tools: bool,
    /// Optional native tool override. An empty list disables provider defaults.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub native_tools: Option<Vec<String>>,
    /// Whether this target is enabled
    #[serde(default = "default_enabled")]
    pub enabled: bool,
}

pub(super) fn default_priority() -> u32 {
    1
}

/// Virtual model / combo route configuration
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LlmModelConfig {
    /// Public model ID exposed in `/v1/models` and matched by requests
    pub id: String,
    /// Optional model aliases that also resolve to this model
    #[serde(default)]
    pub aliases: Vec<String>,
    /// Load-balancing / fallback strategy across `targets`
    #[serde(default)]
    pub strategy: LlmRoutingStrategy,
    /// Candidate upstream provider+model targets
    #[serde(default)]
    pub targets: Vec<LlmModelTarget>,
    /// Fallback/sidecar model to preprocess images when primary target lacks vision support
    #[serde(default)]
    pub vision_fallback_model: Option<String>,
    /// Fallback/sidecar model to preprocess audio when primary target lacks audio support
    #[serde(default)]
    pub audio_fallback_model: Option<String>,
    /// Optional custom system/extraction prompt for the vision bridge helper
    #[serde(default)]
    pub vision_bridge_prompt: Option<String>,
    /// Optional custom transcription/analysis prompt for the audio bridge helper
    #[serde(default)]
    pub audio_bridge_prompt: Option<String>,
    /// Cooldown override in seconds after a target failure
    #[serde(default)]
    pub cooldown_seconds: Option<u64>,
    /// Max fallback retries override for this model
    #[serde(default)]
    pub max_retries: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub nested_timeout_seconds: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub nested_max_sends: Option<u32>,
    /// Combo-scoped auto-routing settings when `strategy == auto`
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auto: Option<crate::config::gateways::ComboAutoConfig>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub split: Option<crate::config::gateways::ComboSplitConfig>,
    /// Optional description
    #[serde(default)]
    pub description: Option<String>,
    /// Whether this virtual model is enabled
    #[serde(default = "default_enabled")]
    pub enabled: bool,
}

pub(super) fn default_llm_path_prefix() -> String {
    "/v1".to_string()
}

pub(super) fn default_llm_db_path() -> String {
    "./open-gateway.db".to_string()
}

pub(super) fn default_llm_timeout() -> u64 {
    120
}

pub(super) fn default_llm_cooldown() -> u64 {
    60
}

pub(super) fn default_llm_max_retries() -> u32 {
    3
}

/// USD per million tokens for a resolved provider/model. Separate from client billing.
#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
pub struct PromptCachePricing {
    pub input_per_million: f64,
    pub cache_read_per_million: f64,
    #[serde(default)]
    pub cache_write_per_million: Option<f64>,
    #[serde(default)]
    pub cache_write_long_per_million: Option<f64>,
    pub output_per_million: f64,
}

/// Opt-in Gemini Decision 1 routing for the configured `auto` virtual model.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AutoRoutingConfig {
    pub decision_provider: String,
    #[serde(default)]
    pub strategy: AutoRoutingStrategy,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub rules: Vec<AutoRoutingRule>,
    /// Existing virtual chat models to use in place of the corresponding inline tier.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fast_combo: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub strong_combo: Option<String>,
    #[serde(default = "default_auto_routing_threshold")]
    pub fast_threshold: f64,
    #[serde(default = "default_auto_routing_timeout")]
    pub timeout_ms: u64,
    /// Classify requests and report the result while serving the strong tier.
    #[serde(default)]
    pub shadow: bool,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AutoRoutingStrategy {
    #[default]
    Difficulty,
    CustomRules,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AutoRoutingRule {
    pub condition: String,
    pub combo: String,
}

impl AutoRoutingConfig {
    pub fn combo_for_tier(&self, priority: u32) -> Option<&str> {
        match priority {
            1 => self.strong_combo.as_deref(),
            2 => self.fast_combo.as_deref(),
            _ => None,
        }
    }
}

pub(super) fn default_auto_routing_threshold() -> f64 {
    0.85
}

pub(super) fn default_auto_routing_timeout() -> u64 {
    750
}

/// LLM Router module configuration
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LlmConfig {
    /// Whether the LLM Router API endpoints are mounted
    #[serde(default)]
    pub enabled: bool,
    /// Mount prefix for OpenAI/Anthropic compatible endpoints (default: "/v1")
    #[serde(default = "default_llm_path_prefix")]
    pub path_prefix: String,
    /// SQLite database path for virtual keys and usage logs
    #[serde(default = "default_llm_db_path")]
    pub db_path: String,
    /// Default upstream timeout in seconds
    #[serde(default = "default_llm_timeout")]
    pub default_timeout_seconds: u64,
    /// Default cooldown in seconds for failing targets
    #[serde(default = "default_llm_cooldown")]
    pub default_cooldown_seconds: u64,
    /// Default max fallback retries per request
    #[serde(default = "default_llm_max_retries")]
    pub default_max_retries: u32,
    /// Global default vision fallback helper model (`model_id` or `provider/model`)
    #[serde(default)]
    pub default_vision_fallback_model: Option<String>,
    /// Global default audio fallback helper model (`model_id` or `provider/model`)
    #[serde(default)]
    pub default_audio_fallback_model: Option<String>,
    /// Configured upstream LLM providers keyed by name
    #[serde(default)]
    pub providers: HashMap<String, LlmProviderConfig>,
    /// Optional upstream estimates keyed by the resolved `provider/model`.
    #[serde(default, skip_serializing_if = "HashMap::is_empty")]
    pub prompt_cache_pricing: HashMap<String, PromptCachePricing>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auto_routing: Option<AutoRoutingConfig>,
    /// Configured virtual models / combo fallback chains
    #[serde(default)]
    pub models: Vec<LlmModelConfig>,
}

impl Default for LlmConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            path_prefix: default_llm_path_prefix(),
            db_path: default_llm_db_path(),
            default_timeout_seconds: default_llm_timeout(),
            default_cooldown_seconds: default_llm_cooldown(),
            default_max_retries: default_llm_max_retries(),
            default_vision_fallback_model: None,
            default_audio_fallback_model: None,
            providers: HashMap::new(),
            prompt_cache_pricing: HashMap::new(),
            auto_routing: None,
            models: Vec::new(),
        }
    }
}

impl LlmConfig {
    pub(crate) fn is_auto_chat_target(&self, provider: &str, model: &str) -> bool {
        let model_id = model.strip_prefix("models/").unwrap_or(model);
        !model_id.trim().is_empty()
            && model.trim() == model
            && self
                .providers
                .get(provider)
                .is_some_and(|provider| match provider.format {
                    ProviderFormat::Jev
                    | ProviderFormat::GeminiDecision
                    | ProviderFormat::CloudflareClef
                    | ProviderFormat::GeminiInteractions => false,
                    ProviderFormat::Gemini => {
                        !crate::llm::catalog::is_gemini_decision_model(model)
                            && !model_id.starts_with("gemini-embedding")
                            && !model_id.starts_with("text-embedding")
                    }
                    _ => true,
                })
    }

    /// Inspect enabled leaves without changing strategy order or runtime counters.
    pub(crate) fn any_combo_leaf(
        &self,
        id: &str,
        depth: usize,
        test: &impl Fn(&LlmModelTarget) -> bool,
    ) -> bool {
        depth < super::gateways::MAX_COMBO_DEPTH
            && self
                .models
                .iter()
                .find(|combo| combo.id == id && combo.enabled)
                .is_some_and(|combo| {
                    combo
                        .targets
                        .iter()
                        .filter(|target| target.enabled)
                        .any(|target| match &target.combo {
                            Some(child) => self.any_combo_leaf(child, depth + 1, test),
                            None => test(target),
                        })
                })
    }

    pub(super) fn has_auto_chat_combo(&self, id: &str) -> bool {
        id != "auto"
            && self.models.iter().any(|combo| {
                combo.id == id
                    && combo.targets.iter().any(|target| {
                        target.enabled && self.is_auto_chat_target(&target.provider, &target.model)
                    })
            })
    }

    /// Mount prefix without a trailing slash (e.g., "/v1")
    pub fn base_path(&self) -> String {
        self.path_prefix.trim_end_matches('/').to_string()
    }
}

pub(super) fn default_mcp_path() -> String {
    "/mcp".to_string()
}

pub(super) fn default_mcp_server_name() -> String {
    "open-gateway-mcp".to_string()
}

pub(super) fn default_mcp_server_version() -> String {
    env!("CARGO_PKG_VERSION").to_string()
}

pub(super) fn default_mcp_timeout() -> u64 {
    60
}

pub(super) fn default_mcp_cooldown() -> u64 {
    60
}

pub(super) fn default_mcp_auth_header() -> String {
    "Authorization".to_string()
}

pub(super) fn default_mcp_auth_prefix() -> String {
    "Bearer ".to_string()
}
