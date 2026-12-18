//! Body & header redaction, JSONPath masking, pattern scrubbing, and binary metadata summaries.

use crate::config::CaptureConfig;
use regex::Regex;
use serde_json::{json, Map, Value};
use sha2::{Digest, Sha256};
use std::collections::HashSet;
use std::sync::OnceLock;

pub const MANDATORY_SECRET_HEADERS: &[&str] = &[
    "authorization",
    "proxy-authorization",
    "x-api-key",
    "api-key",
    "x-goog-api-key",
    "cookie",
    "set-cookie",
    "x-auth-token",
];

fn email_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"(?i)\b[a-z0-9._%+\-]+@[a-z0-9.\-]+\.[a-z]{2,}\b").expect("valid email regex")
    })
}

fn phone_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"(?:\+?\d{1,3}[\s.\-]?)?\(?\d{3}\)?[\s.\-]?\d{3}[\s.\-]?\d{4}\b")
            .expect("valid phone regex")
    })
}

fn card_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"\b(?:\d[ \-]*?){13,19}\b").expect("valid card regex"))
}

/// Redact headers unconditionally including mandatory credential headers + configured headers.
/// Mask secret-bearing query parameters in upstream URLs (e.g. `?key=...`, `?api_key=...`, `?token=...`).
pub fn redact_url(raw: &str) -> String {
    let Ok(mut url) = reqwest::Url::parse(raw) else {
        return raw.to_string();
    };
    let pairs: Vec<(String, String)> = url
        .query_pairs()
        .map(|(k, v)| (k.into_owned(), v.into_owned()))
        .collect();
    if pairs.is_empty() {
        return raw.to_string();
    }
    let has_sensitive = pairs.iter().any(|(k, _)| {
        let low = k.to_ascii_lowercase();
        low.contains("key")
            || low.contains("token")
            || low.contains("secret")
            || low.contains("auth")
    });
    if !has_sensitive {
        return raw.to_string();
    }
    {
        let mut qp = url.query_pairs_mut();
        qp.clear();
        for (k, v) in pairs {
            let low = k.to_ascii_lowercase();
            if low.contains("key")
                || low.contains("token")
                || low.contains("secret")
                || low.contains("auth")
            {
                qp.append_pair(&k, "[REDACTED]");
            } else {
                qp.append_pair(&k, &v);
            }
        }
    }
    url.to_string()
}

/// Redact secret-bearing query parameters in a relative ingress path + query string.
pub fn redact_path_and_query(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return "/".to_string();
    }
    if trimmed.starts_with("http://") || trimmed.starts_with("https://") {
        return redact_url(trimmed);
    }
    let normalized = if trimmed.starts_with('/') {
        trimmed.to_string()
    } else {
        format!("/{}", trimmed)
    };
    let synthetic = format!("http://localhost{}", normalized);
    let red = redact_url(&synthetic);
    red.strip_prefix("http://localhost")
        .unwrap_or(&normalized)
        .to_string()
}

fn secret_token_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"(?:\b(?:sk|AIza)[A-Za-z0-9_\-]{6,}\b)").expect("valid secret token regex")
    })
}

/// Produce a redacted, truncated text preview suitable for error messages and diagnostics.
pub fn redact_text_preview(raw: &str, max_chars: usize) -> String {
    let mut scrubbed = raw.trim().to_string();
    for (rep, re) in [
        ("[REDACTED:email]", email_regex()),
        ("[REDACTED:phone]", phone_regex()),
        ("[REDACTED:card]", card_regex()),
        ("[REDACTED:key]", secret_token_regex()),
    ] {
        if re.is_match(&scrubbed) {
            scrubbed = re.replace_all(&scrubbed, rep).into_owned();
        }
    }
    let count = scrubbed.chars().count();
    if count <= max_chars {
        scrubbed
    } else {
        let truncated: String = scrubbed.chars().take(max_chars).collect();
        format!("{}...", truncated)
    }
}

