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
    /// Request header that selects a combo (default: "x-mcp-combo")
    #[serde(default = "default_mcp_combo_header")]
    pub combo_header: String,
    /// Named tool bundles selected per request via `combo_header`
    #[serde(default, skip_serializing_if = "HashMap::is_empty")]
    pub combos: HashMap<String, McpComboConfig>,
    /// Codemode settings (workflow tools and the ad-hoc runner tool)
    #[serde(default)]
    pub codemode: McpCodemodeConfig,
    /// Saved workflows, each exposed as one MCP tool `<workflow_prefix>__<name>`
    #[serde(default, skip_serializing_if = "HashMap::is_empty")]
    pub workflows: HashMap<String, McpWorkflowConfig>,
    /// Record every `tools/call` in the MCP tool call log (default: true)
    #[serde(default = "default_enabled")]
    pub log_tool_calls: bool,
    /// Number of tool call log rows kept in the database (default: 5000)
    #[serde(default = "default_mcp_log_retention")]
    pub log_retention: u32,
    /// OAuth 2.1 authorization server in front of the MCP endpoint, for clients
    /// that cannot send a static token (Gemini, ChatGPT connectors, ...)
    #[serde(default)]
    pub oauth: McpOAuthConfig,
}

/// `[mcp.oauth]`: OAuth 2.1 authorization server for the MCP endpoint.
///
/// Serves RFC 9728 protected resource metadata, RFC 8414 server metadata,
/// RFC 7591 dynamic client registration, and the authorization code flow
/// with PKCE (S256). The owner approves each client by signing in with the
/// master access token or the master PIN/password.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct McpOAuthConfig {
    #[serde(default)]
    pub enabled: bool,
    /// Public base URL clients reach the gateway at (e.g. `https://og.example.com`).
    /// Unset: derived from `X-Forwarded-Proto` / `X-Forwarded-Host` / `Host`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub issuer: Option<String>,
    /// Let clients register themselves (RFC 7591). Default: true
    #[serde(default = "default_enabled")]
    pub allow_dynamic_registration: bool,
    /// Redirect URI prefixes allowed for dynamically registered clients
    /// (empty = any https or loopback URI)
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub redirect_uri_allowlist: Vec<String>,
    /// Access token lifetime in seconds. Default: 3600
    #[serde(default = "default_mcp_oauth_access_ttl")]
    pub access_token_ttl_seconds: u64,
    /// Refresh token lifetime in seconds. Default: 30 days
    #[serde(default = "default_mcp_oauth_refresh_ttl")]
    pub refresh_token_ttl_seconds: u64,
    /// Pre-registered clients, for apps that ask for a client ID and secret
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub clients: Vec<McpOAuthClientConfig>,
}

impl Default for McpOAuthConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            issuer: None,
            allow_dynamic_registration: true,
            redirect_uri_allowlist: Vec::new(),
            access_token_ttl_seconds: default_mcp_oauth_access_ttl(),
            refresh_token_ttl_seconds: default_mcp_oauth_refresh_ttl(),
            clients: Vec::new(),
        }
    }
}

/// A pre-registered OAuth client of the MCP authorization server
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct McpOAuthClientConfig {
    pub client_id: String,
    /// Client secret (literal or `$ENV_VAR`). Unset: public client (PKCE only)
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client_secret: Option<String>,
    /// Name shown on the consent page
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// Exact redirect URIs this client may use
    #[serde(default)]
    pub redirect_uris: Vec<String>,
}

/// Prefix of client IDs issued by dynamic client registration
pub const MCP_OAUTH_DCR_CLIENT_PREFIX: &str = "ogmcp_c_";

