//! Google Cloud Text-to-Speech v1 adapter (`text:synthesize` + `voices`).

use super::{
    resolve_mapped_param, send_json_upstream, AdapterFailureKind, AdapterResult, TtsVoiceInfo,
};
use crate::config::TaskTargetConfig;
use crate::llm::key_balancer::ResolvedProviderKey;
use base64::Engine;
use serde::Deserialize;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::sync::{OnceLock, RwLock};
use std::time::{Duration, Instant};

pub const DEFAULT_BASE_URL: &str = "https://texttospeech.googleapis.com";
pub const MAX_TEXT_CHUNK_BYTES: usize = 4500;
pub const MAX_SSML_BYTES: usize = 5000;

const VOICES_CACHE_TTL_SECS: u64 = 3600;

#[derive(Clone)]
struct CachedGoogleVoices {
    fetched_at: Instant,
    voices: Vec<TtsVoiceInfo>,
}

static GOOGLE_VOICES_CACHE: OnceLock<RwLock<HashMap<String, CachedGoogleVoices>>> = OnceLock::new();

fn voices_cache() -> &'static RwLock<HashMap<String, CachedGoogleVoices>> {
    GOOGLE_VOICES_CACHE.get_or_init(|| RwLock::new(HashMap::new()))
}

/// Map OpenAI voice aliases to Google Cloud Neural2 voices while passing through native names.
pub fn map_google_voice(voice: &str) -> String {
    let trimmed = voice.trim();
    if trimmed.is_empty() {
        return "en-US-Neural2-C".to_string();
    }
    match trimmed.to_ascii_lowercase().as_str() {
        "alloy" => "en-US-Neural2-C".to_string(),
        "echo" => "en-US-Neural2-D".to_string(),
        "fable" => "en-GB-Neural2-A".to_string(),
        "onyx" => "en-US-Neural2-J".to_string(),
        "nova" => "en-US-Neural2-F".to_string(),
        "shimmer" => "en-US-Neural2-H".to_string(),
        "ash" => "en-US-Neural2-A".to_string(),
        "coral" => "en-US-Neural2-E".to_string(),
        "sage" => "en-US-Neural2-I".to_string(),
        _ => trimmed.to_string(),
    }
}

fn try_extract_language_code(voice: &str) -> Option<String> {
    let mut parts = voice.trim().split('-');
    let p0 = parts.next()?;
    let p1 = parts.next()?;
    let valid_p0 = (2..=3).contains(&p0.len()) && p0.chars().all(|c| c.is_ascii_alphabetic());
    let valid_p1 = (2..=4).contains(&p1.len()) && p1.chars().all(|c| c.is_ascii_alphanumeric());
    if valid_p0 && valid_p1 {
        Some(format!("{p0}-{p1}"))
    } else {
        None
    }
}

/// Derive a BCP-47 `languageCode` (e.g. `vi-VN`, `cmn-CN`) from a Google voice name.
pub fn derive_language_code(voice: &str) -> String {
    try_extract_language_code(voice).unwrap_or_else(|| "en-US".to_string())
}

/// Map OpenAI / client `response_format` into Google `(audioEncoding, content_type, format)`.
pub fn map_google_audio_encoding(
    format: &str,
) -> Result<(&'static str, &'static str, &'static str), String> {
    match format.trim().to_ascii_lowercase().as_str() {
        "" | "mp3" => Ok(("MP3", "audio/mpeg", "mp3")),
        "opus" | "ogg" | "ogg_opus" => Ok(("OGG_OPUS", "audio/ogg", "opus")),
        "wav" | "linear16" | "pcm" => Ok(("LINEAR16", "audio/wav", "wav")),
        other => Err(format!(
            "Unsupported response_format '{}' for Google Cloud TTS (supported: mp3, opus, wav)",
            other
        )),
    }
}

