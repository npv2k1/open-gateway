//! Proxy module for forwarding requests to target services
//!
//! This module handles request forwarding, including:
//! - Path manipulation (strip prefix)
//! - Header injection (API keys, custom headers)
//! - Request/Response transformation
//! - Support for both HTTP and HTTPS targets

use crate::api_key::SharedApiKeySelector;
use crate::config::{ProtocolType, RouteAuth, RouteConfig};
use crate::metrics::GatewayMetrics;
use axum::body::Body;
use axum::http::{Request, Response, StatusCode};
use http_body_util::BodyExt;
use hyper_util::client::legacy::Client;
use hyper_util::rt::TokioExecutor;
use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;
use std::time::Instant;
use tracing::warn;

/// Proxy service for forwarding requests
#[derive(Clone)]
pub struct ProxyService {
    client: Client<
        hyper_rustls::HttpsConnector<hyper_util::client::legacy::connect::HttpConnector>,
        http_body_util::combinators::BoxBody<bytes::Bytes, hyper::Error>,
    >,
    routes: Vec<ProxyRoute>,
    metrics: Arc<GatewayMetrics>,
    request_timeout: Duration,
    oauth: Option<Arc<crate::oauth::OAuthManager>>,
}

/// A compiled proxy route with its selector
#[derive(Clone)]
pub struct ProxyRoute {
    pub plugins: Vec<Arc<dyn crate::plugins::AccessPlugin>>,
    /// Route name (optional)
    pub name: Option<String>,
    /// Path pattern
    pub path_pattern: String,
    /// Target URL
    pub target: String,
    /// Whether to strip the prefix
    pub strip_prefix: bool,
    /// HTTP methods to match (empty = all)
    pub methods: Vec<String>,
    /// API key selector
    pub api_key_selector: Option<SharedApiKeySelector>,
    /// OAuth pool name
    pub oauth_pool: Option<String>,
    /// Additional headers
    pub headers: HashMap<String, String>,
    /// Route description
    pub description: Option<String>,
    /// Protocol type (HTTP, MCP, etc.)
    pub protocol: ProtocolType,
    /// Client authentication at the gateway
    pub auth: RouteAuth,
    /// Route-specific timeout
    pub timeout: Option<Duration>,
}

impl ProxyRoute {
    /// Check if this route matches the given path and method
    pub fn matches(&self, path: &str, method: &str) -> bool {
        // Check method
        if !self.methods.is_empty() && !self.methods.iter().any(|m| m.eq_ignore_ascii_case(method))
        {
            return false;
        }

        // Check path pattern
        self.path_matches(path)
    }

    /// Check if path matches the pattern
    fn path_matches(&self, path: &str) -> bool {
        let pattern = &self.path_pattern;

        // Handle wildcard patterns
        if pattern.ends_with("/*") {
            let prefix = &pattern[..pattern.len() - 2];
            return path == prefix || path.starts_with(&format!("{}/", prefix));
        }

        // Handle exact match with optional trailing slash
        if pattern.ends_with('/') {
            let base = &pattern[..pattern.len() - 1];
            return path == base || path == pattern || path.starts_with(pattern);
        }

        // Exact match
        path == pattern || path.starts_with(&format!("{}/", pattern))
    }

    /// Get the target URL for a request path
    pub fn get_target_url(&self, path: &str, query: Option<&str>) -> String {
        let target_path = if self.strip_prefix {
            self.strip_path_prefix(path)
        } else {
            path.to_string()
        };

        let base = self.target.trim_end_matches('/');
        let path_part = if target_path.starts_with('/') {
            target_path
        } else {
            format!("/{}", target_path)
        };

        match query {
            Some(q) if !q.is_empty() => format!("{}{}?{}", base, path_part, q),
            _ => format!("{}{}", base, path_part),
        }
    }

    /// Strip the matched prefix from the path
    fn strip_path_prefix(&self, path: &str) -> String {
        let pattern = &self.path_pattern;

        if pattern.ends_with("/*") {
            let prefix = &pattern[..pattern.len() - 2];
            if let Some(remainder) = path.strip_prefix(prefix) {
                if remainder.is_empty() || remainder == "/" {
                    return "/".to_string();
                }
                return remainder.to_string();
            }
        } else if pattern.ends_with('/') {
            let prefix = &pattern[..pattern.len() - 1];
            if let Some(remainder) = path.strip_prefix(prefix) {
                if remainder.is_empty() {
                    return "/".to_string();
                }
                return remainder.to_string();
            }
        }

        path.to_string()
    }
}

