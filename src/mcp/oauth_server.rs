//! OAuth 2.1 authorization server in front of the MCP endpoint (`[mcp.oauth]`).
//!
//! Lets MCP clients that only speak standard OAuth (Gemini, ChatGPT and
//! Claude connectors, ...) connect without a static token:
//!
//! - `/.well-known/oauth-protected-resource{mcp path}`: RFC 9728 metadata,
//!   also advertised in the `WWW-Authenticate` header of a 401 from the MCP endpoint
//! - `/.well-known/oauth-authorization-server`: RFC 8414 metadata
//! - `/oauth/register`: RFC 7591 dynamic client registration
//! - `/oauth/authorize`: consent page; the owner signs in with the master
//!   access token or PIN/password and picks what the client may act as
//! - `/oauth/token`: authorization code (PKCE S256 required) and refresh
//!   token grants; refresh tokens rotate, and a reused one revokes its grant
//! - `/oauth/revoke`: RFC 7009
//!
//! Access tokens are accepted only on the MCP endpoint.

use crate::auth::{self, CredentialCheck};
use crate::config::{
    valid_oauth_redirect_uri, GatewayConfig, McpOAuthClientConfig, MCP_OAUTH_DCR_CLIENT_PREFIX,
};
use crate::llm::resolve_env_value;
use crate::llm::types::{openai_error_response, AuthenticatedClient};
use crate::storage::mcp_oauth::{
    hash_secret, McpOAuthClientRow, McpOAuthCode, McpOAuthToken, RefreshLookup,
};
use crate::AppState;
use axum::extract::{Form, Query, State};
use axum::http::{header, HeaderMap, HeaderValue, StatusCode};
use axum::response::{Html, IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use base64::{engine::general_purpose::STANDARD, engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use rand::RngCore;
use serde::Deserialize;
use serde_json::json;
use sha2::{Digest, Sha256};
use std::collections::{HashMap, VecDeque};
use std::sync::{LazyLock, Mutex};
use std::time::{Duration, Instant};

pub const ACCESS_TOKEN_PREFIX: &str = "ogmcp_at_";
const REFRESH_TOKEN_PREFIX: &str = "ogmcp_rt_";
const CODE_PREFIX: &str = "ogmcp_ac_";
const CLIENT_SECRET_PREFIX: &str = "ogmcp_cs_";
const SCOPE: &str = "mcp";
const CODE_TTL_SECONDS: i64 = 300;

const AUTHORIZE_PATH: &str = "/oauth/authorize";
const TOKEN_PATH: &str = "/oauth/token";
const REGISTER_PATH: &str = "/oauth/register";
const REVOKE_PATH: &str = "/oauth/revoke";
const PRM_PATH: &str = "/.well-known/oauth-protected-resource";
const ASM_PATH: &str = "/.well-known/oauth-authorization-server";

fn enabled(config: &GatewayConfig) -> bool {
    config.mcp.enabled && config.mcp.oauth.enabled
}

fn prm_path_for_resource(config: &GatewayConfig) -> String {
    format!("{PRM_PATH}{}", config.mcp.base_path())
}

/// Mount the authorization server routes when `[mcp.oauth]` is enabled.
pub fn add_routes(app: Router<AppState>, config: &GatewayConfig) -> Router<AppState> {
    if !enabled(config) {
        return app;
    }
    tracing::info!("  MCP OAuth authorization server at {AUTHORIZE_PATH}, {TOKEN_PATH}");
    let mut app = app
        .route(PRM_PATH, get(protected_resource_metadata))
        .route(
            &prm_path_for_resource(config),
            get(protected_resource_metadata),
        )
        .route(ASM_PATH, get(authorization_server_metadata))
        .route(AUTHORIZE_PATH, get(authorize_page).post(authorize_submit))
        .route(TOKEN_PATH, post(token))
        .route(REVOKE_PATH, post(revoke));
    if config.mcp.oauth.allow_dynamic_registration {
        app = app.route(REGISTER_PATH, post(register));
    }
    app
}

/// Paths the master access token guard lets through: they authenticate on their own.
pub fn is_oauth_path(config: &GatewayConfig, path: &str) -> bool {
    enabled(config)
        && (path == PRM_PATH
            || path == prm_path_for_resource(config)
            || path == ASM_PATH
            || path == AUTHORIZE_PATH
            || path == TOKEN_PATH
            || path == REVOKE_PATH
            || (path == REGISTER_PATH && config.mcp.oauth.allow_dynamic_registration))
}

fn now() -> i64 {
    chrono::Utc::now().timestamp()
}

fn random_token(prefix: &str) -> String {
    let mut bytes = [0u8; 32];
    rand::rngs::OsRng.fill_bytes(&mut bytes);
    format!("{prefix}{}", URL_SAFE_NO_PAD.encode(bytes))
}

fn first_header<'a>(headers: &'a HeaderMap, name: &str) -> Option<&'a str> {
    headers
        .get(name)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.split(',').next())
        .map(str::trim)
        .filter(|v| !v.is_empty())
}

