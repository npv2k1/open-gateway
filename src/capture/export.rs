//! Export captured requests to JSON, curl (`$OPEN_GATEWAY_KEY`), HAR 1.2, and JSONL.

use crate::storage::captures::CaptureDetail;
use serde_json::{json, Value};

pub fn export_json(detail: &CaptureDetail) -> String {
    serde_json::to_string_pretty(detail).unwrap_or_else(|_| "{}".to_string())
}

pub fn export_jsonl(items: &[CaptureDetail]) -> String {
    let mut out = String::new();
    for item in items {
        if let Ok(line) = serde_json::to_string(item) {
            out.push_str(&line);
            out.push('\n');
        }
    }
    out
}

fn shell_single_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', "'\\''"))
}

/// Build a reproducible `curl` command from the client ingress request.
/// Replaces credentials with `$OPEN_GATEWAY_KEY` and never emits upstream keys.
pub fn export_curl(detail: &CaptureDetail, base_url: &str) -> String {
    let ingress_req = detail.parts.iter().find(|p| p.kind == "ingress_request");

    let Some(req) = ingress_req else {
        return format!(
            "curl -X POST '{}/chat/completions' \\\n  -H 'Authorization: Bearer '\"$OPEN_GATEWAY_KEY\"''",
            base_url.trim_end_matches('/')
        );
    };

    // Stored headers or synthetic ingress path live in `provider`/`model` or headers:
    // `ingress_request.provider` holds HTTP method (default POST), `ingress_request.model` holds path.
    let method = req.provider.as_deref().unwrap_or("POST");
    let raw_path = req.model.as_deref().unwrap_or("/v1/chat/completions");
    let full_url = if raw_path.starts_with("http://") || raw_path.starts_with("https://") {
        raw_path.to_string()
    } else {
        format!("{}{}", base_url.trim_end_matches('/'), raw_path)
    };

    let mut lines = vec![format!(
        "curl -X {} {}",
        method,
        shell_single_quote(&full_url)
    )];
    lines.push("  -H \"Authorization: Bearer $OPEN_GATEWAY_KEY\"".to_string());

    let mut has_ct = false;
    if let Some(obj) = req.headers.as_object() {
        for (k, v) in obj {
            let low = k.to_ascii_lowercase();
            if matches!(
                low.as_str(),
                "authorization"
                    | "x-api-key"
                    | "api-key"
                    | "x-goog-api-key"
                    | "cookie"
                    | "host"
                    | "content-length"
                    | "proxy-authorization"
                    | "x-auth-token"
            ) {
                continue;
            }
            if low == "content-type" {
                has_ct = true;
            }
            if let Some(val) = v.as_str() {
                if val == "[REDACTED]" {
                    continue;
                }
                lines.push(format!(
                    "  -H {}",
                    shell_single_quote(&format!("{}: {}", k, val))
                ));
            }
        }
    }
    if !has_ct && !req.body.trim().is_empty() {
        lines.push(format!(
            "  -H {}",
            shell_single_quote(&format!("Content-Type: {}", req.body_mime))
        ));
    }

    if !req.body.is_empty() {
        lines.push(format!("  --data-raw {}", shell_single_quote(&req.body)));
    }

    lines.join(" \\\n")
}

/// Export a captured request + attempts as HAR 1.2 JSON.
pub fn export_har(detail: &CaptureDetail, base_url: &str) -> Value {
    let ingress_req = detail.parts.iter().find(|p| p.kind == "ingress_request");
    let ingress_resp = detail.parts.iter().find(|p| p.kind == "ingress_response");

    let req_headers: Vec<Value> = ingress_req
        .and_then(|r| r.headers.as_object())
        .map(|m| {
            m.iter()
                .map(|(k, v)| json!({ "name": k, "value": v.as_str().unwrap_or("") }))
                .collect()
        })
        .unwrap_or_default();

    let resp_headers: Vec<Value> = ingress_resp
        .and_then(|r| r.headers.as_object())
        .map(|m| {
            m.iter()
                .map(|(k, v)| json!({ "name": k, "value": v.as_str().unwrap_or("") }))
                .collect()
        })
        .unwrap_or_default();

    let method = ingress_req
        .and_then(|r| r.provider.as_deref())
        .unwrap_or("POST");
    let path = ingress_req.and_then(|r| r.model.as_deref()).unwrap_or("/");
    let url = format!("{}{}", base_url.trim_end_matches('/'), path);

    json!({
        "log": {
            "version": "1.2",
            "creator": { "name": "open-gateway", "version": env!("CARGO_PKG_VERSION") },
            "entries": [{
                "startedDateTime": detail.summary.created_at,
                "time": detail.summary.latency_ms,
                "request": {
                    "method": method,
                    "url": url,
                    "httpVersion": "HTTP/1.1",
                    "headers": req_headers,
                    "queryString": [],
                    "headersSize": -1,
                    "bodySize": ingress_req.map(|r| r.body.len() as i64).unwrap_or(0),
                    "postData": {
                        "mimeType": ingress_req.map(|r| r.body_mime.as_str()).unwrap_or("application/json"),
                        "text": ingress_req.map(|r| r.body.as_str()).unwrap_or(""),
                    }
                },
                "response": {
                    "status": detail.summary.status,
                    "statusText": "",
                    "httpVersion": "HTTP/1.1",
                    "headers": resp_headers,
                    "content": {
                        "size": ingress_resp.map(|r| r.body.len() as i64).unwrap_or(0),
                        "mimeType": ingress_resp.map(|r| r.body_mime.as_str()).unwrap_or("application/json"),
                        "text": ingress_resp.map(|r| r.body.as_str()).unwrap_or(""),
                    },
                    "redirectURL": "",
                    "headersSize": -1,
                    "bodySize": ingress_resp.map(|r| r.body.len() as i64).unwrap_or(0),
                },
                "cache": {},
                "timings": { "send": 0, "wait": detail.summary.latency_ms, "receive": 0 },
                "_openGateway": {
                    "capture_id": detail.summary.id,
                    "request_id": detail.summary.request_id,
                    "gateway": detail.summary.gateway,
                    "combo": detail.summary.combo,
                    "fallback_count": detail.summary.fallback_count,
                }
            }]
        }
    })
}
