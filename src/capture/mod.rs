//! Opt-in non-blocking request/response & upstream attempt capture engine.

pub mod export;
pub mod redact;

use crate::config::{CaptureConfig, CaptureRuleConfig};
use crate::metrics::GatewayMetrics;
use crate::storage::captures::{CapturePartRecord, CaptureRecordInput, CaptureSummary};
use crate::storage::Storage;
use axum::http::HeaderMap;
use serde::{Deserialize, Serialize};
use std::sync::{Arc, Mutex, RwLock};
use tokio::sync::mpsc;
use tracing::warn;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CaptureSession {
    pub id: String,
    pub created_at: String,
    pub expires_at: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gateway: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub combo: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub vk: Option<String>,
    pub duration_minutes: u64,
    pub max_requests: usize,
    pub captured_requests: usize,
    pub include_stream_chunks: bool,
    pub include_binary: bool,
}

impl CaptureSession {
    pub fn is_active(&self) -> bool {
        if self.captured_requests >= self.max_requests {
            return false;
        }
        chrono::DateTime::parse_from_rfc3339(&self.expires_at)
            .map(|dt| chrono::Utc::now() < dt.with_timezone(&chrono::Utc))
            .unwrap_or(false)
    }

    pub fn matches_start(&self, gateway: &str, combo: &str, vk_id: Option<&str>) -> bool {
        if !self.is_active() {
            return false;
        }
        if let Some(ref g) = self.gateway {
            if !g.is_empty() && g != gateway {
                return false;
            }
        }
        if let Some(ref c) = self.combo {
            if !c.is_empty() && c != combo {
                return false;
            }
        }
        if let Some(ref v) = self.vk {
            if !v.is_empty() && vk_id != Some(v.as_str()) {
                return false;
            }
        }
        true
    }
}

#[derive(Debug, Clone, Deserialize)]
pub struct CreateCaptureSessionRequest {
    #[serde(default)]
    pub gateway: Option<String>,
    #[serde(default)]
    pub combo: Option<String>,
    #[serde(default)]
    pub vk: Option<String>,
    #[serde(default = "default_session_duration")]
    pub duration_minutes: u64,
    #[serde(default = "default_session_max_requests")]
    pub max_requests: usize,
    #[serde(default)]
    pub include_stream_chunks: bool,
    #[serde(default)]
    pub include_binary: bool,
}

fn default_session_duration() -> u64 {
    15
}

fn default_session_max_requests() -> usize {
    100
}

#[derive(Debug, Clone)]
struct PendingPart {
    seq: i64,
    kind: String,
    attempt_no: u32,
    provider: Option<String>,
    model: Option<String>,
    status: Option<u16>,
    headers_json: String,
    raw_body: Vec<u8>,
    body_mime: String,
}

#[derive(Debug, Clone)]
struct CaptureDecision {
    session_id: Option<String>,
    matched_rule: Option<CaptureRuleConfig>,
    force_header: bool,
    vk_policy: String,
    include_stream_chunks: bool,
    include_binary: bool,
    global_only_errors: bool,
}

impl CaptureDecision {
    pub fn should_record_parts(&self) -> bool {
        if self.vk_policy == "never" {
            return false;
        }
        self.session_id.is_some()
            || self.force_header
            || self.vk_policy == "always"
            || self.matched_rule.is_some()
    }
}

#[derive(Debug, Clone)]
pub struct CaptureCollector {
    request_id: String,
    gateway: String,
    combo: String,
    virtual_key_id: Option<String>,
    traffic_type: String,
    split_parent_id: Option<String>,
    decision: CaptureDecision,
    config: CaptureConfig,
    next_seq: i64,
    parts: Vec<PendingPart>,
}

impl CaptureCollector {
    pub fn is_active(&self) -> bool {
        self.decision.should_record_parts()
    }

    pub fn with_traffic_type(mut self, traffic_type: impl Into<String>) -> Self {
        self.traffic_type = traffic_type.into();
        self
    }

    pub fn set_traffic_type(&mut self, traffic_type: impl Into<String>) {
        self.traffic_type = traffic_type.into();
    }

    pub fn include_stream_chunks(&self) -> bool {
        self.decision.include_stream_chunks
    }