/// Public origin of the gateway: `[mcp.oauth].issuer`, else derived from the
/// forwarding headers.
fn issuer(config: &GatewayConfig, headers: &HeaderMap) -> String {
    if let Some(issuer) = config.mcp.oauth.issuer.as_deref() {
        return issuer.trim_end_matches('/').to_string();
    }
    let proto = match first_header(headers, "x-forwarded-proto") {
        Some(p) if p.eq_ignore_ascii_case("https") => "https",
        _ => "http",
    };
    let host = first_header(headers, "x-forwarded-host")
        .or_else(|| first_header(headers, "host"))
        .filter(|h| {
            h.len() <= 255
                && h.chars()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | ':' | '[' | ']'))
        })
        .unwrap_or("localhost");
    format!("{proto}://{host}")
}

fn resource_url(config: &GatewayConfig, headers: &HeaderMap) -> String {
    format!("{}{}", issuer(config, headers), config.mcp.base_path())
}

fn no_store(mut resp: Response) -> Response {
    let h = resp.headers_mut();
    h.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    h.insert(header::PRAGMA, HeaderValue::from_static("no-cache"));
    resp
}

// ---------------------------------------------------------------------------
// Metadata
// ---------------------------------------------------------------------------

async fn protected_resource_metadata(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Response {
    let config = &state.config;
    Json(json!({
        "resource": resource_url(config, &headers),
        "authorization_servers": [issuer(config, &headers)],
        "bearer_methods_supported": ["header"],
        "scopes_supported": [SCOPE],
        "resource_name": config.mcp.server_name,
    }))
    .into_response()
}

async fn authorization_server_metadata(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Response {
    let config = &state.config;
    let iss = issuer(config, &headers);
    let mut meta = json!({
        "issuer": iss,
        "authorization_endpoint": format!("{iss}{AUTHORIZE_PATH}"),
        "token_endpoint": format!("{iss}{TOKEN_PATH}"),
        "revocation_endpoint": format!("{iss}{REVOKE_PATH}"),
        "response_types_supported": ["code"],
        "response_modes_supported": ["query"],
        "grant_types_supported": ["authorization_code", "refresh_token"],
        "code_challenge_methods_supported": ["S256"],
        "token_endpoint_auth_methods_supported": ["client_secret_basic", "client_secret_post", "none"],
        "revocation_endpoint_auth_methods_supported": ["client_secret_basic", "client_secret_post", "none"],
        "scopes_supported": [SCOPE],
        "authorization_response_iss_parameter_supported": true,
    });
    if config.mcp.oauth.allow_dynamic_registration {
        meta["registration_endpoint"] = json!(format!("{iss}{REGISTER_PATH}"));
    }
    Json(meta).into_response()
}

/// `WWW-Authenticate` challenge pointing clients at the resource metadata.
fn challenge(
    config: &GatewayConfig,
    headers: &HeaderMap,
    error: Option<&str>,
) -> Option<HeaderValue> {
    if !enabled(config) {
        return None;
    }
    let mut value = format!(
        "Bearer resource_metadata=\"{}{}\", scope=\"{SCOPE}\"",
        issuer(config, headers),
        prm_path_for_resource(config)
    );
    if let Some(error) = error {
        value.push_str(&format!(", error=\"{error}\""));
    }
    HeaderValue::from_str(&value).ok()
}

/// Add the OAuth challenge to a 401 from the MCP endpoint.
pub fn add_challenge(config: &GatewayConfig, headers: &HeaderMap, resp: &mut Response) {
    if resp.status() == StatusCode::UNAUTHORIZED {
        if let Some(v) = challenge(config, headers, None) {
            resp.headers_mut().insert(header::WWW_AUTHENTICATE, v);
        }
    }
}

// ---------------------------------------------------------------------------
// Resource side: accept access tokens on the MCP endpoint
// ---------------------------------------------------------------------------

/// Authenticate an MCP request carrying one of our access tokens. `None` when
/// the request carries some other credential (static token, virtual key).
pub fn authenticate(
    state: &AppState,
    headers: &HeaderMap,
) -> Option<Result<AuthenticatedClient, Response>> {
    let token = headers
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .and_then(|v| {
            v.strip_prefix("Bearer ")
                .or_else(|| v.strip_prefix("bearer "))
        })
        .map(str::trim)
        .filter(|t| t.starts_with(ACCESS_TOKEN_PREFIX))?;
    let config = &state.config;
    let invalid = |msg: &str| {
        let mut resp = openai_error_response(StatusCode::UNAUTHORIZED, "authentication_error", msg);
        if let Some(v) = challenge(config, headers, Some("invalid_token")) {
            resp.headers_mut().insert(header::WWW_AUTHENTICATE, v);
        }
        resp
    };
    if !enabled(config) {
        return Some(Err(invalid("OAuth is not enabled for this MCP endpoint")));
    }
    let grant = match state.storage.mcp_oauth_access_token(token, now()) {
        Ok(Some(grant)) => grant,
        Ok(None) => return Some(Err(invalid("The access token is invalid or expired"))),
        Err(e) => {
            tracing::warn!("MCP OAuth token lookup failed: {e:#}");
            return Some(Err(invalid("The access token could not be checked")));
        }
    };
    if find_client(state, &grant.client_id).is_none() {
        return Some(Err(invalid("The client of this access token was removed")));
    }
    Some(
        state
            .llm
            .authenticate_oauth_subject(&grant.subject, token, &state.master_access_token)
            .map_err(|(status, kind, msg)| {
                let mut resp = openai_error_response(status, kind, &msg);
                add_challenge(config, headers, &mut resp);
                resp
            }),
    )
}

// ---------------------------------------------------------------------------
// Clients
// ---------------------------------------------------------------------------

enum ClientSecret {
    /// Public client: proves possession with PKCE only
    None,
    /// Pre-registered client, secret from the config
    Plain(String),
    /// Registered client, SHA-256 of the issued secret
    Hash(String),
}

struct Client {
    id: String,
    name: String,
    redirect_uris: Vec<String>,
    secret: ClientSecret,
}

fn static_client(c: &McpOAuthClientConfig) -> Option<Client> {
    let secret = match c.client_secret.as_deref() {
        None => ClientSecret::None,
        // An unresolved `$ENV` secret must not turn the client public.
        Some(raw) => ClientSecret::Plain(resolve_env_value(raw)?),
    };
    Some(Client {
        id: c.client_id.clone(),
        name: c.name.clone().unwrap_or_else(|| c.client_id.clone()),
        redirect_uris: c.redirect_uris.clone(),
        secret,
    })
}

fn find_client(state: &AppState, client_id: &str) -> Option<Client> {
    if let Some(c) = state
        .config
        .mcp
        .oauth
        .clients
        .iter()
        .find(|c| c.client_id == client_id)
    {
        return static_client(c);
    }
    if !client_id.starts_with(MCP_OAUTH_DCR_CLIENT_PREFIX) {
        return None;
    }
    let row = state.storage.mcp_oauth_client(client_id).ok().flatten()?;
    Some(Client {
        id: row.client_id,
        name: row.client_name,
        redirect_uris: row.redirect_uris,
        secret: row
            .secret_hash
            .map_or(ClientSecret::None, ClientSecret::Hash),
    })
}

fn is_loopback_http(url: &reqwest::Url) -> bool {
    url.scheme() == "http" && matches!(url.host_str(), Some("localhost" | "127.0.0.1" | "[::1]"))
}

/// Exact match, except that a loopback redirect may use any port (RFC 8252 §7.3).
fn redirect_allowed(client: &Client, uri: &str) -> bool {
    client.redirect_uris.iter().any(|registered| {
        if registered == uri {
            return true;
        }
        let (Ok(a), Ok(b)) = (reqwest::Url::parse(registered), reqwest::Url::parse(uri)) else {
            return false;
        };
        is_loopback_http(&a)
            && is_loopback_http(&b)
            && a.host_str() == b.host_str()
            && a.path() == b.path()
            && a.query() == b.query()
            && b.fragment().is_none()
    })
}

fn percent_decode(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'+' => out.push(b' '),
            b'%' if i + 2 < bytes.len() => {
                match std::str::from_utf8(&bytes[i + 1..i + 3])
                    .ok()
                    .and_then(|h| u8::from_str_radix(h, 16).ok())
                {
                    Some(b) => {
                        out.push(b);
                        i += 2;
                    }
                    None => out.push(b'%'),
                }
            }
            b => out.push(b),
        }
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn token_error(status: StatusCode, error: &str, description: &str) -> Response {
    let mut resp = no_store(
        (
            status,
            Json(json!({ "error": error, "error_description": description })),
        )
            .into_response(),
    );
    if status == StatusCode::UNAUTHORIZED {
        resp.headers_mut().insert(
            header::WWW_AUTHENTICATE,
            HeaderValue::from_static("Basic realm=\"mcp-oauth\""),
        );
    }
    resp
}

/// Authenticate the client at the token and revocation endpoints:
/// `client_secret_basic`, `client_secret_post`, or `none` for public clients.
fn authenticate_client(
    state: &AppState,
    headers: &HeaderMap,
    form: &HashMap<String, String>,
) -> Result<Client, Response> {
    let invalid = || {
        token_error(
            StatusCode::UNAUTHORIZED,
            "invalid_client",
            "Client authentication failed",
        )
    };
    let basic = headers
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.trim().strip_prefix("Basic "))
        .and_then(|b| STANDARD.decode(b.trim()).ok())
        .and_then(|b| String::from_utf8(b).ok())
        .and_then(|s| {
            s.split_once(':')
                .map(|(id, secret)| (percent_decode(id), percent_decode(secret)))
        });
    let form_id = form.get("client_id").filter(|s| !s.is_empty());
    let (client_id, secret) = match (&basic, form_id) {
        (Some((id, _)), Some(form_id)) if id != form_id => return Err(invalid()),
        (Some((id, secret)), _) => (id.clone(), Some(secret.clone())),
        (None, Some(id)) => (id.clone(), form.get("client_secret").cloned()),
        (None, None) => return Err(invalid()),
    };
    let client = find_client(state, &client_id).ok_or_else(invalid)?;
    let ok = match (&client.secret, secret.as_deref()) {
        (ClientSecret::None, _) => true,
        (ClientSecret::Plain(expected), Some(given)) => auth::eq(expected, given),
        (ClientSecret::Hash(expected), Some(given)) => auth::eq(expected, &hash_secret(given)),
        (_, None) => false,
    };
    if ok {
        Ok(client)
    } else {
        tracing::warn!("MCP OAuth: client authentication failed for {client_id}");
        Err(invalid())
    }
}

// ---------------------------------------------------------------------------
// Dynamic client registration (RFC 7591)
// ---------------------------------------------------------------------------

static REGISTRATIONS: LazyLock<Mutex<VecDeque<Instant>>> = LazyLock::new(Default::default);
const REGISTRATION_WINDOW: Duration = Duration::from_secs(600);
const MAX_REGISTRATIONS_PER_WINDOW: usize = 30;

fn registration_allowed() -> bool {
    let mut seen = REGISTRATIONS.lock().unwrap_or_else(|e| e.into_inner());
    while seen
        .front()
        .is_some_and(|t| t.elapsed() >= REGISTRATION_WINDOW)
    {
        seen.pop_front();
    }
    if seen.len() >= MAX_REGISTRATIONS_PER_WINDOW {
        return false;
    }
    seen.push_back(Instant::now());
    true
}

#[derive(Deserialize)]
struct RegisterRequest {
    #[serde(default)]
    redirect_uris: Vec<String>,
    #[serde(default)]
    client_name: Option<String>,
    #[serde(default)]
    token_endpoint_auth_method: Option<String>,
    #[serde(default)]
    grant_types: Option<Vec<String>>,
    #[serde(default)]
    response_types: Option<Vec<String>>,
}

fn registration_error(error: &str, description: &str) -> Response {
    no_store(
        (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": error, "error_description": description })),
        )
            .into_response(),
    )
}

fn clean_name(name: Option<&str>) -> String {
    let name: String = name
        .unwrap_or_default()
        .chars()
        .filter(|c| !c.is_control())
        .take(100)
        .collect();
    let name = name.trim();
    if name.is_empty() {
        "MCP client".to_string()
    } else {
        name.to_string()
    }
}

async fn register(State(state): State<AppState>, body: axum::body::Bytes) -> Response {
    let req: RegisterRequest = match serde_json::from_slice(&body) {
        Ok(r) => r,
        Err(e) => {
            return registration_error("invalid_client_metadata", &format!("Invalid JSON: {e}"))
        }
    };
    let oauth = &state.config.mcp.oauth;
    if req.redirect_uris.is_empty() || req.redirect_uris.len() > 10 {
        return registration_error("invalid_redirect_uri", "Provide 1 to 10 redirect_uris");
    }
    for uri in &req.redirect_uris {
        let allowed = oauth.redirect_uri_allowlist.is_empty()
            || oauth
                .redirect_uri_allowlist
                .iter()
                .any(|prefix| uri.starts_with(prefix.trim()));
        if !valid_oauth_redirect_uri(uri) || !allowed {
            return registration_error(
                "invalid_redirect_uri",
                &format!("redirect_uri '{uri}' is not allowed"),
            );
        }
    }
    let method = req
        .token_endpoint_auth_method
        .as_deref()
        .unwrap_or("client_secret_basic");
    if !matches!(
        method,
        "none" | "client_secret_basic" | "client_secret_post"
    ) {
        return registration_error(
            "invalid_client_metadata",
            "token_endpoint_auth_method must be none, client_secret_basic or client_secret_post",
        );
    }
    if req.grant_types.as_ref().is_some_and(|g| {
        g.iter()
            .any(|g| g != "authorization_code" && g != "refresh_token")
    }) || req
        .response_types
        .as_ref()
        .is_some_and(|r| r.iter().any(|r| r != "code"))
    {
        return registration_error(
            "invalid_client_metadata",
            "Only the authorization_code and refresh_token grants and the code response type are supported",
        );
    }
    if !registration_allowed() {
        return registration_error(
            "invalid_client_metadata",
            "Too many registrations, try again later",
        );
    }

    let client_id = random_token(MCP_OAUTH_DCR_CLIENT_PREFIX);
    let secret = (method != "none").then(|| random_token(CLIENT_SECRET_PREFIX));
    let name = clean_name(req.client_name.as_deref());
    let issued_at = now();
    let row = McpOAuthClientRow {
        client_id: client_id.clone(),
        secret_hash: secret.as_deref().map(hash_secret),
        client_name: name.clone(),
        redirect_uris: req.redirect_uris.clone(),
    };
    if let Err(e) = state.storage.mcp_oauth_register_client(&row, issued_at) {
        tracing::warn!("MCP OAuth client registration failed: {e:#}");
        return registration_error("invalid_client_metadata", "Could not register the client");
    }
    tracing::info!("MCP OAuth: registered client {client_id} ({name})");
    let mut out = json!({
        "client_id": client_id,
        "client_id_issued_at": issued_at,
        "client_name": name,
        "redirect_uris": req.redirect_uris,
        "grant_types": ["authorization_code", "refresh_token"],
        "response_types": ["code"],
        "token_endpoint_auth_method": method,
        "scope": SCOPE,
    });
    if let Some(secret) = secret {
        out["client_secret"] = json!(secret);
        out["client_secret_expires_at"] = json!(0);
    }
    no_store((StatusCode::CREATED, Json(out)).into_response())
}

// ---------------------------------------------------------------------------
// Authorization endpoint
// ---------------------------------------------------------------------------

#[derive(Debug, Default, Clone, Deserialize)]
struct AuthorizeParams {
    #[serde(default)]
    response_type: Option<String>,
    #[serde(default)]
    client_id: Option<String>,
    #[serde(default)]
    redirect_uri: Option<String>,
    #[serde(default)]
    state: Option<String>,
    #[serde(default)]
    code_challenge: Option<String>,
    #[serde(default)]
    code_challenge_method: Option<String>,
    #[serde(default)]
    scope: Option<String>,
    #[serde(default)]
    resource: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
struct AuthorizeForm {
    #[serde(flatten)]
    params: AuthorizeParams,
    #[serde(default)]
    credential: String,
    #[serde(default)]
    subject: String,
    #[serde(default)]
    decision: String,
}

struct Validated {
    client: Client,
    redirect_uri: String,
    state: Option<String>,
    code_challenge: String,
}

enum AuthorizeError {
    /// The redirect URI cannot be trusted: show the error, do not redirect.
    Page(String),
    /// Report the error to the client through its redirect URI.
    Redirect(Response),
}

fn redirect_with(
    redirect_uri: &str,
    pairs: &[(&str, &str)],
    state: Option<&str>,
    iss: &str,
) -> Response {
    let Ok(mut url) = reqwest::Url::parse(redirect_uri) else {
        return error_page(StatusCode::BAD_REQUEST, "Invalid redirect URI");
    };
    {
        let mut q = url.query_pairs_mut();
        for (k, v) in pairs {
            q.append_pair(k, v);
        }
        if let Some(state) = state {
            q.append_pair("state", state);
        }
        q.append_pair("iss", iss);
    }
    no_store((StatusCode::FOUND, [(header::LOCATION, url.to_string())]).into_response())
}

fn resource_matches(resource: &str, expected: &str, iss: &str) -> bool {
    // The endpoint URL may carry options such as `?codemode=search_and_execute`.
    let r = resource
        .split_once('?')
        .map_or(resource, |(base, _)| base)
        .trim_end_matches('/');
    r == expected.trim_end_matches('/') || r == iss
}

fn validate(
    state: &AppState,
    headers: &HeaderMap,
    p: &AuthorizeParams,
) -> Result<Validated, AuthorizeError> {
    let client_id = p.client_id.as_deref().unwrap_or_default();
    let client = find_client(state, client_id).ok_or_else(|| {
        AuthorizeError::Page("Unknown client_id. Register the client again.".into())
    })?;
    let redirect_uri = match p.redirect_uri.as_deref().filter(|u| !u.is_empty()) {
        Some(uri) if redirect_allowed(&client, uri) => uri.to_string(),
        Some(_) => {
            return Err(AuthorizeError::Page(
                "redirect_uri is not registered for this client".into(),
            ))
        }
        None if client.redirect_uris.len() == 1 => client.redirect_uris[0].clone(),
        None => return Err(AuthorizeError::Page("redirect_uri is required".into())),
    };
    let iss = issuer(&state.config, headers);
    let fail = |error: &str, description: &str| {
        AuthorizeError::Redirect(redirect_with(
            &redirect_uri,
            &[("error", error), ("error_description", description)],
            p.state.as_deref(),
            &iss,
        ))
    };
    if p.response_type.as_deref() != Some("code") {
        return Err(fail(
            "unsupported_response_type",
            "response_type must be code",
        ));
    }
    let challenge = p.code_challenge.as_deref().unwrap_or_default();
    if p.code_challenge_method.as_deref() != Some("S256")
        || !(43..=128).contains(&challenge.len())
        || !challenge
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
    {
        return Err(fail(
            "invalid_request",
            "PKCE with code_challenge_method=S256 is required",
        ));
    }
    if let Some(resource) = p.resource.as_deref().filter(|r| !r.is_empty()) {
        if !resource_matches(resource, &resource_url(&state.config, headers), &iss) {
            return Err(fail("invalid_target", "Unknown resource"));
        }
    }
    Ok(Validated {
        client,
        redirect_uri,
        state: p.state.clone(),
        code_challenge: challenge.to_string(),
    })
}

fn esc(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            c => out.push(c),
        }
    }
    out
}