/// Whether `uri` may be used as an OAuth redirect URI: https, http on a
/// loopback host, or a private-use scheme of a native app. No fragment.
pub fn valid_oauth_redirect_uri(uri: &str) -> bool {
    let Ok(url) = reqwest::Url::parse(uri) else {
        return false;
    };
    if url.fragment().is_some() || uri.len() > 2048 {
        return false;
    }
    match url.scheme() {
        "https" => url.host_str().is_some(),
        "http" => matches!(url.host_str(), Some("localhost" | "127.0.0.1" | "[::1]")),
        "javascript" | "data" | "file" | "vbscript" | "about" | "blob" | "ftp" | "ws" | "wss" => {
            false
        }
        // Private-use schemes (RFC 8252 §7.1) use a reverse domain name.
        scheme => scheme.contains('.'),
    }
}

fn default_mcp_oauth_access_ttl() -> u64 {
    3600
}

fn default_mcp_oauth_refresh_ttl() -> u64 {
    30 * 24 * 3600
}

/// A named MCP combo: a subset of upstream servers and tools selected per request
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct McpComboConfig {
    /// Optional human-readable description
    #[serde(default)]
    pub description: Option<String>,
    /// Whether this combo can be selected
    #[serde(default = "default_enabled")]
    pub enabled: bool,
    /// Upstream servers included in this combo (empty = every enabled server)
    #[serde(default)]
    pub servers: Vec<String>,
    /// Optional allow-list of namespaced tool names (`gh__create_issue`, trailing `*` wildcard)
    #[serde(default)]
    pub allowed_tools: Vec<String>,
    /// Namespaced tool names turned off in this combo (trailing `*` wildcard)
    #[serde(default)]
    pub disabled_tools: Vec<String>,
    /// Workflows exposed in this combo (empty = every enabled workflow)
    #[serde(default)]
    pub workflows: Vec<String>,
}

impl Default for McpComboConfig {
    fn default() -> Self {
        Self {
            description: None,
            enabled: true,
            servers: Vec::new(),
            allowed_tools: Vec::new(),
            disabled_tools: Vec::new(),
            workflows: Vec::new(),
        }
    }
}

/// When the MCP endpoint replaces the upstream tools with `codemode__search` and
/// `codemode__execute`. Clients choose with the `codemode` query parameter.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum McpCodeMode {
    /// Never
    #[default]
    Off,
    /// Only with `?codemode=search_and_execute`
    OptIn,
    /// Unless `?codemode=off`
    DefaultOn,
    /// Always; the query parameter is ignored
    Enforced,
}

impl McpCodeMode {
    /// Whether code mode is on for a request with this `codemode` query value
    pub fn active(self, param: Option<&str>) -> bool {
        match self {
            Self::Off => false,
            Self::OptIn => param == Some("search_and_execute"),
            Self::DefaultOn => param != Some("off"),
            Self::Enforced => true,
        }
    }
}

/// Codemode: turn repeated MCP call sequences into one tool
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct McpCodemodeConfig {
    /// Expose saved workflows as MCP tools (default: true)
    #[serde(default = "default_enabled")]
    pub enabled: bool,
    /// Prefix for workflow tools: `<workflow_prefix>__<name>` (default: "wf")
    #[serde(default = "default_mcp_workflow_prefix")]
    pub workflow_prefix: String,
    /// Expose the ad-hoc runner tool that takes a list of steps in one call (default: false)
    #[serde(default)]
    pub expose_runner: bool,
    /// Name of the ad-hoc runner tool (default: "codemode__run")
    #[serde(default = "default_mcp_runner_tool")]
    pub runner_tool: String,
    /// Maximum upstream tool calls in one workflow run, `foreach` items included (default: 50)
    #[serde(default = "default_mcp_workflow_max_calls")]
    pub max_calls: u32,
    /// Code mode: agents write JavaScript that calls the tools (default: off)
    #[serde(default)]
    pub mode: McpCodeMode,
    /// Let virtual keys and anonymous callers use code mode. Default: false, only the
    /// master token can. The code runs in a child process of the gateway.
    #[serde(default)]
    pub allow_non_master: bool,
    /// Namespaced tools (`*` matches anything) that stay listed one by one and cannot be
    /// called from code, so the client keeps asking before each call
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub direct_tools: Vec<String>,
    /// Total seconds for one execution, waiting for tools included (default: 60)
    #[serde(default = "default_mcp_codemode_timeout")]
    pub timeout_seconds: u64,
    /// JavaScript run time in milliseconds, waiting for tools excluded (default: 1000)
    #[serde(default = "default_mcp_codemode_cpu_ms")]
    pub cpu_ms: u64,
    /// JavaScript heap limit in MB (default: 32)
    #[serde(default = "default_mcp_codemode_memory_mb")]
    pub memory_mb: usize,
    /// Tool calls in flight at once within one execution (default: 8)
    #[serde(default = "default_mcp_codemode_concurrency")]
    pub max_concurrent_calls: usize,
    /// Longest result returned to the model, in characters (default: 24000)
    #[serde(default = "default_mcp_codemode_output")]
    pub max_output_chars: usize,
}