impl ProxyService {
    /// Create a new proxy service with support for both HTTP and HTTPS targets
    pub fn new(
        routes: Vec<ProxyRoute>,
        metrics: Arc<GatewayMetrics>,
        request_timeout: Duration,
    ) -> Self {
        // Create HTTPS connector with native roots
        let https = hyper_rustls::HttpsConnectorBuilder::new()
            .with_native_roots()
            .expect("Failed to load native root certificates")
            .https_or_http()
            .enable_http1()
            .enable_http2()
            .build();

        let client = Client::builder(TokioExecutor::new()).build(https);

        Self {
            client,
            routes,
            metrics,
            request_timeout,
            oauth: None,
        }
    }

    pub fn with_oauth(mut self, oauth: Arc<crate::oauth::OAuthManager>) -> Self {
        self.oauth = Some(oauth);
        self
    }

    /// Create proxy routes from configuration
    pub fn routes_from_config(
        routes: &[RouteConfig],
        api_key_selectors: &HashMap<String, SharedApiKeySelector>,
    ) -> Vec<ProxyRoute> {
        routes
            .iter()
            .filter(|r| r.enabled)
            .map(|route| {
                let api_key_selector = route
                    .api_key_pool
                    .as_ref()
                    .and_then(|name| api_key_selectors.get(name).cloned());

                ProxyRoute {
                    plugins: route.plugins.iter().map(|plugin| plugin.build()).collect(),
                    name: route.name.clone(),
                    path_pattern: route.path.clone(),
                    target: route.target.clone(),
                    strip_prefix: route.strip_prefix,
                    methods: route.methods.clone(),
                    api_key_selector,
                    oauth_pool: route.oauth_pool.clone(),
                    headers: route.headers.clone(),
                    description: route.description.clone(),
                    protocol: route.protocol,
                    auth: route.auth,
                    timeout: route.timeout_seconds.map(Duration::from_secs),
                }
            })
            .collect()
    }

    /// Route that serves this path and method
    pub fn find_route(&self, path: &str, method: &str) -> Option<&ProxyRoute> {
        self.routes.iter().find(|r| r.matches(path, method))
    }

