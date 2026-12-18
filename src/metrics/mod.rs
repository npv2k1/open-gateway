//! Metrics module for Prometheus
//!
//! This module provides metrics collection for the gateway service:
//! - Request count by method, path, and status
//! - Request latency histogram
//! - Active connections gauge
//! - API key usage counter

use prometheus::{
    CounterVec, Encoder, GaugeVec, HistogramOpts, HistogramVec, IntCounter, IntGauge, Opts,
    Registry, TextEncoder,
};
use serde::Serialize;
use std::collections::hash_map::DefaultHasher;
use std::collections::{HashMap, VecDeque};
use std::hash::{Hash, Hasher};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// Number of recent requests kept in memory for the web UI
const RECENT_REQUESTS_CAPACITY: usize = 100;

/// Gateway metrics collector
#[derive(Clone)]
pub struct GatewayMetrics {
    registry: Registry,
    request_counter: CounterVec,
    request_latency: HistogramVec,
    active_connections: GaugeVec,
    api_key_usage_counter: CounterVec,
    llm_requests_counter: CounterVec,
    llm_tokens_counter: CounterVec,
    llm_fallbacks_counter: CounterVec,
    capture_written_total: IntCounter,
    capture_dropped_total: IntCounter,
    trace_dropped_total: IntCounter,
    capture_storage_bytes: IntGauge,
    oauth_refresh_total: CounterVec,
    oauth_connections: GaugeVec,
    // Simple counters for TUI display
    total_requests: Arc<AtomicU64>,
    total_errors: Arc<AtomicU64>,
    // In-memory aggregates for the web UI
    path_stats: Arc<Mutex<HashMap<String, PathStats>>>,
    recent_requests: Arc<Mutex<VecDeque<RecentRequest>>>,
}

/// Aggregated statistics for one method + normalized path
#[derive(Debug, Clone, Default, Serialize)]
pub struct PathStats {
    pub method: String,
    pub path: String,
    pub requests: u64,
    pub errors: u64,
    pub status_2xx: u64,
    pub status_3xx: u64,
    pub status_4xx: u64,
    pub status_5xx: u64,
    pub total_latency_ms: f64,
    pub max_latency_ms: f64,
}

/// A single recently handled request
#[derive(Debug, Clone, Serialize)]
pub struct RecentRequest {
    pub timestamp: String,
    pub method: String,
    pub path: String,
    pub status: u16,
    pub latency_ms: f64,
}

/// Detailed metrics for the web UI
#[derive(Debug, Clone, Serialize)]
pub struct DetailedMetrics {
    pub total_requests: u64,
    pub total_errors: u64,
    pub error_rate: f64,
    pub paths: Vec<PathStats>,
    pub recent_requests: Vec<RecentRequest>,
}

