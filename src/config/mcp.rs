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
}

impl Default for McpCodemodeConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            workflow_prefix: default_mcp_workflow_prefix(),
            expose_runner: false,
            runner_tool: default_mcp_runner_tool(),
            max_calls: default_mcp_workflow_max_calls(),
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
