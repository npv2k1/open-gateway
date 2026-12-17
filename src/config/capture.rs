use super::*;

/// Rule matching which requests to capture when `[capture]` is enabled
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CaptureRuleConfig {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gateway: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub combo: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub virtual_key: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status: Option<String>,
    #[serde(default = "default_capture_sample_rate")]
    pub sample_rate: f64,
    #[serde(default)]
    pub only_errors: bool,
    #[serde(default)]
    pub include_stream_chunks: bool,
    #[serde(default)]
    pub include_binary: bool,
}

impl Default for CaptureRuleConfig {
    fn default() -> Self {
        Self {
            gateway: None,
            combo: None,
            virtual_key: None,
            status: None,
            sample_rate: 1.0,
            only_errors: false,
            include_stream_chunks: false,
            include_binary: false,
        }
    }
}

/// Opt-in full request/response & upstream attempt capture settings (`[capture]`)
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CaptureConfig {
    #[serde(default)]
    pub enabled: bool,
    #[serde(default)]
    pub include_stream_chunks: bool,
    #[serde(default)]
    pub include_binary: bool,
    #[serde(default)]
    pub only_errors: bool,
    #[serde(default = "default_capture_retention_days")]
    pub retention_days: u32,
    #[serde(default = "default_capture_max_storage_mb")]
    pub max_storage_mb: u64,
    #[serde(default = "default_capture_max_body_kb")]
    pub max_body_kb: usize,
    #[serde(default = "default_capture_queue_size")]
    pub queue_size: usize,
    #[serde(default = "default_capture_redact_headers")]
    pub redact_headers: Vec<String>,
    #[serde(default)]
    pub redact_json_paths: Vec<String>,
    #[serde(default = "default_capture_redact_patterns")]
    pub redact_patterns: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub rules: Vec<CaptureRuleConfig>,
}

impl Default for CaptureConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            include_stream_chunks: false,
            include_binary: false,
            only_errors: false,
            retention_days: default_capture_retention_days(),
            max_storage_mb: default_capture_max_storage_mb(),
            max_body_kb: default_capture_max_body_kb(),
            queue_size: default_capture_queue_size(),
            redact_headers: default_capture_redact_headers(),
            redact_json_paths: Vec::new(),
            redact_patterns: default_capture_redact_patterns(),
            rules: Vec::new(),
        }
    }
}

pub(super) fn default_oauth_refresh_interval() -> u64 {
    30
}

pub(super) fn default_oauth_inject_header() -> String {
    "Authorization".to_string()
}

pub(super) fn default_oauth_inject_prefix() -> String {
    "Bearer ".to_string()
}
