//! Declarative parameter mapping & multipart form helpers for the Task Gateway

use crate::config::TaskTargetConfig;
use serde_json::{Map, Value};
use std::collections::HashMap;

/// Look up a dot-separated path inside JSON (`"a.b.0.c"`)
pub fn extract_dot_path<'a>(val: &'a Value, path: &str) -> Option<&'a Value> {
    let trimmed = path.trim();
    if trimmed.is_empty() {
        return Some(val);
    }
    let mut cur = val;
    for seg in trimmed.split('.') {
        match cur {
            Value::Object(map) => {
                cur = map.get(seg)?;
            }
            Value::Array(arr) => {
                let idx: usize = seg.parse().ok()?;
                cur = arr.get(idx)?;
            }
            _ => return None,
        }
    }
    Some(cur)
}

fn value_to_inline_string(v: &Value) -> String {
    match v {
        Value::Null => String::new(),
        Value::String(s) => s.clone(),
        Value::Bool(b) => b.to_string(),
        Value::Number(n) => n.to_string(),
        other => other.to_string(),
    }
}

/// Resolve a mapped parameter value for a target (`param_value_map` -> `input[field]` -> `static_params` -> `default`)
pub fn resolve_mapped_param(
    field: &str,
    input: &Value,
    target: &TaskTargetConfig,
    default: Option<&str>,
) -> Option<String> {
    if let Some(raw_val) = input.get(field).and_then(|v| {
        if v.is_null() {
            None
        } else {
            Some(value_to_inline_string(v))
        }
    }) {
        if let Some(mapped) = target
            .param_value_map
            .get(field)
            .and_then(|m| m.get(&raw_val))
        {
            return Some(mapped.clone());
        }
        return Some(raw_val);
    }
    if let Some(st) = target.static_params.get(field) {
        if !st.is_null() {
            return Some(value_to_inline_string(st));
        }
    }
    default.map(str::to_string)
}

fn resolve_token(expr: &str, input: &Value, target: &TaskTargetConfig) -> Option<Value> {
    let (key, default_str) = match expr.split_once('|') {
        Some((k, d)) => (k.trim(), Some(d.trim())),
        None => (expr.trim(), None),
    };

    if key == "model" {
        return Some(Value::String(target.model.clone()));
    }

    if let Some(field) = key.strip_prefix("map:") {
        if let Some(val) = resolve_mapped_param(field, input, target, default_str) {
            return Some(Value::String(val));
        }
        return None;
    }

    if let Some(path) = key.strip_prefix("input.") {
        if let Some(v) = extract_dot_path(input, path) {
            if !v.is_null() {
                return Some(v.clone());
            }
        }
        return default_str.map(parse_default_scalar);
    }

    if let Some(param_key) = key.strip_prefix("param.") {
        if let Some(v) = target.static_params.get(param_key) {
            return Some(v.clone());
        }
        return default_str.map(parse_default_scalar);
    }

    if let Some(v) = extract_dot_path(input, key) {
        if !v.is_null() {
            return Some(v.clone());
        }
    }
    default_str.map(parse_default_scalar)
}

fn parse_default_scalar(raw: &str) -> Value {
    if raw == "true" {
        Value::Bool(true)
    } else if raw == "false" {
        Value::Bool(false)
    } else if let Ok(i) = raw.parse::<i64>() {
        Value::Number(i.into())
    } else if let Ok(f) = raw.parse::<f64>() {
        serde_json::Number::from_f64(f)
            .map(Value::Number)
            .unwrap_or_else(|| Value::String(raw.to_string()))
    } else {
        Value::String(raw.to_string())
    }
}

/// Interpolate `{{...}}` placeholders inside a string template
pub fn render_string_template(tpl: &str, input: &Value, target: &TaskTargetConfig) -> String {
    let mut out = String::with_capacity(tpl.len());
    let mut rest = tpl;
    while let Some(start) = rest.find("{{") {
        out.push_str(&rest[..start]);
        let after = &rest[start + 2..];
        if let Some(end) = after.find("}}") {
            let expr = &after[..end];
            if let Some(val) = resolve_token(expr, input, target) {
                out.push_str(&value_to_inline_string(&val));
            }
            rest = &after[end + 2..];
        } else {
            out.push_str(&rest[start..]);
            rest = "";
            break;
        }
    }
    out.push_str(rest);
    out
}

