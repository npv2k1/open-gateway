//! Built-in OAuth 2.0 / OAuth 2.1 / MCP Discovery presets and endpoint resolution.

use crate::config::{OAuthGrantType, OAuthPoolConfig};
use crate::llm::resolve_env_value;
use serde::Serialize;

#[derive(Debug, Clone, Serialize)]
pub struct OAuthPresetInfo {
    pub id: &'static str,
    pub label: &'static str,
    pub grant: OAuthGrantType,
    pub description: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub authorize_url: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub token_url: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub revoke_url: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub userinfo_url: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub resource: Option<&'static str>,
    pub default_scopes: &'static [&'static str],
    #[serde(skip_serializing_if = "Option::is_none")]
    pub redirect_hint: Option<&'static str>,
}

pub fn builtin_oauth_presets() -> Vec<OAuthPresetInfo> {
    vec![
        OAuthPresetInfo {
            id: "google",
            label: "Google (OAuth User + PKCE)",
            grant: OAuthGrantType::AuthorizationCode,
            description:
                "Google OAuth 2.0 with offline refresh tokens for Google APIs and Workspace.",
            authorize_url: Some(
                "https://accounts.google.com/o/oauth2/v2/auth?access_type=offline&prompt=consent",
            ),
            token_url: Some("https://oauth2.googleapis.com/token"),
            revoke_url: Some("https://oauth2.googleapis.com/revoke"),
            userinfo_url: Some("https://openidconnect.googleapis.com/v1/userinfo"),
            resource: None,
            default_scopes: &["openid", "email", "profile"],
            redirect_hint: Some("Google requires HTTPS redirect URIs (except http://localhost)."),
        },
        OAuthPresetInfo {
            id: "google_service_account",
            label: "Google Service Account (STT v2 / Vertex)",
            grant: OAuthGrantType::GoogleServiceAccount,
            description: "Signs RS256 JWT assertions with a Google Cloud service account JSON key.",
            authorize_url: None,
            token_url: Some("https://oauth2.googleapis.com/token"),
            revoke_url: None,
            userinfo_url: None,
            resource: None,
            default_scopes: &["https://www.googleapis.com/auth/cloud-platform"],
            redirect_hint: None,
        },
        OAuthPresetInfo {
            id: "github",
            label: "GitHub OAuth",
            grant: OAuthGrantType::AuthorizationCode,
            description: "GitHub OAuth App / GitHub App user authorization.",
            authorize_url: Some("https://github.com/login/oauth/authorize"),
            token_url: Some("https://github.com/login/oauth/access_token"),
            revoke_url: None,
            userinfo_url: Some("https://api.github.com/user"),
            resource: None,
            default_scopes: &["read:user", "user:email"],
            redirect_hint: Some("GitHub typically requires HTTPS or localhost callback URLs."),
        },
        OAuthPresetInfo {
            id: "microsoft",
            label: "Microsoft Entra ID",
            grant: OAuthGrantType::AuthorizationCode,
            description: "Microsoft identity platform v2.0 (Entra ID / Microsoft Graph).",
            authorize_url: Some("https://login.microsoftonline.com/common/oauth2/v2.0/authorize"),
            token_url: Some("https://login.microsoftonline.com/common/oauth2/v2.0/token"),
            revoke_url: None,
            userinfo_url: Some("https://graph.microsoft.com/oidc/userinfo"),
            resource: None,
            default_scopes: &["openid", "profile", "email", "offline_access"],
            redirect_hint: Some("Entra ID requires HTTPS or http://localhost redirect URIs."),
        },
        OAuthPresetInfo {
            id: "notion_mcp",
            label: "Notion MCP (Discovery + DCR)",
            grant: OAuthGrantType::McpDiscovery,
            description:
                "Remote Notion MCP server using MCP OAuth 2.1 discovery & dynamic registration.",
            authorize_url: None,
            token_url: None,
            revoke_url: None,
            userinfo_url: None,
            resource: Some("https://mcp.notion.com/mcp"),
            default_scopes: &[],
            redirect_hint: Some("Requires oauth.public_base_url reachable by your browser."),
        },
        OAuthPresetInfo {
            id: "linear_mcp",
            label: "Linear MCP (Discovery + DCR)",
            grant: OAuthGrantType::McpDiscovery,
            description:
                "Remote Linear MCP server using MCP OAuth 2.1 discovery & dynamic registration.",
            authorize_url: None,
            token_url: None,
            revoke_url: None,
            userinfo_url: None,
            resource: Some("https://mcp.linear.app/mcp"),
            default_scopes: &[],
            redirect_hint: Some("Requires oauth.public_base_url reachable by your browser."),
        },
        OAuthPresetInfo {
            id: "atlassian_mcp",
            label: "Atlassian MCP (Discovery + DCR)",
            grant: OAuthGrantType::McpDiscovery,
            description:
                "Remote Atlassian MCP server using MCP OAuth 2.1 discovery & dynamic registration.",
            authorize_url: None,
            token_url: None,
            revoke_url: None,
            userinfo_url: None,
            resource: Some("https://mcp.atlassian.com/v1/sse"),
            default_scopes: &[],
            redirect_hint: Some("Requires oauth.public_base_url reachable by your browser."),
        },
        OAuthPresetInfo {
            id: "slack",
            label: "Slack OAuth v2",
            grant: OAuthGrantType::AuthorizationCode,
            description: "Slack OAuth v2 authorization code flow.",
            authorize_url: Some("https://slack.com/oauth/v2/authorize"),
            token_url: Some("https://slack.com/api/oauth.v2.access"),
            revoke_url: Some("https://slack.com/api/auth.revoke"),
            userinfo_url: Some("https://slack.com/api/openid.connect.userInfo"),
            resource: None,
            default_scopes: &["openid", "email", "profile"],
            redirect_hint: Some("Slack requires HTTPS redirect URLs (except localhost testing)."),
        },
        OAuthPresetInfo {
            id: "generic_oauth2",
            label: "Generic OAuth 2.0",
            grant: OAuthGrantType::AuthorizationCode,
            description: "Custom OAuth 2.0 provider using authorize/token/revoke URLs.",
            authorize_url: None,
            token_url: None,
            revoke_url: None,
            userinfo_url: None,
            resource: None,
            default_scopes: &[],
            redirect_hint: None,
        },
        OAuthPresetInfo {
            id: "generic_mcp",
            label: "Generic MCP (OAuth 2.1 Discovery)",
            grant: OAuthGrantType::McpDiscovery,
            description: "Any remote MCP server supporting RFC 9728 / RFC 8414 / RFC 7591.",
            authorize_url: None,
            token_url: None,
            revoke_url: None,
            userinfo_url: None,
            resource: None,
            default_scopes: &[],
            redirect_hint: None,
        },
    ]
}