    /// Forward a request to the appropriate target
    pub async fn forward(
        &self,
        mut req: Request<Body>,
    ) -> Result<Response<Body>, (StatusCode, String)> {
        let start = Instant::now();
        let method = req.method().to_string();
        let path = req.uri().path().to_string();

        // Find matching route
        let route = self.find_route(&path, &method).ok_or_else(|| {
            self.metrics
                .record_request(&method, &path, 404, start.elapsed());
            (StatusCode::NOT_FOUND, "No matching route found".to_string())
        })?;

        for plugin in &route.plugins {
            if let Err((status, message)) = plugin.access(req.headers_mut()) {
                self.metrics
                    .record_request(&method, &path, status.as_u16(), start.elapsed());
                return Err((status, message));
            }
        }

        // Convert incoming body bytes up front so 401 refresh/failover can retry the full request
        let (parts, body) = req.into_parts();
        let body_bytes = match axum::body::to_bytes(body, usize::MAX).await {
            Ok(bytes) => bytes,
            Err(e) => {
                self.metrics
                    .record_request(&method, &path, 500, start.elapsed());
                return Err((
                    StatusCode::INTERNAL_SERVER_ERROR,
                    format!("Failed to read request body: {}", e),
                ));
            }
        };

        // Determine credentials: OAuth pool takes precedence over api_key_pool (validated mutually exclusive)
        let query = parts.uri.query();
        let oauth_candidates = if let Some(ref pool_id) = route.oauth_pool {
            let oauth = self.oauth.as_ref().ok_or_else(|| {
                self.metrics
                    .record_request(&method, &path, 502, start.elapsed());
                (
                    StatusCode::BAD_GATEWAY,
                    "OAuth manager not configured".to_string(),
                )
            })?;
            oauth.acquire_pool_candidates(pool_id).await.map_err(|e| {
                self.metrics
                    .record_request(&method, &path, 502, start.elapsed());
                (StatusCode::BAD_GATEWAY, e.to_string())
            })?
        } else {
            Vec::new()
        };

        let api_key_selector = route.api_key_selector.as_ref();
        let api_key = api_key_selector.and_then(|s| s.get_key().map(|k| k.to_string()));

        // Helper closure to build upstream Request for one attempt
        let build_forward_req = |oauth_tok: Option<&crate::oauth::ResolvedOAuthToken>| -> Result<
            Request<http_body_util::combinators::BoxBody<bytes::Bytes, hyper::Error>>,
            (StatusCode, String),
        > {
            let base_url = route.get_target_url(&path, query);
            let target_url = if let (None, Some(selector), Some(ref key)) =
                (oauth_tok, api_key_selector, &api_key)
            {
                if let Some(ref query_param_name) = selector.query_param_name {
                    let encoded_key = percent_encoding::utf8_percent_encode(
                        key,
                        percent_encoding::NON_ALPHANUMERIC,
                    )
                    .to_string();
                    if base_url.contains('?') {
                        format!("{}&{}={}", base_url, query_param_name, encoded_key)
                    } else {
                        format!("{}?{}={}", base_url, query_param_name, encoded_key)
                    }
                } else {
                    base_url
                }
            } else {
                base_url
            };

            let mut builder = Request::builder()
                .method(parts.method.clone())
                .uri(&target_url);
            if let Some(headers) = builder.headers_mut() {
                for (key, value) in parts.headers.iter() {
                    if !is_hop_by_hop_header(key.as_str()) {
                        headers.insert(key.clone(), value.clone());
                    }
                }
                match extract_host_from_url(&target_url) {
                    Some(target_host) => {
                        if let Ok(header_value) =
                            target_host.parse::<axum::http::header::HeaderValue>()
                        {
                            headers.insert(axum::http::header::HOST, header_value);
                        }
                    }
                    None => {
                        warn!("Failed to extract host from target URL '{}'", target_url);
                    }
                }
                for (key, value) in &route.headers {
                    if let Ok(header_name) = key.parse::<axum::http::header::HeaderName>() {
                        if let Ok(header_value) = value.parse::<axum::http::header::HeaderValue>() {
                            headers.insert(header_name, header_value);
                        }
                    }
                }
                if route.protocol == ProtocolType::Mcp {
                    if let Ok(header_value) = "text/event-stream, application/json, */*"
                        .parse::<axum::http::header::HeaderValue>()
                    {
                        headers.insert(axum::http::header::ACCEPT, header_value);
                    }
                    if let Ok(header_value) =
                        "keep-alive".parse::<axum::http::header::HeaderValue>()
                    {
                        headers.insert(axum::http::header::CONNECTION, header_value);
                    }
                }
                if let Some(tok) = oauth_tok {
                    if let Ok(hn) = tok.header_name.parse::<axum::http::header::HeaderName>() {
                        if let Ok(hv) = tok
                            .formatted_header_value()
                            .parse::<axum::http::header::HeaderValue>()
                        {
                            headers.insert(hn, hv);
                        }
                    }
                    for (ek, ev) in &tok.extra_headers {
                        if let (Ok(hn), Ok(hv)) = (
                            ek.parse::<axum::http::header::HeaderName>(),
                            ev.parse::<axum::http::header::HeaderValue>(),
                        ) {
                            headers.insert(hn, hv);
                        }
                    }
                } else if let Some(selector) = api_key_selector {
                    if selector.query_param_name.is_none() {
                        if let Some(ref key) = api_key {
                            if let Ok(header_name) = selector
                                .header_name
                                .parse::<axum::http::header::HeaderName>()
                            {
                                if let Ok(header_value) =
                                    key.parse::<axum::http::header::HeaderValue>()
                                {
                                    headers.insert(header_name, header_value);
                                }
                            }
                        }
                    }
                }
            }
            let boxed_body = http_body_util::Full::new(body_bytes.clone())
                .map_err(|e| match e {})
                .boxed();
            builder.body(boxed_body).map_err(|e| {
                self.metrics
                    .record_request(&method, &path, 500, start.elapsed());
                (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    format!("Failed to build request: {}", e),
                )
            })
        };

        let timeout = route.timeout.unwrap_or(self.request_timeout);

        let response = if !oauth_candidates.is_empty() {
            let oauth = self.oauth.as_ref().expect("oauth present");
            let mut final_resp = None;
            let mut last_err: Option<(StatusCode, String)> = None;
            for tok in &oauth_candidates {
                oauth.mark_connection_used(&tok.connection_id);
                let req1 = build_forward_req(Some(tok))?;
                match tokio::time::timeout(timeout, self.client.request(req1)).await {
                    Ok(Ok(resp)) if resp.status() == StatusCode::UNAUTHORIZED => {
                        if let Ok(refreshed) = oauth
                            .force_refresh_connection(
                                &tok.connection_id,
                                Some("runtime_401"),
                                Some(&tok.access_token),
                            )
                            .await
                        {
                            let req2 = build_forward_req(Some(&refreshed))?;
                            match tokio::time::timeout(timeout, self.client.request(req2)).await {
                                Ok(Ok(r2)) if r2.status() != StatusCode::UNAUTHORIZED => {
                                    final_resp = Some(r2);
                                    break;
                                }
                                Ok(Ok(r2)) => {
                                    final_resp = Some(r2);
                                    // Keep last 401 in case no further candidate succeeds
                                    continue;
                                }
                                Ok(Err(e)) => {
                                    last_err = Some((
                                        StatusCode::BAD_GATEWAY,
                                        format!("Failed to forward request: {}", e),
                                    ));
                                    continue;
                                }
                                Err(_) => {
                                    last_err = Some((
                                        StatusCode::GATEWAY_TIMEOUT,
                                        "Upstream request timed out".to_string(),
                                    ));
                                    continue;
                                }
                            }
                        } else {
                            final_resp = Some(resp);
                            continue;
                        }
                    }
                    Ok(Ok(resp)) => {
                        final_resp = Some(resp);
                        break;
                    }
                    Ok(Err(e)) => {
                        last_err = Some((
                            StatusCode::BAD_GATEWAY,
                            format!("Failed to forward request: {}", e),
                        ));
                        continue;
                    }
                    Err(_) => {
                        last_err = Some((
                            StatusCode::GATEWAY_TIMEOUT,
                            "Upstream request timed out".to_string(),
                        ));
                        continue;
                    }
                }
            }
            match final_resp {
                Some(r) => r,
                None => {
                    let (st, msg) = last_err.unwrap_or((
                        StatusCode::BAD_GATEWAY,
                        "No OAuth candidate succeeded".to_string(),
                    ));
                    self.metrics
                        .record_request(&method, &path, st.as_u16(), start.elapsed());
                    return Err((st, msg));
                }
            }
        } else {
            let new_req = build_forward_req(None)?;
            match tokio::time::timeout(timeout, self.client.request(new_req)).await {
                Ok(Ok(resp)) => resp,
                Ok(Err(e)) => {
                    self.metrics
                        .record_request(&method, &path, 502, start.elapsed());
                    warn!(
                        "Proxy request failed: method={} path={} error={}",
                        method, path, e
                    );
                    return Err((
                        StatusCode::BAD_GATEWAY,
                        format!("Failed to forward request: {}", e),
                    ));
                }
                Err(_) => {
                    self.metrics
                        .record_request(&method, &path, 504, start.elapsed());
                    warn!(
                        "Proxy request timed out: method={} path={} timeout_ms={} protocol={:?}",
                        method,
                        path,
                        timeout.as_millis(),
                        route.protocol
                    );
                    return Err((
                        StatusCode::GATEWAY_TIMEOUT,
                        "Upstream request timed out".to_string(),
                    ));
                }
            }
        };

        let status = response.status().as_u16();
        self.metrics
            .record_request(&method, &path, status, start.elapsed());

        // Record API key usage if an API key was used
        // This is recorded after successful proxy to ensure we only count
        // requests that were successfully forwarded to the target
        if let Some(ref key) = api_key {
            let route_name = route.name.as_deref().unwrap_or(&path);
            self.metrics.record_api_key_usage(key, route_name);
        }

        // For MCP/SSE or other streaming protocols, return response without buffering body
        if route.protocol == ProtocolType::Mcp {
            let (parts, body) = response.into_parts();
            // Convert hyper::body::Incoming to axum::body::Body for streaming
            let body_stream = http_body_util::BodyExt::boxed(body);
            let response = Response::from_parts(parts, Body::new(body_stream));
            return Ok(response);
        }

        // Convert response body
        let (parts, body) = response.into_parts();
        let body_bytes =
            match tokio::time::timeout(timeout, http_body_util::BodyExt::collect(body)).await {
                Ok(Ok(collected)) => collected.to_bytes(),
                Ok(Err(e)) => {
                    return Err((
                        StatusCode::BAD_GATEWAY,
                        format!("Failed to read response body: {}", e),
                    ));
                }
                Err(_) => {
                    warn!(
                        "Proxy response timed out: method={} path={} target={} timeout_ms={}",
                        method,
                        path,
                        route.target,
                        timeout.as_millis()
                    );
                    return Err((
                        StatusCode::GATEWAY_TIMEOUT,
                        "Upstream response timed out".to_string(),
                    ));
                }
            };

        let response = Response::from_parts(parts, Body::from(body_bytes));

        Ok(response)
    }