impl GatewayMetrics {
    /// Create a new metrics instance
    pub fn new() -> Self {
        let registry = Registry::new();

        let request_counter = CounterVec::new(
            Opts::new("gateway_requests_total", "Total number of requests"),
            &["method", "path", "status"],
        )
        .expect("Failed to create request counter");

        let request_latency = HistogramVec::new(
            HistogramOpts::new(
                "gateway_request_latency_seconds",
                "Request latency in seconds",
            )
            .buckets(vec![
                0.001, 0.005, 0.01, 0.025, 0.05, 0.1, 0.25, 0.5, 1.0, 2.5, 5.0, 10.0,
            ]),
            &["method", "path"],
        )
        .expect("Failed to create latency histogram");

        let active_connections = GaugeVec::new(
            Opts::new("gateway_active_connections", "Number of active connections"),
            &["route"],
        )
        .expect("Failed to create active connections gauge");

        let api_key_usage_counter = CounterVec::new(
            Opts::new(
                "gateway_api_key_usage_total",
                "Total number of requests per API key",
            ),
            &["api_key", "route"],
        )
        .expect("Failed to create API key usage counter");

        let llm_requests_counter = CounterVec::new(
            Opts::new(
                "gateway_llm_requests_total",
                "Total number of LLM router requests",
            ),
            &["model", "provider", "status"],
        )
        .expect("Failed to create LLM requests counter");

        let llm_tokens_counter = CounterVec::new(
            Opts::new(
                "gateway_llm_tokens_total",
                "Total number of LLM tokens processed",
            ),
            &["model", "provider", "type"],
        )
        .expect("Failed to create LLM tokens counter");

        let llm_fallbacks_counter = CounterVec::new(
            Opts::new(
                "gateway_llm_fallbacks_total",
                "Total number of LLM requests that triggered fallback",
            ),
            &["model", "provider"],
        )
        .expect("Failed to create LLM fallbacks counter");

        let capture_written_total = IntCounter::new(
            "capture_written_total",
            "Total number of full request captures persisted",
        )
        .expect("Failed to create capture_written_total metric");

        let trace_dropped_total = IntCounter::new(
            "request_trace_dropped_total",
            "Total request trace metadata records dropped before persistence",
        )
        .expect("Failed to create request_trace_dropped_total metric");
        registry
            .register(Box::new(trace_dropped_total.clone()))
            .expect("Failed to register request_trace_dropped_total");
        let capture_dropped_total = IntCounter::new(
            "capture_dropped_total",
            "Total number of request captures dropped due to full queue",
        )
        .expect("Failed to create capture_dropped_total metric");

        let capture_storage_bytes = IntGauge::new(
            "capture_storage_bytes",
            "Total compressed capture payload size stored in SQLite",
        )
        .expect("Failed to create capture_storage_bytes metric");

        let oauth_refresh_total = CounterVec::new(
            Opts::new(
                "oauth_refresh_total",
                "Total OAuth token refresh attempts by pool and result",
            ),
            &["pool", "result"],
        )
        .expect("Failed to create oauth_refresh_total metric");

        let oauth_connections = GaugeVec::new(
            Opts::new(
                "oauth_connections",
                "Number of OAuth connections by pool and state",
            ),
            &["pool", "state"],
        )
        .expect("Failed to create oauth_connections metric");

        registry
            .register(Box::new(request_counter.clone()))
            .expect("Failed to register request counter");
        registry
            .register(Box::new(request_latency.clone()))
            .expect("Failed to register latency histogram");
        registry
            .register(Box::new(active_connections.clone()))
            .expect("Failed to register active connections");
        registry
            .register(Box::new(api_key_usage_counter.clone()))
            .expect("Failed to register API key usage counter");
        registry
            .register(Box::new(llm_requests_counter.clone()))
            .expect("Failed to register LLM requests counter");
        registry
            .register(Box::new(llm_tokens_counter.clone()))
            .expect("Failed to register LLM tokens counter");
        registry
            .register(Box::new(llm_fallbacks_counter.clone()))
            .expect("Failed to register LLM fallbacks counter");
        registry
            .register(Box::new(capture_written_total.clone()))
            .expect("Failed to register capture_written_total");
        registry
            .register(Box::new(capture_dropped_total.clone()))
            .expect("Failed to register capture_dropped_total");
        registry
            .register(Box::new(capture_storage_bytes.clone()))
            .expect("Failed to register capture_storage_bytes");
        registry
            .register(Box::new(oauth_refresh_total.clone()))
            .expect("Failed to register oauth_refresh_total");
        registry
            .register(Box::new(oauth_connections.clone()))
            .expect("Failed to register oauth_connections");

        Self {
            registry,
            request_counter,
            request_latency,
            active_connections,
            api_key_usage_counter,
            llm_requests_counter,
            llm_tokens_counter,
            llm_fallbacks_counter,
            capture_written_total,
            capture_dropped_total,
            trace_dropped_total,
            capture_storage_bytes,
            oauth_refresh_total,
            oauth_connections,
            total_requests: Arc::new(AtomicU64::new(0)),
            total_errors: Arc::new(AtomicU64::new(0)),
            path_stats: Arc::new(Mutex::new(HashMap::new())),
            recent_requests: Arc::new(Mutex::new(VecDeque::with_capacity(
                RECENT_REQUESTS_CAPACITY,
            ))),
        }
    }

    pub fn record_capture_written(&self) {
        self.capture_written_total.inc();
    }

    pub(crate) fn record_trace_dropped(&self, count: u64) {
        self.trace_dropped_total.inc_by(count);
    }