const PAGE_CSS: &str = "body{font-family:system-ui,sans-serif;background:#f4f5f7;color:#1d2330;margin:0;display:flex;min-height:100vh;align-items:center;justify-content:center}\
main{background:#fff;border:1px solid #dde1e8;border-radius:10px;padding:28px;max-width:420px;width:100%;box-sizing:border-box}\
h1{font-size:19px;margin:0 0 12px}p{margin:8px 0;line-height:1.45}dl{display:grid;grid-template-columns:auto 1fr;gap:4px 12px;font-size:13px;margin:14px 0}\
dt{color:#5b6475}dd{margin:0;word-break:break-all}label{display:block;font-size:13px;font-weight:600;margin:14px 0 6px}\
input,select{width:100%;box-sizing:border-box;padding:9px 10px;border:1px solid #c6ccd6;border-radius:6px;font-size:14px}\
.row{display:flex;gap:10px;margin-top:20px}button{flex:1;padding:10px;border-radius:6px;border:1px solid #c6ccd6;background:#fff;font-size:14px;cursor:pointer}\
button.primary{background:#2457d6;border-color:#2457d6;color:#fff}.error{background:#fdecec;color:#9b1c1c;padding:9px 11px;border-radius:6px;font-size:13px}";

fn page(status: StatusCode, body: &str) -> Response {
    let html = format!(
        "<!DOCTYPE html><html lang=\"en\"><head><meta charset=\"utf-8\"><meta name=\"viewport\" content=\"width=device-width, initial-scale=1\"><meta name=\"referrer\" content=\"no-referrer\"><title>Open Gateway · MCP access</title><style>{PAGE_CSS}</style></head><body><main>{body}</main></body></html>"
    );
    let mut resp = no_store((status, Html(html)).into_response());
    let h = resp.headers_mut();
    h.insert(header::X_FRAME_OPTIONS, HeaderValue::from_static("DENY"));
    h.insert(
        header::CONTENT_SECURITY_POLICY,
        HeaderValue::from_static(
            "default-src 'none'; style-src 'unsafe-inline'; frame-ancestors 'none'; base-uri 'none'",
        ),
    );
    h.insert(
        header::REFERRER_POLICY,
        HeaderValue::from_static("no-referrer"),
    );
    resp
}

