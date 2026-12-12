use super::*;

/// Canonical task type exposed by the Task Gateway
#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum TaskType {
    TextToAudio,
    AudioToText,
    TextToImage,
    ImageToText,
    Embedding,
    Rerank,
    JevDecision,
    #[default]
    Custom,
}

/// Provider-specific adapter for a task target
#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum TaskAdapter {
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
    DecisionRerank,
    JevSystemone,
    #[default]
    Template,
}

/// Output representation preference for task targets
#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum TaskOutputMode {
    #[default]
    Auto,
    Json,
    BinaryBase64,
    BinaryRaw,
}

/// Single upstream provider target & parameter mapping inside a Task Pipeline
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TaskTargetConfig {
    /// Optional provider reference in `[llm.providers.<name>]`
    #[serde(default)]
    pub provider: Option<String>,
    /// Standalone base/full URL if `provider` is omitted
    #[serde(default)]
    pub url: Option<String>,
    /// Optional single API key for standalone target
    #[serde(default)]
    pub api_key: Option<String>,
    /// Optional inline multi-key list for standalone target
    #[serde(default)]
    pub api_keys: Vec<ProviderApiKeyConfig>,
    /// Key load-balancing strategy for standalone `api_keys`
    #[serde(default)]
    pub key_strategy: ApiKeyStrategy,
    /// Optional API key pool name for standalone target
    #[serde(default)]
    pub api_key_pool: Option<String>,
    /// Optional OAuth pool name for standalone target
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub oauth_pool: Option<String>,
    /// Optional auth header override (defaults to Authorization)
    #[serde(default)]
    pub auth_header: Option<String>,
    /// Optional auth prefix override (defaults to `Bearer `)
    #[serde(default)]
    pub auth_prefix: Option<String>,
    /// Upstream protocol adapter
    #[serde(default)]
    pub adapter: TaskAdapter,
    /// Upstream model identifier
    #[serde(default)]
    pub model: String,
    /// Tier priority (1 = primary)
    #[serde(default = "default_priority")]
    pub priority: u32,
    /// Relative weight for weighted routing
    #[serde(default = "default_weight")]
    pub weight: u32,
    /// Optional HTTP method override (for `template` adapter; defaults to POST)
    #[serde(default)]
    pub method: Option<String>,
    /// Optional endpoint path appended to base URL (supports `{{...}}` placeholders)
    #[serde(default)]
    pub endpoint_path: Option<String>,
    /// Extra static HTTP headers sent to upstream
    #[serde(default)]
    pub headers: HashMap<String, String>,
    /// Default/static upstream parameter overrides injected by adapter or `{{param.*}}`
    #[serde(default)]
    pub static_params: HashMap<String, serde_json::Value>,
    /// Per-field value translation map (e.g., `voice`: `{ "narrator": "alloy" }`)
    #[serde(default)]
    pub param_value_map: HashMap<String, HashMap<String, String>>,
    /// Declarative JSON request template (`adapter = "template"`)
    #[serde(default)]
    pub request_template: Option<serde_json::Value>,
    /// Output mapping: `canonical_field -> "dot.path"` (`adapter = "template"`)
    #[serde(default)]
    pub response_map: HashMap<String, String>,
    /// Output serialization mode
    #[serde(default)]
    pub output_mode: TaskOutputMode,
    /// Per-target timeout override in seconds
    #[serde(default)]
    pub timeout_seconds: Option<u64>,
    /// Whether this target is enabled
    #[serde(default = "default_enabled")]
    pub enabled: bool,
}

/// Configured canonical AI Task Pipeline
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TaskPipelineConfig {
    /// Public task ID mounted at `/v1/tasks/{id}`
    pub id: String,
    /// Canonical task category
    #[serde(default)]
    pub task_type: TaskType,
    /// Optional human description
    #[serde(default)]
    pub description: Option<String>,
    /// Target selection strategy across `targets`
    #[serde(default)]
    pub strategy: LlmRoutingStrategy,
    /// Optional canonical JSON schema describing expected input fields
    #[serde(default)]
    pub input_schema: Option<serde_json::Value>,
    /// Optional canonical JSON schema describing normalized output fields
    #[serde(default)]
    pub output_schema: Option<serde_json::Value>,
    /// Upstream targets & parameter mappings
    #[serde(default)]
    pub targets: Vec<TaskTargetConfig>,
    /// Per-task failure cooldown override in seconds
    #[serde(default)]
    pub cooldown_seconds: Option<u64>,
    /// Max retries across targets
    #[serde(default)]
    pub max_retries: Option<u32>,
    /// Whether this task is enabled
    #[serde(default = "default_enabled")]
    pub enabled: bool,
}

pub(super) fn default_tasks_path_prefix() -> String {
    "/v1/tasks".to_string()
}

/// Task-based Unified AI Gateway configuration
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TaskGatewayConfig {
    /// Whether unified task endpoints are enabled
    #[serde(default)]
    pub enabled: bool,
    /// Mount prefix (default: "/v1/tasks")
    #[serde(default = "default_tasks_path_prefix")]
    pub path_prefix: String,
    /// Default upstream timeout in seconds
    #[serde(default = "default_llm_timeout")]
    pub default_timeout_seconds: u64,
    /// Default cooldown seconds for failing task targets
    #[serde(default = "default_llm_cooldown")]
    pub default_cooldown_seconds: u64,
    /// Default max fallback retries per task call
    #[serde(default = "default_llm_max_retries")]
    pub default_max_retries: u32,
    /// Configured task pipelines
    #[serde(default)]
    pub pipelines: Vec<TaskPipelineConfig>,
}

impl Default for TaskGatewayConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            path_prefix: default_tasks_path_prefix(),
            default_timeout_seconds: default_llm_timeout(),
            default_cooldown_seconds: default_llm_cooldown(),
            default_max_retries: default_llm_max_retries(),
            pipelines: Vec::new(),
        }
    }
}

impl TaskGatewayConfig {
    /// Mount prefix without a trailing slash (e.g., "/v1/tasks")
    pub fn base_path(&self) -> String {
        self.path_prefix.trim_end_matches('/').to_string()
    }
}

pub(super) fn default_model_list_ttl_hours() -> u64 {
    24
}

pub(super) fn default_capture_retention_days() -> u32 {
    7
}

pub(super) fn default_capture_max_storage_mb() -> u64 {
    1024
}

pub(super) fn default_capture_max_body_kb() -> usize {
    256
}

pub(super) fn default_capture_queue_size() -> usize {
    1000
}

pub(super) fn default_capture_sample_rate() -> f64 {
    1.0
}

pub(super) fn default_capture_redact_headers() -> Vec<String> {
    vec![
        "authorization".to_string(),
        "x-api-key".to_string(),
        "api-key".to_string(),
        "x-goog-api-key".to_string(),
        "cookie".to_string(),
    ]
}

pub(super) fn default_capture_redact_patterns() -> Vec<String> {
    vec!["email".to_string(), "phone".to_string(), "card".to_string()]
}
