use super::*;

/// Upstream MCP server configuration for the MCP Gateway module
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct McpServerConfig {
    /// Upstream MCP JSON-RPC HTTP/SSE endpoint URL
    pub url: String,
    /// Auth header name injected for this server (default: "Authorization")
    #[serde(default = "default_mcp_auth_header")]
    pub auth_header: String,
    /// Prefix prepended to the resolved key (default: "Bearer ")
    #[serde(default = "default_mcp_auth_prefix")]
    pub auth_prefix: String,
    /// Single API key (literal or `$ENV_VAR`)
    #[serde(default)]
    pub api_key: Option<String>,
    /// Inline multi-key list for load balancing & failover
    #[serde(default)]
    pub api_keys: Vec<ProviderApiKeyConfig>,
    /// Selection strategy across `api_keys`
    #[serde(default)]
    pub key_strategy: ApiKeyStrategy,
    /// Reference to `[api_key_pools.<name>]`
    #[serde(default)]
    pub api_key_pool: Option<String>,
    /// Reference to `[oauth_pools.<name>]` (mutually exclusive with API keys / key pool)
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub oauth_pool: Option<String>,
    /// Additional static HTTP headers forwarded upstream
    #[serde(default)]
    pub headers: HashMap<String, String>,
    /// Optional tool prefix when aggregating (defaults to server key; `""` means no prefix)
    #[serde(default)]
    pub tool_prefix: Option<String>,
    /// Optional allow-list of upstream tool names (supports trailing `*` wildcard)
    #[serde(default)]
    pub allowed_tools: Vec<String>,
    /// Optional deny-list of upstream tool names (supports trailing `*` wildcard)
    #[serde(default)]
    pub denied_tools: Vec<String>,
    /// Optional per-server request timeout override in seconds
    #[serde(default)]
    pub timeout_seconds: Option<u64>,
    /// Optional human-readable description
    #[serde(default)]
    pub description: Option<String>,
    /// Whether this MCP server is enabled
    #[serde(default = "default_enabled")]
    pub enabled: bool,
}

/// Unified MCP Gateway module configuration
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct McpGatewayConfig {
    /// Whether the unified MCP gateway endpoint is enabled
    #[serde(default)]
    pub enabled: bool,
    /// Endpoint path (default: "/mcp")
    #[serde(default = "default_mcp_path")]
    pub path: String,
    /// Server name returned in MCP `initialize` response
    #[serde(default = "default_mcp_server_name")]
    pub server_name: String,
    /// Server version returned in MCP `initialize` response
    #[serde(default = "default_mcp_server_version")]
    pub server_version: String,
    /// Default upstream timeout in seconds
    #[serde(default = "default_mcp_timeout")]
    pub default_timeout_seconds: u64,
    /// Default cooldown seconds for failing MCP keys
    #[serde(default = "default_mcp_cooldown")]
    pub default_cooldown_seconds: u64,
    /// Configured upstream MCP servers keyed by server name
    #[serde(default)]
    pub servers: HashMap<String, McpServerConfig>,
}

impl Default for McpGatewayConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            path: default_mcp_path(),
            server_name: default_mcp_server_name(),
            server_version: default_mcp_server_version(),
            default_timeout_seconds: default_mcp_timeout(),
            default_cooldown_seconds: default_mcp_cooldown(),
            servers: HashMap::new(),
        }
    }
}

impl McpGatewayConfig {
    /// Mount path without a trailing slash (e.g., "/mcp")
    pub fn base_path(&self) -> String {
        self.path.trim_end_matches('/').to_string()
    }
}