/// Recursively render a JSON template, preserving native types when a whole string is a single `{{token}}`
pub fn render_json_template(tpl: &Value, input: &Value, target: &TaskTargetConfig) -> Value {
    match tpl {
        Value::String(s) => {
            let trimmed = s.trim();
            if trimmed.starts_with("{{")
                && trimmed.ends_with("}}")
                && trimmed.matches("{{").count() == 1
            {
                let expr = &trimmed[2..trimmed.len() - 2];
                return resolve_token(expr, input, target).unwrap_or(Value::Null);
            }
            Value::String(render_string_template(s, input, target))
        }
        Value::Array(items) => Value::Array(
            items
                .iter()
                .map(|v| render_json_template(v, input, target))
                .collect(),
        ),
        Value::Object(obj) => {
            let mut out = Map::new();
            for (k, v) in obj {
                let rendered = render_json_template(v, input, target);
                if !rendered.is_null() {
                    out.insert(k.clone(), rendered);
                }
            }
            Value::Object(out)
        }
        other => other.clone(),
    }
}

/// Build a `multipart/form-data` payload for upstream audio transcription APIs
pub fn build_multipart_audio(
    boundary: &str,
    file_bytes: &[u8],
    filename: &str,
    mime_type: &str,
    fields: &[(&str, String)],
) -> Vec<u8> {
    let mut body = Vec::with_capacity(file_bytes.len() + 512);
    for (k, v) in fields {
        body.extend_from_slice(
            format!(
                "--{}\r\nContent-Disposition: form-data; name=\"{}\"\r\n\r\n{}\r\n",
                boundary, k, v
            )
            .as_bytes(),
        );
    }
    body.extend_from_slice(
        format!(
            "--{}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"{}\"\r\nContent-Type: {}\r\n\r\n",
            boundary, filename, mime_type
        )
        .as_bytes(),
    );
    body.extend_from_slice(file_bytes);
    body.extend_from_slice(format!("\r\n--{}--\r\n", boundary).as_bytes());
    body
}

/// Parsed multipart form result: `(text_fields, optional (filename, file_bytes))`
pub type ParsedMultipartForm = (HashMap<String, String>, Option<(String, Vec<u8>)>);

/// Minimal RFC 7578 `multipart/form-data` parser for `/v1/audio/transcriptions` ingress
pub fn parse_multipart_form(
    content_type: &str,
    body: &[u8],
) -> anyhow::Result<ParsedMultipartForm> {
    let boundary = content_type
        .split(';')
        .find_map(|part| {
            let trimmed = part.trim();
            trimmed
                .strip_prefix("boundary=")
                .map(|b| b.trim_matches('"').to_string())
        })
        .ok_or_else(|| anyhow::anyhow!("Missing multipart boundary in Content-Type"))?;

    let delim = format!("--{}", boundary).into_bytes();
    let mut fields = HashMap::new();
    let mut file_part: Option<(String, Vec<u8>)> = None;

    let mut pos = 0usize;
    while let Some(rel) = find_bytes(&body[pos..], &delim) {
        let start = pos + rel + delim.len();
        if start + 2 <= body.len() && &body[start..start + 2] == b"--" {
            break;
        }
        let part_start = if body.get(start..start + 2) == Some(b"\r\n") {
            start + 2
        } else if body.get(start..start + 1) == Some(b"\n") {
            start + 1
        } else {
            start
        };

        let Some(next_rel) = find_bytes(&body[part_start..], &delim) else {
            break;
        };
        let mut part_end = part_start + next_rel;
        if part_end >= 2 && &body[part_end - 2..part_end] == b"\r\n" {
            part_end -= 2;
        } else if part_end >= 1 && &body[part_end - 1..part_end] == b"\n" {
            part_end -= 1;
        }

        let part = &body[part_start..part_end];
        let (hdr_bytes, val_bytes) = if let Some(sep) = find_bytes(part, b"\r\n\r\n") {
            (&part[..sep], &part[sep + 4..])
        } else if let Some(sep) = find_bytes(part, b"\n\n") {
            (&part[..sep], &part[sep + 2..])
        } else {
            pos = part_start + next_rel;
            continue;
        };

        let hdr_str = String::from_utf8_lossy(hdr_bytes);
        let name = extract_header_attr(&hdr_str, "name").unwrap_or_default();
        let filename = extract_header_attr(&hdr_str, "filename");

        if let Some(fname) = filename {
            file_part = Some((fname, val_bytes.to_vec()));
        } else if !name.is_empty() {
            fields.insert(name, String::from_utf8_lossy(val_bytes).trim().to_string());
        }

        pos = part_start + next_rel;
    }

    Ok((fields, file_part))
}