    pub fn include_binary(&self) -> bool {
        self.decision.include_binary
    }

    pub fn is_force_header(&self) -> bool {
        self.decision.force_header
    }

    pub fn max_body_bytes(&self) -> usize {
        self.config.max_body_kb.max(1).saturating_mul(1024)
    }

    pub fn redact_headers_config(&self) -> &[String] {
        &self.config.redact_headers
    }

    #[allow(clippy::too_many_arguments)]
    pub fn record_custom_part(
        &mut self,
        kind: &str,
        attempt_no: u32,
        provider: Option<&str>,
        model: Option<&str>,
        status: Option<u16>,
        headers_json: String,
        raw_body: &[u8],
        mime: &str,
    ) {
        if !self.is_active() {
            return;
        }
        let seq = self.alloc_seq();
        self.parts.push(PendingPart {
            seq,
            kind: kind.to_string(),
            attempt_no,
            provider: provider.map(str::to_string),
            model: model.map(str::to_string),
            status,
            headers_json,
            raw_body: raw_body.to_vec(),
            body_mime: mime.to_string(),
        });
    }

    pub fn record_ingress_request(
        &mut self,
        method: &str,
        path: &str,
        headers: &HeaderMap,
        raw_body: &[u8],
        mime: &str,
    ) {
        if !self.is_active() {
            return;
        }
        let seq = self.alloc_seq();
        let safe_path = redact::redact_path_and_query(path);
        let headers_json =
            redact::header_map_to_redacted_json(headers, &self.config.redact_headers);
        self.parts.push(PendingPart {
            seq,
            kind: "ingress_request".to_string(),
            attempt_no: 0,
            provider: Some(method.to_string()),
            model: Some(safe_path),
            status: None,
            headers_json,
            raw_body: raw_body.to_vec(),
            body_mime: mime.to_string(),
        });
    }

    pub fn record_attempt_request(
        &mut self,
        attempt_no: u32,
        provider: &str,
        model: &str,
        url: &str,
        headers_json: String,
        raw_body: &[u8],
        mime: &str,
    ) {
        if !self.is_active() {
            return;
        }
        let seq = self.alloc_seq();
        let safe_url = redact::redact_url(url);
        let mut hdr_val: serde_json::Value =
            serde_json::from_str(&headers_json).unwrap_or_else(|_| serde_json::json!({}));
        if let Some(obj) = hdr_val.as_object_mut() {
            obj.insert("_upstream_url".to_string(), serde_json::json!(safe_url));
        }
        let red = match &hdr_val {
            serde_json::Value::Object(m) => {
                let pairs = m
                    .iter()
                    .filter_map(|(k, v)| v.as_str().map(|s| (k.as_str(), s)));
                serde_json::to_string(&redact::redact_headers(pairs, &self.config.redact_headers))
                    .unwrap_or_else(|_| "{}".to_string())
            }
            _ => "{}".to_string(),
        };
        self.parts.push(PendingPart {
            seq,
            kind: "attempt_request".to_string(),
            attempt_no,
            provider: Some(provider.to_string()),
            model: Some(model.to_string()),
            status: None,
            headers_json: red,
            raw_body: raw_body.to_vec(),
            body_mime: mime.to_string(),
        });
    }

    pub fn record_attempt_response(
        &mut self,
        attempt_no: u32,
        provider: &str,
        model: &str,
        status: Option<u16>,
        headers_json: String,
        raw_body: &[u8],
        mime: &str,
    ) {
        if !self.is_active() {
            return;
        }
        let seq = self.alloc_seq();
        self.parts.push(PendingPart {
            seq,
            kind: "attempt_response".to_string(),
            attempt_no,
            provider: Some(provider.to_string()),
            model: Some(model.to_string()),
            status,
            headers_json,
            raw_body: raw_body.to_vec(),
            body_mime: mime.to_string(),
        });
    }

