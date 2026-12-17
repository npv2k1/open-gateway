use super::*;

pub(super) async fn send_json_upstream(
    req: reqwest::RequestBuilder,
) -> Result<(u16, Value), (Option<u16>, String, AdapterFailureKind)> {
    let resp = req
        .send()
        .await
        .map_err(|e| (None, e.to_string(), AdapterFailureKind::RetryKeyAndTarget))?;
    let sc = resp.status().as_u16();
    if !resp.status().is_success() {
        let err_txt = resp.text().await.unwrap_or_default();
        return Err((
            Some(sc),
            format!("HTTP {}: {}", sc, truncate_err(&err_txt)),
            classify_upstream_http_error(sc, &err_txt),
        ));
    }
    let parsed: Value = resp.json().await.map_err(|e| {
        (
            Some(sc),
            format!("Upstream returned invalid JSON: {}", e),
            AdapterFailureKind::RetryKeyAndTarget,
        )
    })?;
    Ok((sc, parsed))
}

pub(super) async fn read_binary_response(
    req: reqwest::RequestBuilder,
    default_fmt: &str,
    default_ct: &str,
) -> Result<(u16, AdapterResult), (Option<u16>, String, AdapterFailureKind)> {
    let resp = req
        .send()
        .await
        .map_err(|e| (None, e.to_string(), AdapterFailureKind::RetryKeyAndTarget))?;
    let sc = resp.status().as_u16();
    if !resp.status().is_success() {
        let err_txt = resp.text().await.unwrap_or_default();
        return Err((
            Some(sc),
            format!("HTTP {}: {}", sc, truncate_err(&err_txt)),
            classify_upstream_http_error(sc, &err_txt),
        ));
    }
    let ct = resp
        .headers()
        .get("content-type")
        .and_then(|v| v.to_str().ok())
        .unwrap_or(default_ct)
        .to_string();
    let bytes = resp
        .bytes()
        .await
        .map_err(|e| {
            (
                Some(sc),
                format!("Failed reading binary upstream body: {}", e),
                AdapterFailureKind::RetryKeyAndTarget,
            )
        })?
        .to_vec();
    Ok((
        sc,
        AdapterResult::Binary {
            bytes,
            content_type: ct,
            format: default_fmt.to_string(),
        },
    ))
}

pub(super) fn weighted_order_targets(
    mut candidates: Vec<(usize, &TaskTargetConfig)>,
) -> Vec<(usize, &TaskTargetConfig)> {
    let mut rng = rand::thread_rng();
    let mut ordered = Vec::with_capacity(candidates.len());
    while !candidates.is_empty() {
        let total_w: u32 = candidates.iter().map(|(_, t)| t.weight.max(1)).sum();
        let pick = rng.gen_range(0..total_w);
        let mut acc = 0u32;
        let mut chosen = 0;
        for (i, (_, t)) in candidates.iter().enumerate() {
            acc += t.weight.max(1);
            if pick < acc {
                chosen = i;
                break;
            }
        }
        ordered.push(candidates.remove(chosen));
    }
    ordered
}

pub(super) fn normalize_gcloud_language(raw: Option<&str>) -> String {
    let trimmed = raw.map(str::trim).unwrap_or("");
    if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("auto") {
        return "en-US".to_string();
    }
    let lowered = trimmed.to_ascii_lowercase();
    match lowered.as_str() {
        "vi" | "vietnamese" => "vi-VN".to_string(),
        "en" | "english" => "en-US".to_string(),
        "ja" | "japanese" => "ja-JP".to_string(),
        "ko" | "korean" => "ko-KR".to_string(),
        "zh" | "chinese" => "zh-CN".to_string(),
        "fr" | "french" => "fr-FR".to_string(),
        "de" | "german" => "de-DE".to_string(),
        "es" | "spanish" => "es-ES".to_string(),
        "th" | "thai" => "th-TH".to_string(),
        "id" | "indonesian" => "id-ID".to_string(),
        _ if trimmed.contains('-') || trimmed.contains('_') => trimmed.replace('_', "-"),
        _ => trimmed.to_string(),
    }
}

pub(super) fn parse_gcloud_duration_secs(val: Option<&Value>) -> Option<f64> {
    let raw = val?.as_str()?.trim();
    raw.strip_suffix('s')?.parse::<f64>().ok()
}

pub(super) fn truncate_err(s: &str) -> String {
    let t = s.trim();
    if t.len() <= 400 {
        t.to_string()
    } else {
        format!("{}…", &t[..400])
    }
}
