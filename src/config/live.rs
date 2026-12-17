use super::*;

pub(super) fn default_live_max_sessions() -> u32 {
    64
}

pub(super) fn default_live_max_sessions_per_key() -> u32 {
    16
}

pub(super) fn default_live_setup_timeout_seconds() -> u64 {
    10
}

pub(super) fn default_live_idle_timeout_seconds() -> u64 {
    300
}

pub(super) fn default_live_max_frame_bytes() -> usize {
    4 * 1024 * 1024
}

pub(super) fn default_live_queue_capacity() -> usize {
    128
}

/// Global settings for `live` WebSocket gateway groups (`[live]`).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LiveGatewayConfig {
    #[serde(default = "default_live_max_sessions")]
    pub max_sessions: u32,
    #[serde(default = "default_live_max_sessions_per_key")]
    pub max_sessions_per_key: u32,
    #[serde(default = "default_live_setup_timeout_seconds")]
    pub setup_timeout_seconds: u64,
    #[serde(default = "default_live_idle_timeout_seconds")]
    pub idle_timeout_seconds: u64,
    #[serde(default = "default_live_max_frame_bytes")]
    pub max_frame_bytes: usize,
    #[serde(default = "default_live_queue_capacity")]
    pub queue_capacity: usize,
}

impl Default for LiveGatewayConfig {
    fn default() -> Self {
        Self {
            max_sessions: default_live_max_sessions(),
            max_sessions_per_key: default_live_max_sessions_per_key(),
            setup_timeout_seconds: default_live_setup_timeout_seconds(),
            idle_timeout_seconds: default_live_idle_timeout_seconds(),
            max_frame_bytes: default_live_max_frame_bytes(),
            queue_capacity: default_live_queue_capacity(),
        }
    }
}

/// Retention of gateway-managed Responses conversations.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct ResponsesConfig {
    pub retention_days: u32,
}

impl Default for ResponsesConfig {
    fn default() -> Self {
        Self { retention_days: 30 }
    }
}