/// Split UTF-8 plain text cleanly on boundaries so every chunk is at most `max_bytes` bytes.
pub fn chunk_text_utf8_bytes(text: &str, max_bytes: usize) -> Vec<String> {
    let limit = max_bytes.max(16);
    if text.len() <= limit {
        return vec![text.to_string()];
    }

    let mut chunks = Vec::new();
    let mut rest = text;
    while !rest.is_empty() {
        if rest.len() <= limit {
            chunks.push(rest.to_string());
            break;
        }
        let mut fit_end = 0usize;
        for (idx, ch) in rest.char_indices() {
            let next = idx + ch.len_utf8();
            if next > limit {
                break;
            }
            fit_end = next;
        }
        if fit_end == 0 {
            let mut it = rest.char_indices();
            let _ = it.next();
            fit_end = it.next().map(|(i, _)| i).unwrap_or(rest.len());
        }

        let window = &rest[..fit_end];
        let min_pos = fit_end / 3;
        let split_at = find_break(window, min_pos).unwrap_or(fit_end);
        let piece = &rest[..split_at];
        if !piece.trim().is_empty() || chunks.is_empty() {
            chunks.push(piece.to_string());
        }
        rest = &rest[split_at..];
    }
    if chunks.is_empty() {
        chunks.push(String::new());
    }
    chunks
}

fn find_break(window: &str, min_pos: usize) -> Option<usize> {
    let mut best: Option<usize> = None;
    for pat in ["\n\n", "\n", ". ", "! ", "? ", "。", "！", "？", "; "] {
        if let Some(idx) = window.rfind(pat) {
            let candidate = idx + pat.len();
            if candidate >= min_pos {
                best = Some(best.map_or(candidate, |b| b.max(candidate)));
            }
        }
    }
    if best.is_some() {
        return best;
    }
    if let Some(idx) = window.rfind(char::is_whitespace) {
        let candidate = idx + window[idx..].chars().next().map_or(1, char::len_utf8);
        if candidate >= min_pos {
            return Some(candidate);
        }
    }
    None
}

fn find_wav_data_span(wav: &[u8]) -> Option<(usize, usize)> {
    if wav.len() < 44 || &wav[0..4] != b"RIFF" || &wav[8..12] != b"WAVE" {
        return None;
    }
    let mut offset = 12usize;
    while offset + 8 <= wav.len() {
        let chunk_id = &wav[offset..offset + 4];
        let chunk_size = u32::from_le_bytes([
            wav[offset + 4],
            wav[offset + 5],
            wav[offset + 6],
            wav[offset + 7],
        ]) as usize;
        let data_start = offset + 8;
        if chunk_id == b"data" {
            let data_end = data_start.saturating_add(chunk_size).min(wav.len());
            return Some((data_start, data_end));
        }
        let padded = chunk_size + (chunk_size % 2);
        offset = data_start.saturating_add(padded);
    }
    None
}

/// Concatenate multiple LINEAR16 RIFF/WAVE payloads into one valid WAV stream.
pub fn concat_wav_chunks(chunks: &[Vec<u8>]) -> Vec<u8> {
    if chunks.is_empty() {
        return Vec::new();
    }
    if chunks.len() == 1 {
        return chunks[0].clone();
    }
    let Some((first_start, first_end)) = find_wav_data_span(&chunks[0]) else {
        let mut combined = Vec::new();
        for c in chunks {
            combined.extend_from_slice(c);
        }
        return combined;
    };

    let mut out = chunks[0][..first_start].to_vec();
    out.extend_from_slice(&chunks[0][first_start..first_end]);
    let mut total_pcm_len = first_end - first_start;

    for chunk in &chunks[1..] {
        if let Some((start, end)) = find_wav_data_span(chunk) {
            out.extend_from_slice(&chunk[start..end]);
            total_pcm_len += end - start;
        } else {
            out.extend_from_slice(chunk);
            total_pcm_len += chunk.len();
        }
    }

    let riff_size = (out.len().saturating_sub(8)) as u32;
    out[4..8].copy_from_slice(&riff_size.to_le_bytes());
    let data_size_offset = first_start - 4;
    let data_size = total_pcm_len as u32;
    out[data_size_offset..first_start].copy_from_slice(&data_size.to_le_bytes());
    out
}

fn synthesize_url(base_url: &str) -> String {
    let base = if base_url.trim().is_empty() {
        DEFAULT_BASE_URL
    } else {
        base_url.trim()
    }
    .trim_end_matches('/');
    if base.ends_with("/v1") || base.ends_with("/v1beta") || base.ends_with("/v1beta1") {
        format!("{base}/text:synthesize")
    } else {
        format!("{base}/v1/text:synthesize")
    }
}

fn voices_url(base_url: &str) -> String {
    let base = if base_url.trim().is_empty() {
        DEFAULT_BASE_URL
    } else {
        base_url.trim()
    }
    .trim_end_matches('/');
    if base.ends_with("/v1") || base.ends_with("/v1beta") || base.ends_with("/v1beta1") {
        format!("{base}/voices")
    } else {
        format!("{base}/v1/voices")
    }
}