fn error_page(status: StatusCode, message: &str) -> Response {
    page(
        status,
        &format!(
            "<h1>Cannot authorize this app</h1><p class=\"error\">{}</p>",
            esc(message)
        ),
    )
}

fn consent_page(
    state: &AppState,
    p: &AuthorizeParams,
    v: &Validated,
    error: Option<&str>,
    status: StatusCode,
) -> Response {
    let master = &state.master_access_token;
    let redirect_host = reqwest::Url::parse(&v.redirect_uri)
        .ok()
        .and_then(|u| u.host_str().map(str::to_string))
        .unwrap_or_else(|| v.redirect_uri.clone());
    let mut hidden = String::new();
    for (name, value) in [
        ("response_type", &p.response_type),
        ("client_id", &p.client_id),
        ("redirect_uri", &Some(v.redirect_uri.clone())),
        ("state", &p.state),
        ("code_challenge", &p.code_challenge),
        ("code_challenge_method", &p.code_challenge_method),
        ("scope", &p.scope),
        ("resource", &p.resource),
    ] {
        if let Some(value) = value {
            hidden.push_str(&format!(
                "<input type=\"hidden\" name=\"{name}\" value=\"{}\">",
                esc(value)
            ));
        }
    }
    let mut options = String::from("<option value=\"master\">Full MCP access (master)</option>");
    // TODO(pg-sync): consent_page is synchronous.
    if let Ok(keys) =
        crate::pg::ops_a::block(crate::pg::ops_a::ops_a(&state.storage).list_virtual_keys())
    {
        for k in keys.iter().filter(|k| k.enabled) {
            options.push_str(&format!(
                "<option value=\"vk:{}\">Virtual key: {} ({}…)</option>",
                esc(&k.id),
                esc(&k.name),
                esc(&k.key_prefix)
            ));
        }
    }
    let credential_hint = if master.password_hash.is_some() {
        "Master access token or PIN"
    } else {
        "Master access token"
    };
    let error = error
        .map(|e| format!("<p class=\"error\">{}</p>", esc(e)))
        .unwrap_or_default();
    page(
        status,
        &format!(
            "<h1>Allow <b>{name}</b> to use this MCP server?</h1>\
             <p>The app will call MCP tools on <b>{server}</b> as the identity you choose below. Only approve apps you added yourself.</p>\
             <dl><dt>App</dt><dd>{name}</dd><dt>Client ID</dt><dd>{client_id}</dd><dt>Returns to</dt><dd>{redirect_host}</dd></dl>\
             {error}\
             <form method=\"post\" action=\"{AUTHORIZE_PATH}\" autocomplete=\"off\">{hidden}\
             <label for=\"subject\">Act as</label><select id=\"subject\" name=\"subject\">{options}</select>\
             <label for=\"credential\">{credential_hint}</label><input id=\"credential\" name=\"credential\" type=\"password\" autofocus>\
             <div class=\"row\"><button type=\"submit\" name=\"decision\" value=\"deny\">Deny</button>\
             <button class=\"primary\" type=\"submit\" name=\"decision\" value=\"approve\">Approve</button></div></form>",
            name = esc(&v.client.name),
            server = esc(&state.config.mcp.server_name),
            client_id = esc(&v.client.id),
            redirect_host = esc(&redirect_host),
        ),
    )
}