impl Default for McpCodemodeConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            workflow_prefix: default_mcp_workflow_prefix(),
            expose_runner: false,
            runner_tool: default_mcp_runner_tool(),
            max_calls: default_mcp_workflow_max_calls(),
            mode: McpCodeMode::Off,
            allow_non_master: false,
            direct_tools: Vec::new(),
            timeout_seconds: default_mcp_codemode_timeout(),
            cpu_ms: default_mcp_codemode_cpu_ms(),
            memory_mb: default_mcp_codemode_memory_mb(),
            max_concurrent_calls: default_mcp_codemode_concurrency(),
            max_output_chars: default_mcp_codemode_output(),
        }
    }
}

/// A saved codemode workflow: ordered MCP tool calls exposed as one tool
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct McpWorkflowConfig {
    /// Description shown to MCP clients in `tools/list`
    #[serde(default)]
    pub description: Option<String>,
    /// Whether this workflow is exposed
    #[serde(default = "default_enabled")]
    pub enabled: bool,
    /// JSON Schema of the workflow tool input (default: empty object schema)
    #[serde(default)]
    pub input_schema: Option<serde_json::Value>,
    /// Ordered steps
    #[serde(default)]
    pub steps: Vec<McpWorkflowStep>,
    /// Optional output template; default returns the last step's result
    #[serde(default)]
    pub output: Option<serde_json::Value>,
}

impl Default for McpWorkflowConfig {
    fn default() -> Self {
        Self {
            description: None,
            enabled: true,
            input_schema: None,
            steps: Vec::new(),
            output: None,
        }
    }
}

/// One step of a codemode workflow
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct McpWorkflowStep {
    /// Step id used in templates as `steps.<id>` (default: `step<N>`, 1-based)
    #[serde(default)]
    pub id: Option<String>,
    /// Aggregated (namespaced) tool name, e.g. `gh__search_issues`
    pub tool: String,
    /// Arguments template; strings may use `{{input.x}}`, `{{steps.id.json.y}}`, `{{item}}`
    #[serde(default)]
    pub arguments: Option<serde_json::Value>,
    /// Run only when this template resolves to a truthy value
    #[serde(default, rename = "when", skip_serializing_if = "Option::is_none")]
    pub when: Option<String>,
    /// Run the tool once per item of this template's array (`{{item}}`, `{{index}}`)
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub foreach: Option<String>,
    /// Keep going when this step fails
    #[serde(default)]
    pub continue_on_error: bool,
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
            combo_header: default_mcp_combo_header(),
            combos: HashMap::new(),
            codemode: McpCodemodeConfig::default(),
            workflows: HashMap::new(),
            log_tool_calls: true,
            log_retention: default_mcp_log_retention(),
            oauth: McpOAuthConfig::default(),
        }
    }
}

fn default_mcp_combo_header() -> String {
    "x-mcp-combo".to_string()
}

fn default_mcp_log_retention() -> u32 {
    5000
}