fn apply_google_auth(
    req: reqwest::RequestBuilder,
    target: &TaskTargetConfig,
    key: &ResolvedProviderKey,
) -> reqwest::RequestBuilder {
    if key.query_param_name.is_some() {
        return req;
    }
    let Some(ref sec) = key.secret else {
        return req;
    };
    let hdr_name = target
        .auth_header
        .as_deref()
        .or(key.header_name.as_deref())
        .unwrap_or("x-goog-api-key");
    let prefix = target
        .auth_prefix
        .as_deref()
        .or(key.oauth_header_prefix.as_deref())
        .unwrap_or("");
    let val = if prefix.is_empty()
        || sec
            .to_ascii_lowercase()
            .starts_with(&prefix.to_ascii_lowercase())
    {
        sec.clone()
    } else {
        format!("{prefix}{sec}")
    };
    req.header(hdr_name, val)
}

fn append_google_query_key(mut url: String, key: &ResolvedProviderKey) -> String {
    if let (Some(qp), Some(sec)) = (key.query_param_name.as_deref(), key.secret.as_deref()) {
        let encoded =
            percent_encoding::utf8_percent_encode(sec, percent_encoding::NON_ALPHANUMERIC)
                .to_string();
        url.push(if url.contains('?') { '&' } else { '?' });
        url.push_str(&format!("{qp}={encoded}"));
    }
    url
}

/// Synthesize speech using Google Cloud Text-to-Speech v1 `text:synthesize`.
pub(crate) async fn synthesize_google_tts(
    client: &reqwest::Client,
    target: &TaskTargetConfig,
    base_url: &str,
    static_headers: &HashMap<String, String>,
    key: &ResolvedProviderKey,
    input: &Value,
    timeout: Duration,
) -> Result<(u16, AdapterResult), (Option<u16>, String, AdapterFailureKind)> {
    let ssml_input = input.get("ssml").and_then(Value::as_str);
    let text_input = input
        .get("text")
        .or_else(|| input.get("input"))
        .and_then(Value::as_str);

    let (is_ssml, raw_content) = if let Some(ssml) = ssml_input.filter(|s| !s.trim().is_empty()) {
        (true, ssml)
    } else if let Some(txt) = text_input.filter(|s| !s.trim().is_empty()) {
        (txt.trim_start().starts_with("<speak"), txt)
    } else {
        return Err((
            Some(400),
            "Missing 'text' or 'ssml' for Google Cloud TTS task".to_string(),
            AdapterFailureKind::ClientInvalid,
        ));
    };

    let format = resolve_mapped_param("format", input, target, Some("mp3"))
        .unwrap_or_else(|| "mp3".to_string());
    let (encoding, content_type, out_format) = map_google_audio_encoding(&format)
        .map_err(|msg| (Some(400), msg, AdapterFailureKind::ClientInvalid))?;

    let explicit_voice = resolve_mapped_param("voice", input, target, None);
    let voice = match explicit_voice {
        Some(v) => map_google_voice(&v),
        None => {
            let model_trimmed = target.model.trim();
            if try_extract_language_code(model_trimmed).is_some() {
                model_trimmed.to_string()
            } else {
                "en-US-Neural2-C".to_string()
            }
        }
    };

    let language_code = input
        .get("language_code")
        .and_then(Value::as_str)
        .or_else(|| {
            target
                .static_params
                .get("language_code")
                .and_then(Value::as_str)
        })
        .map(str::to_string)
        .unwrap_or_else(|| derive_language_code(&voice));

    let speaking_rate = input
        .get("speed")
        .or_else(|| target.static_params.get("speed"))
        .and_then(Value::as_f64)
        .map(|s| s.clamp(0.25, 4.0));
    let pitch = input
        .get("pitch")
        .or_else(|| target.static_params.get("pitch"))
        .and_then(Value::as_f64);

    let url = append_google_query_key(synthesize_url(base_url), key);

    let payload_inputs: Vec<Value> = if is_ssml {
        if raw_content.len() > MAX_SSML_BYTES {
            return Err((
                Some(400),
                format!(
                    "Google Cloud TTS SSML input exceeds {MAX_SSML_BYTES} byte limit ({} bytes)",
                    raw_content.len()
                ),
                AdapterFailureKind::ClientInvalid,
            ));
        }
        vec![json!({ "ssml": raw_content })]
    } else {
        chunk_text_utf8_bytes(raw_content, MAX_TEXT_CHUNK_BYTES)
            .into_iter()
            .filter(|c| !c.trim().is_empty())
            .map(|c| json!({ "text": c }))
            .collect()
    };

    let mut audio_config = json!({
        "audioEncoding": encoding,
    });
    if let Some(rate) = speaking_rate {
        audio_config["speakingRate"] = json!(rate);
    }
    if let Some(p) = pitch {
        audio_config["pitch"] = json!(p);
    }

    let mut decoded_chunks: Vec<Vec<u8>> = Vec::with_capacity(payload_inputs.len());
    let mut last_sc = 200u16;
    for inp_val in payload_inputs {
        let body = json!({
            "input": inp_val,
            "voice": {
                "languageCode": language_code,
                "name": voice,
            },
            "audioConfig": audio_config,
        });

        let mut req = apply_google_auth(client.post(&url), target, key);
        for (k, v) in static_headers {
            req = req.header(k.as_str(), v.as_str());
        }
        for (k, v) in &key.oauth_extra_headers {
            req = req.header(k.as_str(), v.as_str());
        }
        let (sc, json_resp) = send_json_upstream(req.timeout(timeout).json(&body)).await?;
        last_sc = sc;

        let b64 = json_resp
            .get("audioContent")
            .and_then(Value::as_str)
            .ok_or_else(|| {
                (
                    Some(502),
                    "Google Cloud TTS response missing 'audioContent'".to_string(),
                    AdapterFailureKind::RetryKeyAndTarget,
                )
            })?;
        let raw = base64::engine::general_purpose::STANDARD
            .decode(b64)
            .map_err(|e| {
                (
                    Some(502),
                    format!("Invalid base64 audioContent from Google Cloud TTS: {e}"),
                    AdapterFailureKind::RetryKeyAndTarget,
                )
            })?;
        decoded_chunks.push(raw);
    }

    let combined = if encoding == "LINEAR16" {
        concat_wav_chunks(&decoded_chunks)
    } else {
        let mut out = Vec::new();
        for c in decoded_chunks {
            out.extend_from_slice(&c);
        }
        out
    };

    Ok((
        last_sc,
        AdapterResult::Binary {
            bytes: combined,
            content_type: content_type.to_string(),
            format: out_format.to_string(),
        },
    ))
}