async fn authorize_page(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(p): Query<AuthorizeParams>,
) -> Response {
    match validate(&state, &headers, &p) {
        Ok(v) => consent_page(&state, &p, &v, None, StatusCode::OK),
        Err(AuthorizeError::Page(msg)) => error_page(StatusCode::BAD_REQUEST, &msg),
        Err(AuthorizeError::Redirect(resp)) => resp,
    }
}

fn subject_allowed(state: &AppState, subject: &str) -> bool {
    if subject == "master" {
        return true;
    }
    subject
        .strip_prefix("vk:")
        .and_then(|id| {
            // TODO(pg-sync): subject_allowed is synchronous.
            crate::pg::ops_a::block(crate::pg::ops_a::ops_a(&state.storage).get_virtual_key(id))
                .ok()
                .flatten()
        })
        .is_some_and(|k| k.enabled)
}

async fn authorize_submit(
    State(state): State<AppState>,
    headers: HeaderMap,
    form: Option<Form<AuthorizeForm>>,
) -> Response {
    let Some(Form(form)) = form else {
        return error_page(StatusCode::BAD_REQUEST, "Invalid form submission");
    };
    let p = &form.params;
    let v = match validate(&state, &headers, p) {
        Ok(v) => v,
        Err(AuthorizeError::Page(msg)) => return error_page(StatusCode::BAD_REQUEST, &msg),
        Err(AuthorizeError::Redirect(resp)) => return resp,
    };
    let iss = issuer(&state.config, &headers);
    if form.decision != "approve" {
        return redirect_with(
            &v.redirect_uri,
            &[
                ("error", "access_denied"),
                ("error_description", "The owner denied access"),
            ],
            v.state.as_deref(),
            &iss,
        );
    }
    match auth::check_master_credential(&state.master_access_token, &form.credential).await {
        CredentialCheck::Ok => {}
        CredentialCheck::Wrong => {
            tracing::warn!(
                "MCP OAuth consent: wrong master credential for client {}",
                v.client.id
            );
            return consent_page(
                &state,
                p,
                &v,
                Some("Wrong access token or PIN."),
                StatusCode::UNAUTHORIZED,
            );
        }
        CredentialCheck::Locked(wait) => {
            return consent_page(
                &state,
                p,
                &v,
                Some(&format!(
                    "Too many failed attempts. Try again in {wait} seconds."
                )),
                StatusCode::TOO_MANY_REQUESTS,
            );
        }
    }
    if !subject_allowed(&state, &form.subject) {
        return consent_page(
            &state,
            p,
            &v,
            Some("Choose a valid identity."),
            StatusCode::BAD_REQUEST,
        );
    }
    let code = random_token(CODE_PREFIX);
    let row = McpOAuthCode {
        client_id: v.client.id.clone(),
        redirect_uri: v.redirect_uri.clone(),
        code_challenge: v.code_challenge.clone(),
        scope: SCOPE.to_string(),
        subject: form.subject.clone(),
    };
    if let Err(e) = state
        .storage
        .mcp_oauth_save_code(&code, &row, now() + CODE_TTL_SECONDS)
    {
        tracing::warn!("MCP OAuth: could not save authorization code: {e:#}");
        return redirect_with(
            &v.redirect_uri,
            &[
                ("error", "server_error"),
                ("error_description", "Could not issue a code"),
            ],
            v.state.as_deref(),
            &iss,
        );
    }
    tracing::info!(
        "MCP OAuth: owner approved client {} ({}) as {}",
        v.client.id,
        v.client.name,
        form.subject
    );
    redirect_with(
        &v.redirect_uri,
        &[("code", &code)],
        v.state.as_deref(),
        &iss,
    )
}