    pub fn record_capture_dropped(&self) {
        self.capture_dropped_total.inc();
    }

    pub fn set_capture_storage_bytes(&self, bytes: u64) {
        self.capture_storage_bytes
            .set(bytes.min(i64::MAX as u64) as i64);
    }

    pub fn record_oauth_refresh(&self, pool: &str, result: &str) {
        self.oauth_refresh_total
            .with_label_values(&[pool, result])
            .inc();
    }

    pub fn sync_oauth_connection_counts(&self, counts: &[(String, String, usize)]) {
        self.oauth_connections.reset();
        for (pool, state, count) in counts {
            self.oauth_connections
                .with_label_values(&[pool.as_str(), state.as_str()])
                .set(*count as f64);
        }
    }

    /// Record a request with its status and latency
    pub fn record_request(&self, method: &str, path: &str, status: u16, latency: Duration) {
        let status_str = status.to_string();

        // Normalize path for metrics (to avoid high cardinality)
        let normalized_path = Self::normalize_path(path);

        self.request_counter
            .with_label_values(&[method, &normalized_path, &status_str])
            .inc();

        self.request_latency
            .with_label_values(&[method, &normalized_path])
            .observe(latency.as_secs_f64());

        // Update simple counters
        self.total_requests.fetch_add(1, Ordering::Relaxed);
        if status >= 400 {
            self.total_errors.fetch_add(1, Ordering::Relaxed);
        }

        let latency_ms = latency.as_secs_f64() * 1000.0;

        if let Ok(mut stats) = self.path_stats.lock() {
            let entry = stats
                .entry(format!("{} {}", method, normalized_path))
                .or_insert_with(|| PathStats {
                    method: method.to_string(),
                    path: normalized_path.clone(),
                    ..Default::default()
                });
            entry.requests += 1;
            if status >= 400 {
                entry.errors += 1;
            }
            match status {
                200..=299 => entry.status_2xx += 1,
                300..=399 => entry.status_3xx += 1,
                400..=499 => entry.status_4xx += 1,
                500..=599 => entry.status_5xx += 1,
                _ => {}
            }
            entry.total_latency_ms += latency_ms;
            if latency_ms > entry.max_latency_ms {
                entry.max_latency_ms = latency_ms;
            }
        }

        if let Ok(mut recent) = self.recent_requests.lock() {
            if recent.len() >= RECENT_REQUESTS_CAPACITY {
                recent.pop_front();
            }
            recent.push_back(RecentRequest {
                timestamp: chrono::Utc::now().to_rfc3339(),
                method: method.to_string(),
                path: normalized_path,
                status,
                latency_ms,
            });
        }
    }

    /// Increment active connections for a route
    pub fn inc_active_connections(&self, route: &str) {
        self.active_connections.with_label_values(&[route]).inc();
    }

    /// Decrement active connections for a route
    pub fn dec_active_connections(&self, route: &str) {
        self.active_connections.with_label_values(&[route]).dec();
    }

    /// Record API key usage for a route
    /// Uses a hash of the API key to protect credentials while maintaining observability
    pub fn record_api_key_usage(&self, api_key: &str, route: &str) {
        let api_key_hash = Self::hash_api_key(api_key);
        let normalized_route = Self::normalize_path(route);
        self.api_key_usage_counter
            .with_label_values(&[&api_key_hash, &normalized_route])
            .inc();
    }

    /// Record LLM router request, token counts, and fallback occurrences
    pub fn record_llm_usage(
        &self,
        model: &str,
        provider: &str,
        status: u16,
        prompt_tokens: u64,
        completion_tokens: u64,
        had_fallback: bool,
    ) {
        let status_str = status.to_string();
        self.llm_requests_counter
            .with_label_values(&[model, provider, &status_str])
            .inc();
        if prompt_tokens > 0 {
            self.llm_tokens_counter
                .with_label_values(&[model, provider, "prompt"])
                .inc_by(prompt_tokens as f64);
        }
        if completion_tokens > 0 {
            self.llm_tokens_counter
                .with_label_values(&[model, provider, "completion"])
                .inc_by(completion_tokens as f64);
        }
        if had_fallback {
            self.llm_fallbacks_counter
                .with_label_values(&[model, provider])
                .inc();
        }
    }