fn find_bytes(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.is_empty() {
        return Some(0);
    }
    haystack.windows(needle.len()).position(|w| w == needle)
}

fn extract_header_attr(headers: &str, attr: &str) -> Option<String> {
    let key = format!("{}=\"", attr);
    let idx = headers.find(&key)?;
    let rest = &headers[idx + key.len()..];
    let end = rest.find('"')?;
    Some(rest[..end].to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{ApiKeyStrategy, TaskAdapter, TaskOutputMode};
    use serde_json::json;

    fn sample_target() -> TaskTargetConfig {
        let mut voice_map = HashMap::new();
        voice_map.insert("narrator".into(), "voice_custom_1".into());
        let mut param_value_map = HashMap::new();
        param_value_map.insert("voice".into(), voice_map);

        let mut static_params = HashMap::new();
        static_params.insert("stability".into(), json!(0.65));

        TaskTargetConfig {
            provider: None,
            url: Some("https://api.example.com".into()),
            api_key: None,
            api_keys: vec![],
            key_strategy: ApiKeyStrategy::RoundRobin,
            api_key_pool: None,
            oauth_pool: None,
            auth_header: None,
            auth_prefix: None,
            adapter: TaskAdapter::Template,
            model: "custom-tts-v2".into(),
            priority: 1,
            weight: 1,
            method: None,
            endpoint_path: Some("/v1/speak/{{map:voice|default_v}}".into()),
            headers: HashMap::new(),
            static_params,
            param_value_map,
            request_template: None,
            response_map: HashMap::new(),
            output_mode: TaskOutputMode::Auto,
            timeout_seconds: None,
            enabled: true,
        }
    }

    #[test]
    fn test_template_rendering_and_mapping() {
        let target = sample_target();
        let input = json!({ "text": "Xin chao", "voice": "narrator", "speed": 1.25 });

        let path =
            render_string_template(target.endpoint_path.as_deref().unwrap(), &input, &target);
        assert_eq!(path, "/v1/speak/voice_custom_1");

        let tpl = json!({
            "model": "{{model}}",
            "prompt": "{{input.text}}",
            "speed": "{{input.speed|1.0}}",
            "stability": "{{param.stability}}",
            "missing": "{{input.nonexistent|42}}"
        });
        let rendered = render_json_template(&tpl, &input, &target);
        assert_eq!(rendered["model"], "custom-tts-v2");
        assert_eq!(rendered["prompt"], "Xin chao");
        assert_eq!(rendered["speed"], 1.25);
        assert_eq!(rendered["stability"], 0.65);
        assert_eq!(rendered["missing"], 42);
    }

    #[test]
    fn test_multipart_roundtrip() {
        let bytes = b"RIFF_AUDIO_DATA";
        let payload = build_multipart_audio(
            "ogboundary123",
            bytes,
            "clip.wav",
            "audio/wav",
            &[("model", "stt-1".into()), ("language", "vi".into())],
        );
        let (fields, file) =
            parse_multipart_form("multipart/form-data; boundary=ogboundary123", &payload).unwrap();
        assert_eq!(fields.get("model").unwrap(), "stt-1");
        assert_eq!(fields.get("language").unwrap(), "vi");
        let (fname, fdata) = file.unwrap();
        assert_eq!(fname, "clip.wav");
        assert_eq!(fdata, bytes);
    }
}