fn default_mcp_workflow_prefix() -> String {
    "wf".to_string()
}

fn default_mcp_runner_tool() -> String {
    "codemode__run".to_string()
}

fn default_mcp_workflow_max_calls() -> u32 {
    50
}

fn default_mcp_codemode_timeout() -> u64 {
    60
}

fn default_mcp_codemode_cpu_ms() -> u64 {
    1000
}

fn default_mcp_codemode_memory_mb() -> usize {
    32
}

fn default_mcp_codemode_concurrency() -> usize {
    8
}

fn default_mcp_codemode_output() -> usize {
    24_000
}

impl McpGatewayConfig {
    /// Mount path without a trailing slash (e.g., "/mcp")
    pub fn base_path(&self) -> String {
        self.path.trim_end_matches('/').to_string()
    }

    /// Lower-cased combo header name
    pub fn combo_header_name(&self) -> String {
        let h = self.combo_header.trim().to_ascii_lowercase();
        if h.is_empty() {
            default_mcp_combo_header()
        } else {
            h
        }
    }

    /// Validate `[mcp.oauth]`
    pub fn validate_oauth(&self) -> anyhow::Result<()> {
        let oauth = &self.oauth;
        if !oauth.enabled {
            return Ok(());
        }
        if let Some(issuer) = oauth.issuer.as_deref() {
            let url = reqwest::Url::parse(issuer)
                .map_err(|e| anyhow::anyhow!("mcp.oauth.issuer '{issuer}' is not a URL: {e}"))?;
            if !matches!(url.scheme(), "https" | "http")
                || url.host_str().is_none()
                || url.query().is_some()
                || url.fragment().is_some()
                || !url.path().trim_end_matches('/').is_empty()
            {
                anyhow::bail!(
                    "mcp.oauth.issuer must be an http(s) origin without path, query or fragment, got '{issuer}'"
                );
            }
        }
        if oauth.access_token_ttl_seconds < 60
            || oauth.refresh_token_ttl_seconds < oauth.access_token_ttl_seconds
        {
            anyhow::bail!(
                "mcp.oauth: access_token_ttl_seconds must be >= 60 and refresh_token_ttl_seconds >= access_token_ttl_seconds"
            );
        }
        for prefix in &oauth.redirect_uri_allowlist {
            if prefix.trim().is_empty() {
                anyhow::bail!("mcp.oauth.redirect_uri_allowlist entries cannot be empty");
            }
        }
        let mut seen = std::collections::HashSet::new();
        for client in &oauth.clients {
            let id = client.client_id.as_str();
            if id.is_empty()
                || id.len() > 128
                || !id
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.' | '~'))
            {
                anyhow::bail!(
                    "mcp.oauth client_id '{id}' must be 1-128 characters of letters, digits, '-', '_', '.', '~'"
                );
            }
            if id.starts_with(MCP_OAUTH_DCR_CLIENT_PREFIX) {
                anyhow::bail!(
                    "mcp.oauth client_id '{id}' uses the prefix reserved for registered clients"
                );
            }
            if !seen.insert(id) {
                anyhow::bail!("mcp.oauth client_id '{id}' is listed twice");
            }
            if client.redirect_uris.is_empty() {
                anyhow::bail!("mcp.oauth client '{id}' needs at least one redirect_uri");
            }
            for uri in &client.redirect_uris {
                if !valid_oauth_redirect_uri(uri) {
                    anyhow::bail!("mcp.oauth client '{id}' has an invalid redirect_uri '{uri}'");
                }
            }
            if client
                .client_secret
                .as_deref()
                .is_some_and(|s| s.trim().is_empty())
            {
                anyhow::bail!("mcp.oauth client '{id}' has an empty client_secret");
            }
        }
        Ok(())
    }