#[derive(Deserialize)]
struct GoogleVoicesResp {
    #[serde(default)]
    voices: Vec<GoogleVoiceRaw>,
}

#[derive(Deserialize)]
struct GoogleVoiceRaw {
    name: String,
    #[serde(rename = "languageCodes", default)]
    language_codes: Vec<String>,
    #[serde(rename = "ssmlGender", default)]
    ssml_gender: Option<String>,
}

/// Fetch available voices from Google Cloud TTS `GET /v1/voices`, cached for 1 hour.
pub(crate) async fn fetch_google_voices(
    client: &reqwest::Client,
    provider_id: &str,
    base_url: &str,
    static_headers: &HashMap<String, String>,
    key: Option<&ResolvedProviderKey>,
    force_refresh: bool,
) -> anyhow::Result<Vec<TtsVoiceInfo>> {
    let eff_base = if base_url.trim().is_empty() {
        DEFAULT_BASE_URL
    } else {
        base_url.trim()
    };
    let cache_key = format!(
        "{}|{}",
        eff_base.trim_end_matches('/'),
        key.map(|k| k.label.as_str()).unwrap_or("none")
    );
    if !force_refresh {
        if let Ok(guard) = voices_cache().read() {
            if let Some(entry) = guard.get(&cache_key) {
                if entry.fetched_at.elapsed() < Duration::from_secs(VOICES_CACHE_TTL_SECS) {
                    return Ok(entry.voices.clone());
                }
            }
        }
    }

    let raw_url = voices_url(eff_base);
    let url = if let Some(k) = key {
        append_google_query_key(raw_url, k)
    } else {
        raw_url
    };
    let mut req = client.get(&url).timeout(Duration::from_secs(15));
    if let Some(k) = key {
        if k.query_param_name.is_none() {
            if let Some(ref sec) = k.secret {
                let hdr = k.header_name.as_deref().unwrap_or("x-goog-api-key");
                let prefix = k.oauth_header_prefix.as_deref().unwrap_or("");
                let val = if prefix.is_empty() {
                    sec.clone()
                } else {
                    format!("{prefix}{sec}")
                };
                req = req.header(hdr, val);
            }
        }
        for (hk, hv) in &k.oauth_extra_headers {
            req = req.header(hk.as_str(), hv.as_str());
        }
    }
    for (hk, hv) in static_headers {
        req = req.header(hk.as_str(), hv.as_str());
    }

    let resp = req.send().await?;
    if !resp.status().is_success() {
        anyhow::bail!(
            "Google Cloud TTS voices list returned HTTP {}",
            resp.status().as_u16()
        );
    }
    let parsed: GoogleVoicesResp = resp.json().await?;
    let voices: Vec<TtsVoiceInfo> = parsed
        .voices
        .into_iter()
        .map(|v| {
            let lang = v
                .language_codes
                .into_iter()
                .next()
                .unwrap_or_else(|| derive_language_code(&v.name));
            TtsVoiceInfo {
                id: v.name.clone(),
                name: v.name,
                language: lang,
                gender: v.ssml_gender.filter(|g| !g.is_empty()),
                provider: provider_id.to_string(),
                format: "google_tts".to_string(),
            }
        })
        .collect();

    if let Ok(mut guard) = voices_cache().write() {
        guard.insert(
            cache_key,
            CachedGoogleVoices {
                fetched_at: Instant::now(),
                voices: voices.clone(),
            },
        );
    }
    Ok(voices)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn google_voice_and_language_derivation() {
        assert_eq!(map_google_voice("alloy"), "en-US-Neural2-C");
        assert_eq!(map_google_voice("vi-VN-Wavenet-A"), "vi-VN-Wavenet-A");
        assert_eq!(derive_language_code("vi-VN-Wavenet-A"), "vi-VN");
        assert_eq!(derive_language_code("cmn-CN-Wavenet-B"), "cmn-CN");
        assert_eq!(derive_language_code("alloy"), "en-US");
    }

    #[test]
    fn google_format_mapping() {
        assert_eq!(
            map_google_audio_encoding("mp3").unwrap(),
            ("MP3", "audio/mpeg", "mp3")
        );
        assert_eq!(
            map_google_audio_encoding("opus").unwrap(),
            ("OGG_OPUS", "audio/ogg", "opus")
        );
        assert_eq!(
            map_google_audio_encoding("wav").unwrap(),
            ("LINEAR16", "audio/wav", "wav")
        );
        assert!(map_google_audio_encoding("flac").is_err());
    }

    #[test]
    fn google_utf8_byte_chunking_respects_limit() {
        let text = "Tiếng Việt có dấu rất dài. ".repeat(300);
        let chunks = chunk_text_utf8_bytes(&text, 400);
        assert!(chunks.len() > 5);
        for c in &chunks {
            assert!(c.len() <= 400);
        }
        assert_eq!(chunks.concat(), text);
    }

    #[test]
    fn wav_chunk_concatenation_stitches_headers_and_sizes() {
        let make_wav = |pcm: &[u8]| -> Vec<u8> {
            let mut v = Vec::new();
            v.extend_from_slice(b"RIFF");
            v.extend_from_slice(&((36 + pcm.len()) as u32).to_le_bytes());
            v.extend_from_slice(b"WAVEfmt ");
            v.extend_from_slice(&16u32.to_le_bytes());
            v.extend_from_slice(&1u16.to_le_bytes()); // PCM
            v.extend_from_slice(&1u16.to_le_bytes()); // mono
            v.extend_from_slice(&24000u32.to_le_bytes());
            v.extend_from_slice(&48000u32.to_le_bytes());
            v.extend_from_slice(&2u16.to_le_bytes());
            v.extend_from_slice(&16u16.to_le_bytes());
            v.extend_from_slice(b"data");
            v.extend_from_slice(&(pcm.len() as u32).to_le_bytes());
            v.extend_from_slice(pcm);
            v
        };
        let c1 = make_wav(&[1, 2, 3, 4]);
        let c2 = make_wav(&[5, 6]);
        let merged = concat_wav_chunks(&[c1, c2]);
        assert_eq!(&merged[0..4], b"RIFF");
        assert_eq!(
            u32::from_le_bytes([merged[4], merged[5], merged[6], merged[7]]),
            42
        );
        assert_eq!(&merged[36..40], b"data");
        assert_eq!(
            u32::from_le_bytes([merged[40], merged[41], merged[42], merged[43]]),
            6
        );
        assert_eq!(&merged[44..], &[1, 2, 3, 4, 5, 6]);
    }
}