    pub fn record_stream_chunks(
        &mut self,
        attempt_no: u32,
        provider: &str,
        model: &str,
        raw_chunks: &[u8],
    ) {
        if !self.is_active() || !self.decision.include_stream_chunks || raw_chunks.is_empty() {
            return;
        }
        let seq = self.alloc_seq();
        self.parts.push(PendingPart {
            seq,
            kind: "stream_chunks".to_string(),
            attempt_no,
            provider: Some(provider.to_string()),
            model: Some(model.to_string()),
            status: None,
            headers_json: "{}".to_string(),
            raw_body: raw_chunks.to_vec(),
            body_mime: "text/event-stream".to_string(),
        });
    }

    pub fn record_ingress_response(
        &mut self,
        status: u16,
        headers: &HeaderMap,
        raw_body: &[u8],
        mime: &str,
    ) {
        if !self.is_active() {
            return;
        }
        let seq = self.alloc_seq();
        let headers_json =
            redact::header_map_to_redacted_json(headers, &self.config.redact_headers);
        self.parts.push(PendingPart {
            seq,
            kind: "ingress_response".to_string(),
            attempt_no: 0,
            provider: None,
            model: None,
            status: Some(status),
            headers_json,
            raw_body: raw_body.to_vec(),
            body_mime: mime.to_string(),
        });
    }

    pub fn finish(
        self,
        service: &CaptureService,
        status: u16,
        latency_ms: f64,
        fallback_count: u32,
    ) -> Option<String> {
        if !self.is_active() {
            return None;
        }
        if !service.should_commit(&self.decision, status, fallback_count) {
            return None;
        }

        let capture_id = format!("cap_{}", uuid::Uuid::new_v4().simple());
        let mut any_truncated = false;
        let mut approx_bytes = 0u64;
        let mut parts = Vec::with_capacity(self.parts.len());

        for p in self.parts {
            let (redacted_body, effective_mime, truncated) = redact::redact_and_bound_body(
                &p.raw_body,
                &p.body_mime,
                &self.config,
                self.decision.include_binary,
            );
            any_truncated |= truncated;
            approx_bytes += redacted_body.len() as u64;
            parts.push(CapturePartRecord {
                seq: p.seq,
                kind: p.kind,
                attempt_no: p.attempt_no,
                provider: p.provider,
                model: p.model,
                status: p.status,
                headers_json: p.headers_json,
                body_bytes: redacted_body,
                body_mime: effective_mime,
                truncated,
            });
        }

        let attempt_count = parts.iter().filter(|p| p.kind == "attempt_request").count() as u32;

        let input = CaptureRecordInput {
            summary: CaptureSummary {
                id: capture_id.clone(),
                request_id: self.request_id,
                created_at: chrono::Utc::now().to_rfc3339(),
                gateway: self.gateway,
                combo: self.combo,
                virtual_key_id: self.virtual_key_id,
                status,
                latency_ms,
                fallback_count,
                size_bytes: approx_bytes,
                truncated: any_truncated,
                session_id: self.decision.session_id,
                attempt_count,
                traffic_type: self.traffic_type,
                split_parent_id: self.split_parent_id,
            },
            parts,
        };

        if service.try_enqueue(input) {
            Some(capture_id)
        } else {
            None
        }
    }

    fn alloc_seq(&mut self) -> i64 {
        let s = self.next_seq;
        self.next_seq += 1;
        s
    }
}

pub struct CaptureService {
    config: RwLock<CaptureConfig>,
    storage: Arc<Storage>,
    metrics: Arc<GatewayMetrics>,
    sessions: Mutex<Vec<CaptureSession>>,
    tx: Mutex<mpsc::Sender<CaptureRecordInput>>,
    #[cfg(test)]
    _marker: (),
}

impl CaptureService {
    pub fn new(
        config: CaptureConfig,
        storage: Arc<Storage>,
        metrics: Arc<GatewayMetrics>,
    ) -> Arc<Self> {
        let queue_size = config.queue_size.max(1);
        let (tx, rx) = mpsc::channel::<CaptureRecordInput>(queue_size);
        let svc = Arc::new(Self {
            config: RwLock::new(config),
            storage,
            metrics,
            sessions: Mutex::new(Vec::new()),
            tx: Mutex::new(tx),
            #[cfg(test)]
            _marker: (),
        });

        Self::spawn_worker(&svc, rx);
        Self::spawn_cleanup_loop(&svc);
        svc
    }