// ---------------------------------------------------------------------------
// Token and revocation endpoints
// ---------------------------------------------------------------------------

fn pkce_ok(verifier: &str, challenge: &str) -> bool {
    (43..=128).contains(&verifier.len())
        && verifier
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '.' | '_' | '~'))
        && auth::eq(
            &URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes())),
            challenge,
        )
}

fn issue_tokens(state: &AppState, grant: McpOAuthToken) -> Response {
    let oauth = &state.config.mcp.oauth;
    let access = random_token(ACCESS_TOKEN_PREFIX);
    let refresh = random_token(REFRESH_TOKEN_PREFIX);
    let issued = now();
    let access_ttl = oauth.access_token_ttl_seconds as i64;
    if let Err(e) = state.storage.mcp_oauth_save_tokens(
        &access,
        issued + access_ttl,
        &refresh,
        issued + oauth.refresh_token_ttl_seconds as i64,
        &grant,
        issued,
    ) {
        tracing::warn!("MCP OAuth: could not save tokens: {e:#}");
        return token_error(
            StatusCode::INTERNAL_SERVER_ERROR,
            "server_error",
            "Could not issue tokens",
        );
    }
    tracing::info!(
        "MCP OAuth: issued tokens to client {} as {}",
        grant.client_id,
        grant.subject
    );
    no_store(
        Json(json!({
            "access_token": access,
            "token_type": "Bearer",
            "expires_in": access_ttl,
            "refresh_token": refresh,
            "scope": grant.scope,
        }))
        .into_response(),
    )
}

