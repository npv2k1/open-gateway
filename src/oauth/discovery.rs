//! MCP OAuth 2.1 Discovery & Dynamic Client Registration (RFC 9728, RFC 8414, RFC 7591, RFC 8707).

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct McpOAuthProbeResult {
    pub requires_oauth: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status_code: Option<u16>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resource: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resource_metadata_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub authorization_server: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub authorization_endpoint: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub token_endpoint: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub registration_endpoint: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub revocation_endpoint: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub userinfo_endpoint: Option<String>,
    #[serde(default)]
    pub scopes_supported: Vec<String>,
    #[serde(default)]
    pub suggested_scopes: Vec<String>,
    pub supports_pkce_s256: bool,
    pub supports_dcr: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
struct ProtectedResourceMetadata {
    resource: Option<String>,
    #[serde(default)]
    authorization_servers: Vec<String>,
    #[serde(default)]
    scopes_supported: Vec<String>,
}

#[derive(Debug, Clone, Deserialize)]
struct AuthorizationServerMetadata {
    #[allow(dead_code)]
    issuer: Option<String>,
    authorization_endpoint: Option<String>,
    token_endpoint: Option<String>,
    registration_endpoint: Option<String>,
    revocation_endpoint: Option<String>,
    userinfo_endpoint: Option<String>,
    #[serde(default)]
    scopes_supported: Vec<String>,
    #[serde(default)]
    code_challenge_methods_supported: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DynamicClientRegistration {
    pub client_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client_secret: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub registration_access_token: Option<String>,
}

/// Parse `WWW-Authenticate: Bearer resource_metadata="...", scope="..."` headers (RFC 9728 Section 5.1).
pub fn parse_www_authenticate_bearer(header_val: &str) -> (bool, Option<String>, Vec<String>) {
    let trimmed = header_val.trim();
    let lower = trimmed.to_ascii_lowercase();
    let Some(idx) = lower.find("bearer") else {
        return (false, None, Vec::new());
    };
    let rest = trimmed[idx + "bearer".len()..].trim();
    let mut resource_metadata = None;
    let mut scopes = Vec::new();

    for param in split_auth_params(rest) {
        let Some((k, v)) = param.split_once('=') else {
            continue;
        };
        let key = k.trim().to_ascii_lowercase();
        let val = v.trim().trim_matches('"').trim_matches('\'').trim();
        if val.is_empty() {
            continue;
        }
        if key == "resource_metadata" {
            resource_metadata = Some(val.to_string());
        } else if key == "scope" {
            scopes = val
                .split_whitespace()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
                .collect();
        }
    }

    (true, resource_metadata, scopes)
}

fn split_auth_params(input: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut in_quotes = false;
    let mut prev_escape = false;
    for ch in input.chars() {
        if prev_escape {
            cur.push(ch);
            prev_escape = false;
            continue;
        }
        if ch == '\\' && in_quotes {
            prev_escape = true;
            cur.push(ch);
            continue;
        }
        if ch == '"' {
            in_quotes = !in_quotes;
            cur.push(ch);
            continue;
        }
        if ch == ',' && !in_quotes {
            let item = cur.trim().to_string();
            if !item.is_empty() {
                out.push(item);
            }
            cur.clear();
            continue;
        }
        cur.push(ch);
    }
    let tail = cur.trim().to_string();
    if !tail.is_empty() {
        out.push(tail);
    }
    out
}

fn origin_string(url: &reqwest::Url) -> Option<String> {
    let scheme = url.scheme();
    let host = url.host_str()?;
    Some(match url.port() {
        Some(p) => format!("{}://{}:{}", scheme, host, p),
        None => format!("{}://{}", scheme, host),
    })
}

pub fn protected_resource_well_known_candidates(mcp_url: &str) -> Vec<String> {
    let Ok(u) = reqwest::Url::parse(mcp_url.trim()) else {
        return Vec::new();
    };
    let Some(origin) = origin_string(&u) else {
        return Vec::new();
    };
    let path = u.path().trim_end_matches('/');
    let mut out = Vec::new();
    if !path.is_empty() && path != "/" {
        out.push(format!(
            "{}/.well-known/oauth-protected-resource{}",
            origin, path
        ));
    }
    out.push(format!("{}/.well-known/oauth-protected-resource", origin));
    out
}

pub fn auth_server_metadata_candidates(issuer: &str) -> Vec<String> {
    let trimmed = issuer.trim().trim_end_matches('/');
    let Ok(u) = reqwest::Url::parse(trimmed) else {
        return Vec::new();
    };
    let Some(origin) = origin_string(&u) else {
        return Vec::new();
    };
    let path = u.path().trim_end_matches('/');
    let mut out = Vec::new();
    if !path.is_empty() && path != "/" {
        out.push(format!(
            "{}/.well-known/oauth-authorization-server{}",
            origin, path
        ));
        out.push(format!(
            "{}/.well-known/openid-configuration{}",
            origin, path
        ));
        out.push(format!("{}/.well-known/openid-configuration", trimmed));
    }
    out.push(format!("{}/.well-known/oauth-authorization-server", origin));
    out.push(format!("{}/.well-known/openid-configuration", origin));
    out
}

/// Probe a remote MCP server for OAuth 2.1 metadata (RFC 9728 -> RFC 8414 -> RFC 7591 check).
pub async fn probe_mcp_oauth(client: &reqwest::Client, mcp_url: &str) -> McpOAuthProbeResult {
    let url = mcp_url.trim();
    let mut out = McpOAuthProbeResult::default();
    if !url.starts_with("http://") && !url.starts_with("https://") {
        out.error = Some("MCP URL must start with http:// or https://".to_string());
        return out;
    }

    let init_payload = json!({
        "jsonrpc": "2.0",
        "id": "og-oauth-probe",
        "method": "initialize",
        "params": {
            "protocolVersion": "2025-03-26",
            "capabilities": {},
            "clientInfo": { "name": "open-gateway", "version": "0.1.0" }
        }
    });

    let probe_resp = match client
        .post(url)
        .header("Accept", "application/json, text/event-stream")
        .json(&init_payload)
        .send()
        .await
    {
        Ok(r) if r.status() == reqwest::StatusCode::METHOD_NOT_ALLOWED => {
            client.get(url).send().await.ok()
        }
        Ok(r) => Some(r),
        Err(_) => client.get(url).send().await.ok(),
    };

    let mut header_resource_meta: Option<String> = None;
    let mut suggested_scopes: Vec<String> = Vec::new();
    let mut saw_bearer = false;

    if let Some(resp) = probe_resp {
        let sc = resp.status().as_u16();
        out.status_code = Some(sc);
        for val in resp.headers().get_all("www-authenticate") {
            if let Ok(s) = val.to_str() {
                let (is_bearer, rm, scps) = parse_www_authenticate_bearer(s);
                if is_bearer {
                    saw_bearer = true;
                }
                if header_resource_meta.is_none() {
                    header_resource_meta = rm;
                }
                if suggested_scopes.is_empty() && !scps.is_empty() {
                    suggested_scopes = scps;
                }
            }
        }
        if sc == 401 || sc == 403 || saw_bearer || header_resource_meta.is_some() {
            out.requires_oauth = true;
        }
    }

    let mut prm_candidates = Vec::new();
    if let Some(ref explicit) = header_resource_meta {
        prm_candidates.push(explicit.clone());
    }
    for cand in protected_resource_well_known_candidates(url) {
        if !prm_candidates.contains(&cand) {
            prm_candidates.push(cand);
        }
    }

    let mut prm: Option<(String, ProtectedResourceMetadata)> = None;
    for cand in prm_candidates {
        if let Ok(resp) = client
            .get(&cand)
            .header("Accept", "application/json")
            .send()
            .await
        {
            if resp.status().is_success() {
                if let Ok(meta) = resp.json::<ProtectedResourceMetadata>().await {
                    prm = Some((cand, meta));
                    break;
                }
            }
        }
    }

    let mut auth_server_candidates = Vec::new();
    if let Some((meta_url, meta)) = prm {
        out.requires_oauth = true;
        out.resource_metadata_url = Some(meta_url);
        out.resource = meta.resource.or_else(|| Some(url.to_string()));
        if !meta.scopes_supported.is_empty() {
            out.scopes_supported = meta.scopes_supported;
        }
        for srv in meta.authorization_servers {
            if !auth_server_candidates.contains(&srv) {
                auth_server_candidates.push(srv);
            }
        }
    } else if out.requires_oauth {
        out.resource = Some(url.to_string());
    }

    if auth_server_candidates.is_empty() && out.requires_oauth {
        if let Ok(u) = reqwest::Url::parse(url) {
            if let Some(orig) = origin_string(&u) {
                auth_server_candidates.push(orig);
            }
        }
    }

    for issuer in auth_server_candidates {
        for cand in auth_server_metadata_candidates(&issuer) {
            if let Ok(resp) = client
                .get(&cand)
                .header("Accept", "application/json")
                .send()
                .await
            {
                if resp.status().is_success() {
                    if let Ok(as_meta) = resp.json::<AuthorizationServerMetadata>().await {
                        out.authorization_server = Some(issuer.clone());
                        out.authorization_endpoint = as_meta.authorization_endpoint;
                        out.token_endpoint = as_meta.token_endpoint;
                        out.registration_endpoint = as_meta.registration_endpoint;
                        out.revocation_endpoint = as_meta.revocation_endpoint;
                        out.userinfo_endpoint = as_meta.userinfo_endpoint;
                        if out.scopes_supported.is_empty() {
                            out.scopes_supported = as_meta.scopes_supported;
                        }
                        out.supports_pkce_s256 =
                            as_meta.code_challenge_methods_supported.is_empty()
                                || as_meta
                                    .code_challenge_methods_supported
                                    .iter()
                                    .any(|m| m.eq_ignore_ascii_case("S256"));
                        out.supports_dcr = out.registration_endpoint.is_some();
                        break;
                    }
                }
            }
        }
        if out.token_endpoint.is_some() {
            break;
        }
    }

    if suggested_scopes.is_empty() && !out.scopes_supported.is_empty() {
        suggested_scopes = out.scopes_supported.clone();
    }
    out.suggested_scopes = suggested_scopes;

    if out.requires_oauth && (out.authorization_endpoint.is_none() || out.token_endpoint.is_none())
    {
        out.error = Some(
            "Server requested OAuth (401) but authorization/token endpoints could not be discovered"
                .to_string(),
        );
    }

    out
}

/// RFC 7591 OAuth 2.0 Dynamic Client Registration.
pub async fn register_dynamic_client(
    client: &reqwest::Client,
    registration_endpoint: &str,
    redirect_uri: &str,
    client_name: &str,
    scopes: &[String],
) -> anyhow::Result<DynamicClientRegistration> {
    let mut body = json!({
        "client_name": client_name,
        "redirect_uris": [redirect_uri],
        "grant_types": ["authorization_code", "refresh_token"],
        "response_types": ["code"]
    });
    if !scopes.is_empty() {
        body["scope"] = Value::String(scopes.join(" "));
    }

    let resp = client
        .post(registration_endpoint)
        .header("Accept", "application/json")
        .json(&body)
        .send()
        .await
        .map_err(|e| anyhow::anyhow!("Dynamic client registration failed: {}", e.without_url()))?;

    let status = resp.status();
    let text = resp.text().await.unwrap_or_default();
    if !status.is_success() {
        let preview: String = text.chars().take(240).collect();
        anyhow::bail!(
            "Dynamic client registration returned HTTP {}: {}",
            status.as_u16(),
            preview
        );
    }
    let reg: DynamicClientRegistration = serde_json::from_str(&text)
        .map_err(|e| anyhow::anyhow!("Invalid RFC 7591 client registration response: {}", e))?;
    if reg.client_id.trim().is_empty() {
        anyhow::bail!("RFC 7591 client registration returned empty client_id");
    }
    Ok(reg)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_www_authenticate_extracts_resource_metadata_and_scope() {
        let hdr = r#"Bearer realm="mcp", resource_metadata="https://mcp.example.com/.well-known/oauth-protected-resource", scope="mcp:read mcp:write""#;
        let (is_bearer, rm, scopes) = parse_www_authenticate_bearer(hdr);
        assert!(is_bearer);
        assert_eq!(
            rm.as_deref(),
            Some("https://mcp.example.com/.well-known/oauth-protected-resource")
        );
        assert_eq!(scopes, vec!["mcp:read", "mcp:write"]);
    }

    #[test]
    fn well_known_candidates_follow_rfc9728_and_rfc8414() {
        assert_eq!(
            protected_resource_well_known_candidates("https://api.example.com:8443/mcp"),
            vec![
                "https://api.example.com:8443/.well-known/oauth-protected-resource/mcp",
                "https://api.example.com:8443/.well-known/oauth-protected-resource",
            ]
        );
        let auth_cands = auth_server_metadata_candidates("https://auth.example.com/tenant1");
        assert_eq!(
            auth_cands[0],
            "https://auth.example.com/.well-known/oauth-authorization-server/tenant1"
        );
        assert!(auth_cands.contains(
            &"https://auth.example.com/.well-known/oauth-authorization-server".to_string()
        ));
    }
}