    /// Get all configured routes
    pub fn get_routes(&self) -> &[ProxyRoute] {
        &self.routes
    }
}

/// Check if a header is a hop-by-hop header that should not be forwarded.
///
/// Note: While RFC 7230 doesn't classify "host" as a hop-by-hop header,
/// we include it here because the proxy must replace the Host header with
/// the target server's host for HTTPS targets to work correctly.
/// The Host header will be explicitly set from the target URL after filtering.
fn is_hop_by_hop_header(name: &str) -> bool {
    matches!(
        name.to_lowercase().as_str(),
        "connection"
            | "keep-alive"
            | "proxy-authenticate"
            | "proxy-authorization"
            | "te"
            | "trailers"
            | "transfer-encoding"
            | "upgrade"
            | "host"
    )
}

/// Extract host and optional port from a URL string
fn extract_host_from_url(url: &str) -> Option<String> {
    // Parse the URL to extract host
    if let Ok(parsed) = url.parse::<axum::http::Uri>() {
        if let Some(authority) = parsed.authority() {
            return Some(authority.to_string());
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn create_test_route() -> ProxyRoute {
        ProxyRoute {
            plugins: Vec::new(),
            name: None,
            path_pattern: "/api/*".to_string(),
            target: "http://localhost:8081".to_string(),
            strip_prefix: true,
            methods: vec![],
            api_key_selector: None,
            oauth_pool: None,
            headers: HashMap::new(),
            description: Some("Test route".to_string()),
            protocol: ProtocolType::Http,
            auth: RouteAuth::None,
            timeout: None,
        }
    }

    #[test]
    fn test_route_matching() {
        let route = create_test_route();

        assert!(route.matches("/api/users", "GET"));
        assert!(route.matches("/api/users/1", "POST"));
        assert!(route.matches("/api", "GET"));
        assert!(!route.matches("/other/path", "GET"));
    }

    #[test]
    fn test_method_filtering() {
        let route = ProxyRoute {
            methods: vec!["GET".to_string(), "POST".to_string()],
            ..create_test_route()
        };

        assert!(route.matches("/api/users", "GET"));
        assert!(route.matches("/api/users", "POST"));
        assert!(!route.matches("/api/users", "DELETE"));
    }

    #[test]
    fn test_target_url_with_strip_prefix() {
        let route = create_test_route();

        assert_eq!(
            route.get_target_url("/api/users", None),
            "http://localhost:8081/users"
        );
        assert_eq!(
            route.get_target_url("/api/users/1", None),
            "http://localhost:8081/users/1"
        );
        assert_eq!(
            route.get_target_url("/api/users", Some("page=1")),
            "http://localhost:8081/users?page=1"
        );
    }

    #[test]
    fn test_target_url_without_strip_prefix() {
        let route = ProxyRoute {
            strip_prefix: false,
            ..create_test_route()
        };

        assert_eq!(
            route.get_target_url("/api/users", None),
            "http://localhost:8081/api/users"
        );
    }

    #[test]
    fn test_extract_host_from_url() {
        // HTTP URL without port
        assert_eq!(
            extract_host_from_url("http://example.com/path"),
            Some("example.com".to_string())
        );

        // HTTP URL with port
        assert_eq!(
            extract_host_from_url("http://localhost:8080/path"),
            Some("localhost:8080".to_string())
        );

        // HTTPS URL without port
        assert_eq!(
            extract_host_from_url("https://api.example.com/v1/users"),
            Some("api.example.com".to_string())
        );

        // HTTPS URL with port
        assert_eq!(
            extract_host_from_url("https://api.example.com:443/v1/users"),
            Some("api.example.com:443".to_string())
        );

        // Relative path (no authority)
        assert_eq!(extract_host_from_url("/just/a/path"), None);
    }

    #[test]
    fn test_host_header_is_hop_by_hop() {
        // Host header should be considered hop-by-hop so it's not forwarded from client
        assert!(is_hop_by_hop_header("host"));
        assert!(is_hop_by_hop_header("Host"));
        assert!(is_hop_by_hop_header("HOST"));
    }
}