async fn token(
    State(state): State<AppState>,
    headers: HeaderMap,
    form: Option<Form<HashMap<String, String>>>,
) -> Response {
    let Some(Form(form)) = form else {
        return token_error(
            StatusCode::BAD_REQUEST,
            "invalid_request",
            "Send an application/x-www-form-urlencoded body",
        );
    };
    let client = match authenticate_client(&state, &headers, &form) {
        Ok(c) => c,
        Err(resp) => return resp,
    };
    let field = |k: &str| form.get(k).map(String::as_str).unwrap_or_default();
    let invalid_grant = |d: &str| token_error(StatusCode::BAD_REQUEST, "invalid_grant", d);
    match field("grant_type") {
        "authorization_code" => {
            let code = match state.storage.mcp_oauth_take_code(field("code"), now()) {
                Ok(Some(code)) => code,
                Ok(None) => return invalid_grant("The authorization code is invalid or expired"),
                Err(e) => {
                    tracing::warn!("MCP OAuth: code lookup failed: {e:#}");
                    return token_error(
                        StatusCode::INTERNAL_SERVER_ERROR,
                        "server_error",
                        "Code lookup failed",
                    );
                }
            };
            if code.client_id != client.id {
                return invalid_grant("The code was issued to another client");
            }
            let redirect = field("redirect_uri");
            if !redirect.is_empty() && redirect != code.redirect_uri {
                return invalid_grant("redirect_uri does not match the authorization request");
            }
            if !pkce_ok(field("code_verifier"), &code.code_challenge) {
                return invalid_grant("PKCE verification failed");
            }
            if !subject_allowed(&state, &code.subject) {
                return invalid_grant("The approved identity is no longer available");
            }
            issue_tokens(
                &state,
                McpOAuthToken {
                    client_id: client.id,
                    subject: code.subject,
                    scope: code.scope,
                    family: uuid::Uuid::new_v4().to_string(),
                },
            )
        }
        "refresh_token" => {
            match state.storage.mcp_oauth_use_refresh_token(
                field("refresh_token"),
                &client.id,
                now(),
            ) {
                Ok(RefreshLookup::Live(grant)) => {
                    if !subject_allowed(&state, &grant.subject) {
                        return invalid_grant("The approved identity is no longer available");
                    }
                    issue_tokens(&state, grant)
                }
                Ok(RefreshLookup::Reused) => {
                    tracing::warn!(
                        "MCP OAuth: refresh token reused by client {}; grant revoked",
                        client.id
                    );
                    invalid_grant("The refresh token was already used; sign in again")
                }
                Ok(RefreshLookup::Invalid) => {
                    invalid_grant("The refresh token is invalid or expired")
                }
                Err(e) => {
                    tracing::warn!("MCP OAuth: refresh failed: {e:#}");
                    token_error(
                        StatusCode::INTERNAL_SERVER_ERROR,
                        "server_error",
                        "Refresh failed",
                    )
                }
            }
        }
        _ => token_error(
            StatusCode::BAD_REQUEST,
            "unsupported_grant_type",
            "Use authorization_code or refresh_token",
        ),
    }
}

