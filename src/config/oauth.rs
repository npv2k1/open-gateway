use super::*;

/// Global OAuth settings (`[oauth]`)
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OAuthGlobalConfig {
    /// External base URL used to construct browser OAuth callback `redirect_uri` (`{public_base_url}{ui.path}/oauth/callback`)
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub public_base_url: Option<String>,
    /// Background proactive refresh check interval in seconds (default: 30)
    #[serde(default = "default_oauth_refresh_interval")]
    pub refresh_interval_seconds: u64,
}

impl Default for OAuthGlobalConfig {
    fn default() -> Self {
        Self {
            public_base_url: None,
            refresh_interval_seconds: default_oauth_refresh_interval(),
        }
    }
}

/// Supported OAuth 2.0 / OAuth 2.1 grant types for `[oauth_pools.<id>]`
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OAuthGrantType {
    #[default]
    AuthorizationCode,
    McpDiscovery,
    ClientCredentials,
    GoogleServiceAccount,
    StaticToken,
}

impl OAuthGrantType {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::AuthorizationCode => "authorization_code",
            Self::McpDiscovery => "mcp_discovery",
            Self::ClientCredentials => "client_credentials",
            Self::GoogleServiceAccount => "google_service_account",
            Self::StaticToken => "static_token",
        }
    }

    pub fn requires_browser(&self) -> bool {
        matches!(self, Self::AuthorizationCode | Self::McpDiscovery)
    }
}

/// Strategy to select among active connections in an OAuth pool
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OAuthPoolStrategy {
    #[default]
    Failover,
    RoundRobin,
    LeastUsed,
}

/// How an OAuth access token is injected into upstream HTTP requests
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OAuthInjectConfig {
    #[serde(default = "default_oauth_inject_header")]
    pub header: String,
    #[serde(default = "default_oauth_inject_prefix")]
    pub prefix: String,
}

impl Default for OAuthInjectConfig {
    fn default() -> Self {
        Self {
            header: default_oauth_inject_header(),
            prefix: default_oauth_inject_prefix(),
        }
    }
}

/// Configuration for a single `[oauth_pools.<id>]` pool.
/// Secrets like access tokens / refresh tokens / private keys live encrypted in SQLite, never here.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OAuthPoolConfig {
    #[serde(default)]
    pub grant: OAuthGrantType,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preset: Option<String>,
    #[serde(default)]
    pub strategy: OAuthPoolStrategy,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client_secret: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub authorize_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub token_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub revoke_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub userinfo_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resource: Option<String>,
    /// Per-pool redirect URI overriding `{oauth.public_base_url}{ui.path}/oauth/callback`.
    /// Needed for installed-app clients (e.g. Google desktop/CLI clients) that only accept
    /// loopback redirects: the user pastes the redirected URL back into the UI to finish.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub redirect_uri: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub scopes: Vec<String>,
    #[serde(default)]
    pub inject: OAuthInjectConfig,
    #[serde(default, skip_serializing_if = "HashMap::is_empty")]
    pub extra_headers: HashMap<String, String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(default = "default_enabled")]
    pub enabled: bool,
}

impl Default for OAuthPoolConfig {
    fn default() -> Self {
        Self {
            grant: OAuthGrantType::default(),
            preset: None,
            strategy: OAuthPoolStrategy::default(),
            client_id: None,
            client_secret: None,
            authorize_url: None,
            token_url: None,
            revoke_url: None,
            userinfo_url: None,
            resource: None,
            redirect_uri: None,
            scopes: Vec::new(),
            inject: OAuthInjectConfig::default(),
            extra_headers: HashMap::new(),
            description: None,
            enabled: true,
        }
    }
}