/// Extract an upstream error detail without storing the surrounding response payload.
pub(crate) fn upstream_error_preview(raw: &str, secret: Option<&str>) -> Option<String> {
    let raw = raw.trim();
    let parsed;
    let message = match raw.as_bytes().first()? {
        b'{' | b'[' | b'"' => {
            parsed = serde_json::from_str::<Value>(raw).ok()?;
            upstream_error_detail(&parsed)?
        }
        b'<' => return None,
        _ => raw,
    };
    redact_error_detail(message, secret)
}

pub(crate) fn upstream_error_detail(value: &Value) -> Option<&str> {
    value.as_str().or_else(|| {
        [
            "/error/message",
            "/error/detail",
            "/error_description",
            "/message",
            "/detail",
            "/error",
        ]
        .iter()
        .find_map(|path| value.pointer(path).and_then(Value::as_str))
    })
}

fn scrub_log_secrets(message: &str, secrets: impl IntoIterator<Item = impl AsRef<str>>) -> String {
    static PATTERNS: OnceLock<[(Regex, &str); 3]> = OnceLock::new();
    let patterns = PATTERNS.get_or_init(|| [
        (Regex::new(r#"(?i)[a-z][a-z0-9+.-]*://[^\s<>"'\\]+|[?&][a-z0-9%_.-]+=[^\s<>"'\\]*"#).unwrap(), "[REDACTED:url]"),
        (Regex::new(r#"(?i)\b(Bearer|Basic)\s+["']?[^\s"'<>;,{}\[\]\\]+"#).unwrap(), "$1 [REDACTED]"),
        (Regex::new(r#"(?ix)\b((?:x[-_])?(?:goog[-_])?api[\s_-]?key|(?:access|refresh)[_-]?token|authorization|password|token|secret|client[_-]?secret)\b["']?\s*[:=]\s*(?:"[^"]*"|'[^']*'|[^\s,;{}<>"'\[\]]+)"#).unwrap(), "$1=[REDACTED]"),
    ]);
    let mut scrubbed = message.to_owned();
    for secret in secrets {
        let secret = secret.as_ref();
        if !secret.is_empty() {
            scrubbed = scrubbed.replace(secret, "[REDACTED:key]");
        }
    }
    for (pattern, replacement) in patterns {
        scrubbed = pattern.replace_all(&scrubbed, *replacement).into_owned();
    }
    redact_text_preview(&scrubbed, usize::MAX)
}

pub(crate) fn redact_error_detail(message: &str, secret: Option<&str>) -> Option<String> {
    const MAX_BYTES: usize = 512;
    let mut scrubbed = scrub_log_secrets(message.trim(), secret);
    let mut end = scrubbed.len().min(MAX_BYTES);
    while !scrubbed.is_char_boundary(end) {
        end -= 1;
    }
    scrubbed.truncate(end);
    (!scrubbed.is_empty()).then_some(scrubbed)
}

pub fn redact_headers<'a, I>(headers: I, extra_redact: &[String]) -> Value
where
    I: IntoIterator<Item = (&'a str, &'a str)>,
{
    let mut sensitive: HashSet<String> = MANDATORY_SECRET_HEADERS
        .iter()
        .map(|s| s.to_ascii_lowercase())
        .collect();
    for h in extra_redact {
        let low = h.trim().to_ascii_lowercase();
        if !low.is_empty() {
            sensitive.insert(low);
        }
    }

    let mut out = Map::new();
    for (k, v) in headers {
        let lower = k.trim().to_ascii_lowercase();
        if sensitive.contains(&lower) {
            out.insert(lower, Value::String("[REDACTED]".to_string()));
        } else {
            out.insert(lower, Value::String(v.to_string()));
        }
    }
    Value::Object(out)
}

pub fn header_map_to_redacted_json(
    headers: &axum::http::HeaderMap,
    extra_redact: &[String],
) -> String {
    let pairs = headers
        .iter()
        .filter_map(|(k, v)| v.to_str().ok().map(|s| (k.as_str(), s)));
    serde_json::to_string(&redact_headers(pairs, extra_redact)).unwrap_or_else(|_| "{}".to_string())
}

#[derive(Debug, Clone)]
enum PathSeg {
    Key(String),
    Wildcard,
    Index(usize),
}

fn parse_json_path(path: &str) -> Vec<PathSeg> {
    let trimmed = path.trim();
    let stripped = trimmed
        .strip_prefix("$.")
        .or_else(|| trimmed.strip_prefix('$'))
        .unwrap_or(trimmed);
    let mut segs = Vec::new();
    for raw in stripped.split('.').filter(|s| !s.is_empty()) {
        if let Some((name, bracket)) = raw.split_once('[') {
            if !name.is_empty() {
                segs.push(PathSeg::Key(name.to_string()));
            }
            let inner = bracket.trim_end_matches(']');
            if inner == "*" {
                segs.push(PathSeg::Wildcard);
            } else if let Ok(idx) = inner.parse::<usize>() {
                segs.push(PathSeg::Index(idx));
            }
        } else if raw == "*" {
            segs.push(PathSeg::Wildcard);
        } else {
            segs.push(PathSeg::Key(raw.to_string()));
        }
    }
    segs
}

fn redact_at_segments(val: &mut Value, segs: &[PathSeg]) {
    if segs.is_empty() {
        return;
    }
    let is_last = segs.len() == 1;
    match (&segs[0], val) {
        (PathSeg::Key(k), Value::Object(map)) => {
            if is_last {
                if map.contains_key(k) {
                    map.insert(k.clone(), Value::String("[REDACTED]".to_string()));
                }
            } else if let Some(child) = map.get_mut(k) {
                redact_at_segments(child, &segs[1..]);
            }
        }
        (PathSeg::Wildcard, Value::Array(arr)) => {
            for item in arr.iter_mut() {
                if is_last {
                    *item = Value::String("[REDACTED]".to_string());
                } else {
                    redact_at_segments(item, &segs[1..]);
                }
            }
        }
        (PathSeg::Wildcard, Value::Object(map)) => {
            for (_, v) in map.iter_mut() {
                if is_last {
                    *v = Value::String("[REDACTED]".to_string());
                } else {
                    redact_at_segments(v, &segs[1..]);
                }
            }
        }
        (PathSeg::Index(idx), Value::Array(arr)) => {
            if let Some(child) = arr.get_mut(*idx) {
                if is_last {
                    *child = Value::String("[REDACTED]".to_string());
                } else {
                    redact_at_segments(child, &segs[1..]);
                }
            }
        }
        _ => {}
    }
}

pub fn compile_custom_patterns(patterns: &[String]) -> Vec<(&'static str, Regex)> {
    let mut out = Vec::new();
    for pat in patterns {
        let p = pat.trim();
        if p.is_empty() {
            continue;
        }
        match p {
            "email" => out.push(("[REDACTED:email]", email_regex().clone())),
            "phone" => out.push(("[REDACTED:phone]", phone_regex().clone())),
            "card" => out.push(("[REDACTED:card]", card_regex().clone())),
            custom => {
                if let Ok(re) = Regex::new(custom) {
                    out.push(("[REDACTED]", re));
                }
            }
        }
    }
    out
}

fn scrub_string(input: &str, compiled: &[(&'static str, Regex)]) -> String {
    let mut s = input.to_string();
    for (replacement, re) in compiled {
        if re.is_match(&s) {
            s = re.replace_all(&s, *replacement).into_owned();
        }
    }
    s
}

fn scrub_json_strings(val: &mut Value, compiled: &[(&'static str, Regex)]) {
    match val {
        Value::String(s) => {
            let next = scrub_string(s, compiled);
            if next != *s {
                *s = next;
            }
        }
        Value::Array(arr) => {
            for v in arr.iter_mut() {
                scrub_json_strings(v, compiled);
            }
        }
        Value::Object(map) => {
            for (_, v) in map.iter_mut() {
                scrub_json_strings(v, compiled);
            }
        }
        _ => {}
    }
}

fn is_binary_mime(mime: &str) -> bool {
    let m = mime.to_ascii_lowercase();
    m.starts_with("audio/")
        || m.starts_with("image/")
        || m.starts_with("video/")
        || m == "application/octet-stream"
}

fn truncate_utf8_prefix(raw: &[u8], max_bytes: usize) -> (String, bool) {
    if raw.len() <= max_bytes {
        return (String::from_utf8_lossy(raw).into_owned(), false);
    }
    let slice = &raw[..max_bytes];
    let text = String::from_utf8_lossy(slice).into_owned();
    (text, true)
}

fn scrub_json_binary_fields(val: &mut Value) {
    match val {
        Value::String(s) => {
            if s.starts_with("data:") && s.contains(";base64,") {
                let lower = s.to_ascii_lowercase();
                if lower.starts_with("data:audio/")
                    || lower.starts_with("data:image/")
                    || lower.starts_with("data:video/")
                {
                    if let Some((prefix, payload)) = s.split_once(";base64,") {
                        let mime = prefix.strip_prefix("data:").unwrap_or("binary");
                        *s = format!("[BINARY_OMITTED:{};bytes={}]", mime, payload.len());
                    }
                }
            }
        }
        Value::Array(arr) => {
            for item in arr.iter_mut() {
                scrub_json_binary_fields(item);
            }
        }
        Value::Object(map) => {
            for key in ["audio_base64", "image_base64", "video_base64", "b64_json"] {
                if let Some(Value::String(raw)) = map.get(key) {
                    if !raw.is_empty() {
                        let encoded_bytes = raw.len();
                        map.insert(
                            key.to_string(),
                            json!({
                                "binary": true,
                                "omitted": true,
                                "encoded_bytes": encoded_bytes,
                            }),
                        );
                    }
                }
            }
            let media_mime = map
                .get("mime_type")
                .or_else(|| map.get("mimeType"))
                .and_then(Value::as_str)
                .map(str::to_ascii_lowercase)
                .filter(|m| {
                    m.starts_with("audio/") || m.starts_with("image/") || m.starts_with("video/")
                });
            if media_mime.is_some() {
                if let Some(Value::String(raw)) = map.get("data") {
                    if !raw.is_empty() {
                        let data_bytes = raw.len();
                        map.insert(
                            "data".to_string(),
                            Value::String("[BINARY_OMITTED]".to_string()),
                        );
                        map.insert("data_bytes".to_string(), json!(data_bytes));
                    }
                }
            }
            for (_, v) in map.iter_mut() {
                scrub_json_binary_fields(v);
            }
        }
        _ => {}
    }
}

/// Apply JSONPath + pattern redaction and `max_body_kb` limit to a payload before zstd storage.
pub fn redact_and_bound_body(
    raw: &[u8],
    mime: &str,
    cfg: &CaptureConfig,
    include_binary: bool,
) -> (Vec<u8>, String, bool) {
    let max_bytes = cfg.max_body_kb.max(1).saturating_mul(1024);

    if is_binary_mime(mime) {
        let mut hasher = Sha256::new();
        hasher.update(raw);
        let sha256 = format!("{:x}", hasher.finalize());

        if include_binary && raw.len() <= max_bytes {
            return (raw.to_vec(), mime.to_string(), false);
        }
        let summary = json!({
            "binary": true,
            "mime": mime,
            "size_bytes": raw.len(),
            "sha256": sha256,
            "truncated": raw.len() > max_bytes,
        });
        let bytes = serde_json::to_vec(&summary).unwrap_or_default();
        return (bytes, "application/json".to_string(), raw.len() > max_bytes);
    }

    let (text, was_truncated) = truncate_utf8_prefix(raw, max_bytes);
    let compiled = compile_custom_patterns(&cfg.redact_patterns);

    if !was_truncated {
        if let Ok(mut parsed) = serde_json::from_str::<Value>(&text) {
            if !include_binary {
                scrub_json_binary_fields(&mut parsed);
            }
            for path in &cfg.redact_json_paths {
                let segs = parse_json_path(path);
                redact_at_segments(&mut parsed, &segs);
            }
            if !compiled.is_empty() {
                scrub_json_strings(&mut parsed, &compiled);
            }
            let bytes = serde_json::to_vec(&parsed).unwrap_or_else(|_| text.into_bytes());
            return (bytes, mime.to_string(), false);
        }
    }

    let scrubbed = if compiled.is_empty() {
        text
    } else {
        scrub_string(&text, &compiled)
    };
    (scrubbed.into_bytes(), mime.to_string(), was_truncated)
}

/// Fail-closed redaction for TimescaleDB. Only complete, bounded JSON is eligible.
pub(crate) struct LogBodyRedactor {
    paths: Vec<Vec<PathSeg>>,
    patterns: Vec<(&'static str, Regex)>,
    sensitive_headers: HashSet<String>,
    valid: bool,
}

impl LogBodyRedactor {
    pub(crate) fn new(config: &CaptureConfig) -> Self {
        let patterns = compile_custom_patterns(&config.redact_patterns);
        let valid = patterns.len()
            == config
                .redact_patterns
                .iter()
                .filter(|pattern| !pattern.trim().is_empty())
                .count();
        Self {
            paths: config
                .redact_json_paths
                .iter()
                .map(|path| parse_json_path(path))
                .collect(),
            patterns,
            sensitive_headers: config
                .redact_headers
                .iter()
                .map(|name| log_field_name(name))
                .collect(),
            valid,
        }
    }

    pub(crate) fn redact(&self, raw: &[u8], max_bytes: usize, secrets: &[String]) -> Option<Value> {
        if !self.valid || raw.len() > max_bytes {
            return None;
        }
        let mut body: Value = serde_json::from_slice(raw).ok()?;
        for path in &self.paths {
            redact_at_segments(&mut body, path);
        }
        scrub_json_binary_fields(&mut body);
        self.scrub(&mut body, secrets);
        (serde_json::to_vec(&body).ok()?.len() <= max_bytes).then_some(body)
    }

    fn scrub(&self, value: &mut Value, secrets: &[String]) {
        let redact_string =
            |value: &str| scrub_string(&scrub_log_secrets(value, secrets), &self.patterns);
        match value {
            Value::String(text) => *text = redact_string(text),
            Value::Array(items) => items.iter_mut().for_each(|item| self.scrub(item, secrets)),
            Value::Object(values) => {
                for (key, mut value) in std::mem::take(values) {
                    let name = log_field_name(&key);
                    if name.contains("apikey")
                        || name.ends_with("token")
                        || name.ends_with("secret")
                        || name.ends_with("password")
                        || self.sensitive_headers.contains(&name)
                        || matches!(
                            name.as_str(),
                            "authorization"
                                | "proxyauthorization"
                                | "cookie"
                                | "setcookie"
                                | "credentials"
                                | "privatekey"
                                | "accesskey"
                        )
                    {
                        value = Value::String("[REDACTED]".into());
                    } else {
                        self.scrub(&mut value, secrets);
                    }
                    values.insert(redact_string(&key), value);
                }
            }
            _ => {}
        }
    }
}

fn log_field_name(value: &str) -> String {
    value
        .chars()
        .filter(|ch| ch.is_ascii_alphanumeric())
        .map(|ch| ch.to_ascii_lowercase())
        .collect()
}