    /// Hash an API key to protect credentials in metrics
    /// Returns a string representation of the hash for use in metrics
    ///
    /// Note: Uses DefaultHasher which is fast and suitable for metrics observability.
    /// This is not intended for cryptographic security - the goal is to prevent
    /// accidental exposure of raw API keys in monitoring systems while maintaining
    /// the ability to track usage patterns.
    fn hash_api_key(api_key: &str) -> String {
        let mut hasher = DefaultHasher::new();
        api_key.hash(&mut hasher);
        format!("key_{:x}", hasher.finish())
    }

    /// Get the Prometheus metrics output
    pub fn prometheus_output(&self) -> String {
        let encoder = TextEncoder::new();
        let metric_families = self.registry.gather();
        let mut buffer = Vec::new();
        encoder.encode(&metric_families, &mut buffer).unwrap();
        String::from_utf8(buffer).unwrap()
    }

    /// Get total request count
    pub fn total_requests(&self) -> u64 {
        self.total_requests.load(Ordering::Relaxed)
    }

    /// Get total error count
    pub fn total_errors(&self) -> u64 {
        self.total_errors.load(Ordering::Relaxed)
    }

    /// Get error rate (percentage)
    pub fn error_rate(&self) -> f64 {
        let total = self.total_requests();
        if total == 0 {
            0.0
        } else {
            (self.total_errors() as f64 / total as f64) * 100.0
        }
    }

    /// Normalize path to reduce cardinality
    /// Replace IDs and numbers with placeholders
    fn normalize_path(path: &str) -> String {
        let parts: Vec<&str> = path.split('/').collect();
        let normalized: Vec<String> = parts
            .iter()
            .map(|part| {
                if part.chars().all(|c| c.is_ascii_digit()) && !part.is_empty() {
                    ":id".to_string()
                } else if part.chars().all(|c| c.is_ascii_hexdigit()) && part.len() >= 8 {
                    ":uuid".to_string()
                } else {
                    (*part).to_string()
                }
            })
            .collect();
        normalized.join("/")
    }

    /// Get metrics snapshot for TUI display
    pub fn snapshot(&self) -> MetricsSnapshot {
        MetricsSnapshot {
            total_requests: self.total_requests(),
            total_errors: self.total_errors(),
            error_rate: self.error_rate(),
        }
    }
}

impl GatewayMetrics {
    /// Get detailed metrics (per-path aggregates and recent requests) for the web UI.
    /// Paths are sorted by request count (descending); recent requests are newest first.
    pub fn detailed(&self) -> DetailedMetrics {
        let mut paths: Vec<PathStats> = self
            .path_stats
            .lock()
            .map(|s| s.values().cloned().collect())
            .unwrap_or_default();
        paths.sort_by(|a, b| b.requests.cmp(&a.requests).then(a.path.cmp(&b.path)));

        let recent_requests: Vec<RecentRequest> = self
            .recent_requests
            .lock()
            .map(|r| r.iter().rev().cloned().collect())
            .unwrap_or_default();

        DetailedMetrics {
            total_requests: self.total_requests(),
            total_errors: self.total_errors(),
            error_rate: self.error_rate(),
            paths,
            recent_requests,
        }
    }
}

impl Default for GatewayMetrics {
    fn default() -> Self {
        Self::new()
    }
}

/// A snapshot of metrics for display
#[derive(Debug, Clone)]
pub struct MetricsSnapshot {
    pub total_requests: u64,
    pub total_errors: u64,
    pub error_rate: f64,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_metrics_creation() {
        let metrics = GatewayMetrics::new();
        assert_eq!(metrics.total_requests(), 0);
        assert_eq!(metrics.total_errors(), 0);
    }

    #[test]
    fn test_record_request() {
        let metrics = GatewayMetrics::new();

        metrics.record_request("GET", "/api/users", 200, Duration::from_millis(10));
        assert_eq!(metrics.total_requests(), 1);
        assert_eq!(metrics.total_errors(), 0);

        metrics.record_request("POST", "/api/users", 500, Duration::from_millis(50));
        assert_eq!(metrics.total_requests(), 2);
        assert_eq!(metrics.total_errors(), 1);
    }