    /// Create a CaptureService using an external channel without spawning the worker (for queue-full tests).
    pub fn new_with_manual_queue(
        config: CaptureConfig,
        storage: Arc<Storage>,
        metrics: Arc<GatewayMetrics>,
    ) -> (Arc<Self>, mpsc::Receiver<CaptureRecordInput>) {
        let queue_size = config.queue_size.max(1);
        let (tx, rx) = mpsc::channel::<CaptureRecordInput>(queue_size);
        let svc = Arc::new(Self {
            config: RwLock::new(config),
            storage,
            metrics,
            sessions: Mutex::new(Vec::new()),
            tx: Mutex::new(tx),
            #[cfg(test)]
            _marker: (),
        });
        (svc, rx)
    }

    fn spawn_worker(svc: &Arc<Self>, mut rx: mpsc::Receiver<CaptureRecordInput>) {
        let storage = svc.storage.clone();
        let metrics = svc.metrics.clone();
        if tokio::runtime::Handle::try_current().is_err() {
            return;
        }
        tokio::spawn(async move {
            let mut batch = Vec::with_capacity(32);
            loop {
                let Some(first) = rx.recv().await else {
                    break;
                };
                batch.push(first);
                while batch.len() < 32 {
                    match rx.try_recv() {
                        Ok(item) => batch.push(item),
                        Err(_) => break,
                    }
                }
                let drained = std::mem::take(&mut batch);
                let count = drained.len();
                match storage.insert_capture_batch(&drained) {
                    Ok(total_bytes) => {
                        for _ in 0..count {
                            metrics.record_capture_written();
                        }
                        metrics.set_capture_storage_bytes(total_bytes);
                    }
                    Err(e) => {
                        warn!(error = %e, "Failed to persist capture batch");
                    }
                }
            }
        });
    }

    fn spawn_cleanup_loop(svc: &Arc<Self>) {
        if tokio::runtime::Handle::try_current().is_err() {
            return;
        }
        let weak = Arc::downgrade(svc);
        tokio::spawn(async move {
            let mut interval = tokio::time::interval(std::time::Duration::from_secs(3600));
            interval.tick().await;
            loop {
                interval.tick().await;
                if !crate::pg::ops_b::is_leader() {
                    continue;
                }
                let Some(service) = weak.upgrade() else {
                    break;
                };
                let _ = service.run_cleanup();
            }
        });
    }

    pub fn update_config(&self, next: CaptureConfig) {
        let mut replace_queue = false;
        if let Ok(mut guard) = self.config.write() {
            replace_queue = guard.queue_size != next.queue_size;
            *guard = next.clone();
        }
        if replace_queue {
            let (tx, rx) = mpsc::channel::<CaptureRecordInput>(next.queue_size.max(1));
            if let Ok(mut tx_guard) = self.tx.lock() {
                *tx_guard = tx;
            }
            if tokio::runtime::Handle::try_current().is_ok() {
                let storage = self.storage.clone();
                let metrics = self.metrics.clone();
                tokio::spawn(async move {
                    let mut rx = rx;
                    let mut batch = Vec::with_capacity(32);
                    while let Some(first) = rx.recv().await {
                        batch.push(first);
                        while batch.len() < 32 {
                            match rx.try_recv() {
                                Ok(item) => batch.push(item),
                                Err(_) => break,
                            }
                        }
                        let drained = std::mem::take(&mut batch);
                        let count = drained.len();
                        if let Ok(total_bytes) = storage.insert_capture_batch(&drained) {
                            for _ in 0..count {
                                metrics.record_capture_written();
                            }
                            metrics.set_capture_storage_bytes(total_bytes);
                        }
                    }
                });
            }
        }
    }

    pub fn config(&self) -> CaptureConfig {
        self.config.read().map(|c| c.clone()).unwrap_or_default()
    }

    pub fn try_enqueue(&self, input: CaptureRecordInput) -> bool {
        let sender = match self.tx.lock() {
            Ok(g) => g.clone(),
            Err(_) => return false,
        };
        match sender.try_send(input) {
            Ok(()) => true,
            Err(_) => {
                self.metrics.record_capture_dropped();
                false
            }
        }
    }