    /// Validate combo and workflow references
    pub fn validate_combos_and_workflows(&self) -> anyhow::Result<()> {
        let valid_name = |n: &str| {
            !n.is_empty()
                && n.chars()
                    .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
        };
        for (name, combo) in &self.combos {
            if !valid_name(name) {
                anyhow::bail!(
                    "MCP combo name '{}' may only use letters, digits, '_' and '-'",
                    name
                );
            }
            for s in &combo.servers {
                if !self.servers.contains_key(s) {
                    anyhow::bail!("MCP combo '{}' references unknown server '{}'", name, s);
                }
            }
            for w in &combo.workflows {
                if !self.workflows.contains_key(w) {
                    anyhow::bail!("MCP combo '{}' references unknown workflow '{}'", name, w);
                }
            }
        }

        let wf_prefix = self.codemode.workflow_prefix.trim();
        if wf_prefix.is_empty() || wf_prefix.contains("__") {
            anyhow::bail!("MCP codemode workflow_prefix cannot be empty or contain '__'");
        }
        let runner_prefix = self
            .codemode
            .runner_tool
            .split_once("__")
            .map(|(p, _)| p)
            .unwrap_or("");
        let cm = &self.codemode;
        let code_mode = cm.mode != McpCodeMode::Off;
        if code_mode {
            for (field, value, min, max) in [
                ("timeout_seconds", cm.timeout_seconds, 1, 300),
                ("cpu_ms", cm.cpu_ms, 10, 30_000),
                ("memory_mb", cm.memory_mb as u64, 4, 256),
                (
                    "max_concurrent_calls",
                    cm.max_concurrent_calls as u64,
                    1,
                    64,
                ),
                (
                    "max_output_chars",
                    cm.max_output_chars as u64,
                    500,
                    1_000_000,
                ),
            ] {
                if !(min..=max).contains(&value) {
                    anyhow::bail!("mcp.codemode.{field} must be between {min} and {max}");
                }
            }
            if [
                crate::mcp::code_mode::SEARCH_TOOL,
                crate::mcp::code_mode::EXECUTE_TOOL,
            ]
            .contains(&cm.runner_tool.as_str())
            {
                anyhow::bail!("mcp.codemode.runner_tool uses a name reserved for code mode");
            }
        }
        for (s_name, srv) in &self.servers {
            let prefix = srv
                .tool_prefix
                .as_deref()
                .map(str::trim)
                .unwrap_or(s_name.as_str());
            if !self.workflows.is_empty() && prefix == wf_prefix {
                anyhow::bail!(
                    "MCP server '{}' tool prefix '{}' clashes with codemode workflow_prefix",
                    s_name,
                    prefix
                );
            }
            if code_mode && prefix == "codemode" {
                anyhow::bail!("MCP server '{s_name}' tool prefix 'codemode' is reserved");
            }
            if self.codemode.expose_runner && !runner_prefix.is_empty() && prefix == runner_prefix {
                anyhow::bail!(
                    "MCP server '{}' tool prefix '{}' clashes with codemode runner_tool",
                    s_name,
                    prefix
                );
            }
        }

        for (name, wf) in &self.workflows {
            if !valid_name(name) {
                anyhow::bail!(
                    "MCP workflow name '{}' may only use letters, digits, '_' and '-'",
                    name
                );
            }
            if wf.steps.is_empty() {
                anyhow::bail!("MCP workflow '{}' needs at least one step", name);
            }
            let mut ids = std::collections::HashSet::new();
            for (idx, step) in wf.steps.iter().enumerate() {
                if step.tool.trim().is_empty() {
                    anyhow::bail!("MCP workflow '{}' step {} has no tool", name, idx + 1);
                }
                let id = step
                    .id
                    .clone()
                    .filter(|s| !s.trim().is_empty())
                    .unwrap_or_else(|| format!("step{}", idx + 1));
                if !ids.insert(id.clone()) {
                    anyhow::bail!("MCP workflow '{}' has duplicate step id '{}'", name, id);
                }
            }
        }
        Ok(())
    }
}