    #[test]
    fn test_error_rate() {
        let metrics = GatewayMetrics::new();

        // No requests
        assert_eq!(metrics.error_rate(), 0.0);

        // Add requests
        metrics.record_request("GET", "/", 200, Duration::from_millis(1));
        metrics.record_request("GET", "/", 200, Duration::from_millis(1));
        metrics.record_request("GET", "/", 500, Duration::from_millis(1));
        metrics.record_request("GET", "/", 404, Duration::from_millis(1));

        // 2 errors out of 4 requests = 50%
        assert!((metrics.error_rate() - 50.0).abs() < 0.01);
    }

    #[test]
    fn test_normalize_path() {
        assert_eq!(
            GatewayMetrics::normalize_path("/api/users/123"),
            "/api/users/:id"
        );
        assert_eq!(
            GatewayMetrics::normalize_path("/api/users/abc123def456"),
            "/api/users/:uuid"
        );
        assert_eq!(GatewayMetrics::normalize_path("/api/users"), "/api/users");
    }

    #[test]
    fn test_prometheus_output() {
        let metrics = GatewayMetrics::new();
        metrics.record_request("GET", "/api/test", 200, Duration::from_millis(10));

        let output = metrics.prometheus_output();
        assert!(output.contains("gateway_requests_total"));
        assert!(output.contains("gateway_request_latency_seconds"));
    }

    #[test]
    fn test_api_key_usage_counter() {
        let metrics = GatewayMetrics::new();

        // Record some API key usages
        metrics.record_api_key_usage("key1", "/api/v1");
        metrics.record_api_key_usage("key1", "/api/v1");
        metrics.record_api_key_usage("key2", "/api/v1");
        metrics.record_api_key_usage("key1", "/api/v2");

        let output = metrics.prometheus_output();
        assert!(output.contains("gateway_api_key_usage_total"));
        // Check that hashed keys are recorded (not raw keys)
        assert!(!output.contains("api_key=\"key1\""));
        assert!(!output.contains("api_key=\"key2\""));
        // Check that hashed versions exist
        assert!(output.contains("api_key=\"key_"));
    }

    #[test]
    fn test_hash_api_key() {
        // Test that the same key produces the same hash
        let hash1 = GatewayMetrics::hash_api_key("test-key");
        let hash2 = GatewayMetrics::hash_api_key("test-key");
        assert_eq!(hash1, hash2);

        // Test that different keys produce different hashes
        let hash3 = GatewayMetrics::hash_api_key("different-key");
        assert_ne!(hash1, hash3);

        // Test that hash format is correct
        assert!(hash1.starts_with("key_"));
    }

    #[test]
    fn test_detailed_metrics() {
        let metrics = GatewayMetrics::new();
        metrics.record_request("GET", "/api/users/1", 200, Duration::from_millis(10));
        metrics.record_request("GET", "/api/users/2", 503, Duration::from_millis(30));
        metrics.record_request("POST", "/api/users", 201, Duration::from_millis(5));

        let detailed = metrics.detailed();
        assert_eq!(detailed.total_requests, 3);
        assert_eq!(detailed.total_errors, 1);
        assert_eq!(detailed.paths.len(), 2);

        let users = &detailed.paths[0];
        assert_eq!(users.method, "GET");
        assert_eq!(users.path, "/api/users/:id");
        assert_eq!(users.requests, 2);
        assert_eq!(users.errors, 1);
        assert_eq!(users.status_2xx, 1);
        assert_eq!(users.status_5xx, 1);
        assert!(users.max_latency_ms >= 30.0);

        // Newest first
        assert_eq!(detailed.recent_requests.len(), 3);
        assert_eq!(detailed.recent_requests[0].method, "POST");
    }

    #[test]
    fn test_recent_requests_capacity() {
        let metrics = GatewayMetrics::new();
        for _ in 0..(RECENT_REQUESTS_CAPACITY + 20) {
            metrics.record_request("GET", "/", 200, Duration::from_millis(1));
        }
        assert_eq!(
            metrics.detailed().recent_requests.len(),
            RECENT_REQUESTS_CAPACITY
        );
    }
}