pub fn find_preset(id: &str) -> Option<OAuthPresetInfo> {
    builtin_oauth_presets().into_iter().find(|p| p.id == id)
}

#[derive(Debug, Clone)]
pub struct EffectivePoolConfig {
    pub client_id: Option<String>,
    pub client_secret: Option<String>,
    pub authorize_url: Option<String>,
    pub token_url: Option<String>,
    pub revoke_url: Option<String>,
    pub userinfo_url: Option<String>,
    pub resource: Option<String>,
    pub scopes: Vec<String>,
}

fn non_empty(opt: &Option<String>) -> Option<String> {
    opt.as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

pub fn resolve_effective_pool(pool: &OAuthPoolConfig) -> EffectivePoolConfig {
    let preset = pool.preset.as_deref().and_then(find_preset);
    let scopes = if !pool.scopes.is_empty() {
        pool.scopes.clone()
    } else if let Some(ref p) = preset {
        p.default_scopes.iter().map(|s| (*s).to_string()).collect()
    } else {
        Vec::new()
    };

    EffectivePoolConfig {
        client_id: pool.client_id.as_deref().and_then(resolve_env_value),
        client_secret: pool.client_secret.as_deref().and_then(resolve_env_value),
        authorize_url: non_empty(&pool.authorize_url).or_else(|| {
            preset
                .as_ref()
                .and_then(|p| p.authorize_url.map(str::to_string))
        }),
        token_url: non_empty(&pool.token_url).or_else(|| {
            preset
                .as_ref()
                .and_then(|p| p.token_url.map(str::to_string))
        }),
        revoke_url: non_empty(&pool.revoke_url).or_else(|| {
            preset
                .as_ref()
                .and_then(|p| p.revoke_url.map(str::to_string))
        }),
        userinfo_url: non_empty(&pool.userinfo_url).or_else(|| {
            preset
                .as_ref()
                .and_then(|p| p.userinfo_url.map(str::to_string))
        }),
        resource: non_empty(&pool.resource)
            .or_else(|| preset.as_ref().and_then(|p| p.resource.map(str::to_string))),
        scopes,
    }
}