    pub fn run_cleanup(&self) -> anyhow::Result<usize> {
        let cfg = self.config();
        let (deleted, total_bytes) = self
            .storage
            .cleanup_captures(cfg.retention_days, cfg.max_storage_mb)?;
        self.metrics.set_capture_storage_bytes(total_bytes);
        if let Ok(mut guard) = self.sessions.lock() {
            guard.retain(|s| s.is_active());
        }
        Ok(deleted)
    }

    pub fn list_sessions(&self) -> Vec<CaptureSession> {
        let mut guard = self.sessions.lock().unwrap_or_else(|e| e.into_inner());
        guard.retain(|s| s.is_active());
        guard.clone()
    }

    pub fn active_session_count(&self) -> usize {
        self.list_sessions().len()
    }

    pub fn is_capturing(&self) -> bool {
        self.config().enabled || self.active_session_count() > 0
    }

    pub fn create_session(
        &self,
        req: CreateCaptureSessionRequest,
    ) -> anyhow::Result<CaptureSession> {
        if req.duration_minutes == 0 || req.duration_minutes > 60 {
            anyhow::bail!("duration_minutes must be between 1 and 60");
        }
        if req.max_requests == 0 {
            anyhow::bail!("max_requests must be >= 1");
        }
        let now = chrono::Utc::now();
        let expires = now + chrono::Duration::minutes(req.duration_minutes as i64);
        let session = CaptureSession {
            id: format!("csess_{}", uuid::Uuid::new_v4().simple()),
            created_at: now.to_rfc3339(),
            expires_at: expires.to_rfc3339(),
            gateway: req.gateway.filter(|s| !s.trim().is_empty()),
            combo: req.combo.filter(|s| !s.trim().is_empty()),
            vk: req.vk.filter(|s| !s.trim().is_empty()),
            duration_minutes: req.duration_minutes,
            max_requests: req.max_requests,
            captured_requests: 0,
            include_stream_chunks: req.include_stream_chunks,
            include_binary: req.include_binary,
        };
        let mut guard = self.sessions.lock().unwrap_or_else(|e| e.into_inner());
        guard.retain(|s| s.is_active());
        guard.push(session.clone());
        Ok(session)
    }

    pub fn delete_session(&self, id: &str) -> bool {
        let mut guard = self.sessions.lock().unwrap_or_else(|e| e.into_inner());
        let before = guard.len();
        guard.retain(|s| s.id != id);
        guard.len() < before
    }