async fn revoke(
    State(state): State<AppState>,
    headers: HeaderMap,
    form: Option<Form<HashMap<String, String>>>,
) -> Response {
    let Some(Form(form)) = form else {
        return token_error(StatusCode::BAD_REQUEST, "invalid_request", "Missing token");
    };
    let client = match authenticate_client(&state, &headers, &form) {
        Ok(c) => c,
        Err(resp) => return resp,
    };
    if let Some(token) = form.get("token").filter(|t| !t.is_empty()) {
        if let Err(e) = state.storage.mcp_oauth_revoke(token, &client.id) {
            tracing::warn!("MCP OAuth: revoke failed: {e:#}");
        }
    }
    no_store(StatusCode::OK.into_response())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pkce_s256_matches_rfc7636_example() {
        let verifier = "dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk";
        assert!(pkce_ok(
            verifier,
            "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM"
        ));
        assert!(!pkce_ok(
            verifier,
            "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cN"
        ));
        assert!(!pkce_ok(
            "short",
            "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM"
        ));
    }

    #[test]
    fn loopback_redirects_may_change_port() {
        let client = Client {
            id: "c".into(),
            name: "c".into(),
            redirect_uris: vec![
                "http://127.0.0.1:3000/callback".into(),
                "https://app.example.com/cb".into(),
            ],
            secret: ClientSecret::None,
        };
        assert!(redirect_allowed(&client, "http://127.0.0.1:51234/callback"));
        assert!(!redirect_allowed(&client, "http://127.0.0.1:51234/other"));
        assert!(redirect_allowed(&client, "https://app.example.com/cb"));
        assert!(!redirect_allowed(
            &client,
            "https://app.example.com:8443/cb"
        ));
        assert!(!redirect_allowed(&client, "https://app.example.com/cb?x=1"));
    }

    #[test]
    fn percent_decoding_of_basic_credentials() {
        assert_eq!(percent_decode("a%3Ab+c"), "a:b c");
        assert_eq!(percent_decode("100%"), "100%");
        assert_eq!(percent_decode("%zz"), "%zz");
    }

    #[test]
    fn html_is_escaped() {
        assert_eq!(
            esc("<a href=\"x\">'&"),
            "&lt;a href=&quot;x&quot;&gt;&#39;&amp;"
        );
    }
}