    pub fn begin_request(
        &self,
        request_id: &str,
        gateway: &str,
        combo: &str,
        virtual_key_id: Option<&str>,
        vk_capture_policy: Option<&str>,
        headers: &HeaderMap,
    ) -> CaptureCollector {
        let cfg = self.config();
        let vk_policy = vk_capture_policy.unwrap_or("allow").to_ascii_lowercase();
        let is_replay = headers
            .get("x-og-replay")
            .and_then(|v| v.to_str().ok())
            .is_some_and(|v| v == "1" || v.eq_ignore_ascii_case("true"));
        let force_header = headers
            .get("x-og-capture")
            .and_then(|v| v.to_str().ok())
            .is_some_and(|v| v == "1" || v.eq_ignore_ascii_case("true"));

        if vk_policy == "never"
            || (is_replay && !force_header)
            || crate::arena::is_arena_request(request_id)
        {
            return CaptureCollector {
                request_id: request_id.to_string(),
                gateway: gateway.to_string(),
                combo: combo.to_string(),
                virtual_key_id: virtual_key_id.map(str::to_string),
                traffic_type: String::new(),
                split_parent_id: None,
                decision: CaptureDecision {
                    session_id: None,
                    matched_rule: None,
                    force_header: false,
                    vk_policy: "never".to_string(),
                    include_stream_chunks: false,
                    include_binary: false,
                    global_only_errors: false,
                },
                config: cfg,
                next_seq: 1,
                parts: Vec::new(),
            };
        }

        let active_session = {
            let mut guard = self.sessions.lock().unwrap_or_else(|e| e.into_inner());
            guard.retain(|s| s.is_active());
            guard
                .iter()
                .find(|s| s.matches_start(gateway, combo, virtual_key_id))
                .cloned()
        };

        let matched_rule = if cfg.enabled {
            if cfg.rules.is_empty() {
                Some(CaptureRuleConfig {
                    gateway: None,
                    combo: None,
                    virtual_key: None,
                    sample_rate: 1.0,
                    status: None,
                    only_errors: cfg.only_errors,
                    include_stream_chunks: cfg.include_stream_chunks,
                    include_binary: cfg.include_binary,
                })
            } else {
                cfg.rules
                    .iter()
                    .find(|r| rule_matches_start(r, gateway, combo, virtual_key_id))
                    .cloned()
            }
        } else {
            None
        };

        let include_stream_chunks = (cfg.enabled && cfg.include_stream_chunks)
            || active_session
                .as_ref()
                .map(|s| s.include_stream_chunks)
                .unwrap_or(false)
            || matched_rule
                .as_ref()
                .map(|r| r.include_stream_chunks)
                .unwrap_or(false);
        let include_binary = (cfg.enabled && cfg.include_binary)
            || active_session
                .as_ref()
                .map(|s| s.include_binary)
                .unwrap_or(false)
            || matched_rule
                .as_ref()
                .map(|r| r.include_binary)
                .unwrap_or(false);

        CaptureCollector {
            request_id: request_id.to_string(),
            gateway: gateway.to_string(),
            combo: combo.to_string(),
            virtual_key_id: virtual_key_id.map(str::to_string),
            traffic_type: String::new(),
            split_parent_id: crate::llm::split::parent_id(request_id)
                .or_else(|| crate::llm::mcp_tool_loop::parent_id(request_id))
                .or_else(|| crate::llm::json_guard::parent_id(request_id))
                .map(str::to_owned),
            decision: CaptureDecision {
                session_id: active_session.map(|s| s.id),
                matched_rule,
                force_header,
                vk_policy,
                include_stream_chunks,
                include_binary,
                global_only_errors: cfg.enabled && cfg.only_errors,
            },
            config: cfg,
            next_seq: 1,
            parts: Vec::new(),
        }
    }

    fn should_commit(&self, decision: &CaptureDecision, status: u16, fallback_count: u32) -> bool {
        if decision.vk_policy == "never" {
            return false;
        }
        if let Some(ref sess_id) = decision.session_id {
            let mut guard = self.sessions.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(sess) = guard.iter_mut().find(|s| &s.id == sess_id && s.is_active()) {
                sess.captured_requests += 1;
                return true;
            }
        }
        if decision.force_header || decision.vk_policy == "always" {
            return true;
        }
        let Some(ref rule) = decision.matched_rule else {
            return false;
        };
        if (rule.only_errors || decision.global_only_errors) && status < 400 && fallback_count == 0
        {
            return false;
        }
        if let Some(ref st) = rule.status {
            if !status_matches(st, status) {
                return false;
            }
        }
        if rule.sample_rate <= 0.0 {
            return false;
        }
        if rule.sample_rate < 1.0 && rand::random::<f64>() > rule.sample_rate {
            return false;
        }
        true
    }
}

fn rule_matches_start(
    rule: &CaptureRuleConfig,
    gateway: &str,
    combo: &str,
    vk_id: Option<&str>,
) -> bool {
    if rule.sample_rate <= 0.0 {
        return false;
    }
    if let Some(ref g) = rule.gateway {
        if !g.trim().is_empty() && g.trim() != gateway {
            return false;
        }
    }
    if let Some(ref c) = rule.combo {
        if !c.trim().is_empty() && c.trim() != combo {
            return false;
        }
    }
    if let Some(ref v) = rule.virtual_key {
        if !v.trim().is_empty() && vk_id != Some(v.trim()) {
            return false;
        }
    }
    true
}

fn status_matches(pattern: &str, status: u16) -> bool {
    let p = pattern.trim();
    if p.is_empty() {
        return true;
    }
    match p {
        "2xx" => (200..300).contains(&status),
        "3xx" => (300..400).contains(&status),
        "4xx" => (400..500).contains(&status),
        "5xx" => status >= 500,
        "errors" => status >= 400,
        other => other.parse::<u16>().map(|c| c == status).unwrap_or(false),
    }
}
