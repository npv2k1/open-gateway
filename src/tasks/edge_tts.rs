//! Microsoft Edge "Read Aloud" WebSocket TTS adapter (no API key required).
//!
//! Uses Microsoft Edge's public Read Aloud endpoint (unofficial / no SLA).

use super::{resolve_mapped_param, AdapterFailureKind, AdapterResult, TtsVoiceInfo};
use crate::config::TaskTargetConfig;
use futures::{SinkExt, StreamExt};
use serde::Deserialize;
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::{OnceLock, RwLock};
use std::time::{Duration, Instant};
use tokio_tungstenite::connect_async;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::http::{HeaderName, HeaderValue};
use tokio_tungstenite::tungstenite::{Error as WsError, Message as WsMessage};

pub const DEFAULT_BASE_URL: &str = "https://speech.platform.bing.com";
pub const TRUSTED_CLIENT_TOKEN: &str = "6A5AA1D4EAFF4E9FB37E23D68491D6F4";
pub const DEFAULT_CHROMIUM_VERSION: &str = "130.0.2849.68";
pub const EDGE_ORIGIN: &str = "chrome-extension://jdiccldimpdaibmpdkjnbmckianbfold";
pub const WSS_PATH: &str = "/consumer/speech/synthesize/readaloud/edge/v1";
pub const VOICES_PATH: &str = "/consumer/speech/synthesize/readaloud/voices/list";
pub const OUTPUT_FORMAT_MP3: &str = "audio-24khz-48kbitrate-mono-mp3";

const WIN_EPOCH_OFFSET_SECS: i64 = 11_644_473_600;
const VOICES_CACHE_TTL_SECS: u64 = 3600;
const DEFAULT_MAX_ESCAPED_BYTES: usize = 3000;

static EDGE_CLOCK_SKEW_SECS: AtomicI64 = AtomicI64::new(0);

#[derive(Clone)]
struct CachedVoices {
    fetched_at: Instant,
    voices: Vec<TtsVoiceInfo>,
}

static EDGE_VOICES_CACHE: OnceLock<RwLock<HashMap<String, CachedVoices>>> = OnceLock::new();

fn voices_cache() -> &'static RwLock<HashMap<String, CachedVoices>> {
    EDGE_VOICES_CACHE.get_or_init(|| RwLock::new(HashMap::new()))
}

/// Generate the `Sec-MS-GEC` token for a Unix timestamp (seconds) plus clock skew.
///
/// Follows the `edge-tts` algorithm: Windows FILETIME ticks (since 1601-01-01) rounded
/// down to a 5-minute window, concatenated with `TRUSTED_CLIENT_TOKEN`, hashed with
/// SHA-256 and formatted as uppercase hexadecimal.
pub fn generate_sec_ms_gec(unix_secs: i64, clock_skew_secs: i64) -> String {
    let win_secs = unix_secs + clock_skew_secs + WIN_EPOCH_OFFSET_SECS;
    let rounded_secs = win_secs - win_secs.rem_euclid(300);
    let ticks: i128 = (rounded_secs as i128) * 10_000_000;

    let mut hasher = Sha256::new();
    hasher.update(format!("{ticks}{TRUSTED_CLIENT_TOKEN}").as_bytes());
    let digest = hasher.finalize();
    let mut hex = String::with_capacity(64);
    for byte in digest {
        use std::fmt::Write;
        let _ = write!(hex, "{byte:02X}");
    }
    hex
}

/// Escape XML special characters and strip invalid XML 1.0 control bytes for SSML payloads.
pub fn escape_ssml_text(input: &str) -> String {
    let mut out = String::with_capacity(input.len() + 16);
    for ch in input.chars() {
        if (ch as u32) < 0x20 && !matches!(ch, '\t' | '\n' | '\r') {
            continue;
        }
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            _ => out.push(ch),
        }
    }
    out
}

fn escaped_byte_len(s: &str) -> usize {
    let mut len = 0usize;
    for ch in s.chars() {
        if (ch as u32) < 0x20 && !matches!(ch, '\t' | '\n' | '\r') {
            continue;
        }
        len += match ch {
            '&' | '"' => 5,
            '\'' => 6,
            '<' | '>' => 4,
            _ => ch.len_utf8(),
        };
    }
    len
}

/// Split raw text into UTF-8 chunks whose XML-escaped size is at most `max_escaped_bytes`.
pub fn chunk_text_for_ssml(text: &str, max_escaped_bytes: usize) -> Vec<String> {
    let limit = max_escaped_bytes.max(16);
    if escaped_byte_len(text) <= limit {
        return vec![text.to_string()];
    }

    let mut chunks = Vec::new();
    let mut rest = text;
    while !rest.is_empty() {
        if escaped_byte_len(rest) <= limit {
            chunks.push(rest.to_string());
            break;
        }

        // Find longest UTF-8 prefix whose escaped size fits within `limit`.
        let mut fit_end = 0usize;
        let mut acc_escaped = 0usize;
        for (idx, ch) in rest.char_indices() {
            let char_esc = if (ch as u32) < 0x20 && !matches!(ch, '\t' | '\n' | '\r') {
                0
            } else {
                match ch {
                    '&' | '"' => 5,
                    '\'' => 6,
                    '<' | '>' => 4,
                    _ => ch.len_utf8(),
                }
            };
            if acc_escaped + char_esc > limit {
                break;
            }
            acc_escaped += char_esc;
            fit_end = idx + ch.len_utf8();
        }
        if fit_end == 0 {
            let mut it = rest.char_indices();
            let _ = it.next();
            fit_end = it.next().map(|(i, _)| i).unwrap_or(rest.len());
        }

        let window = &rest[..fit_end];
        let min_preferred = fit_end / 3;
        let split_at = find_preferred_break(window, min_preferred).unwrap_or(fit_end);
        let chunk = &rest[..split_at];
        if !chunk.trim().is_empty() || chunks.is_empty() {
            chunks.push(chunk.to_string());
        }
        rest = &rest[split_at..];
    }

    if chunks.is_empty() {
        chunks.push(String::new());
    }
    chunks
}

fn find_preferred_break(window: &str, min_pos: usize) -> Option<usize> {
    let mut best: Option<usize> = None;
    for pat in ["\n\n", "\n"] {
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

    for pat in [". ", "! ", "? ", "。", "！", "？", "; "] {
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

/// Map OpenAI voice aliases to Edge neural voices while preserving explicit Edge voices.
pub fn map_edge_voice(voice: &str) -> String {
    let trimmed = voice.trim();
    if trimmed.is_empty() {
        return "en-US-AriaNeural".to_string();
    }
    match trimmed.to_ascii_lowercase().as_str() {
        "alloy" => "en-US-AriaNeural".to_string(),
        "echo" => "en-US-GuyNeural".to_string(),
        "fable" => "en-GB-SoniaNeural".to_string(),
        "onyx" => "en-US-ChristopherNeural".to_string(),
        "nova" => "en-US-JennyNeural".to_string(),
        "shimmer" => "en-US-EmmaMultilingualNeural".to_string(),
        "ash" => "en-US-AndrewMultilingualNeural".to_string(),
        "coral" => "en-US-AvaMultilingualNeural".to_string(),
        "sage" => "en-US-BrianMultilingualNeural".to_string(),
        _ => trimmed.to_string(),
    }
}

/// Convert OpenAI numeric `speed` (`1.0` default) to an Edge SSML prosody rate string.
pub fn speed_to_edge_rate(speed: f64) -> String {
    let clamped = speed.clamp(0.25, 4.0);
    let pct = ((clamped - 1.0) * 100.0).round() as i64;
    let pct = pct.clamp(-100, 300);
    if pct >= 0 {
        format!("+{pct}%")
    } else {
        format!("{pct}%")
    }
}

/// Build the Edge User-Agent header derived from a Chromium version (e.g. `130.0.2849.68`).
pub fn edge_user_agent(chromium_version: &str) -> String {
    let major = chromium_version
        .trim()
        .split('.')
        .next()
        .filter(|s| !s.is_empty() && s.chars().all(|c| c.is_ascii_digit()))
        .unwrap_or("130");
    format!(
        "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/{major}.0.0.0 Safari/537.36 Edg/{major}.0.0.0"
    )
}

fn to_ws_scheme(base_url: &str) -> String {
    let trimmed = if base_url.trim().is_empty() {
        DEFAULT_BASE_URL
    } else {
        base_url.trim()
    }
    .trim_end_matches('/');
    if let Some(rest) = trimmed.strip_prefix("https://") {
        format!("wss://{rest}")
    } else if let Some(rest) = trimmed.strip_prefix("http://") {
        format!("ws://{rest}")
    } else if trimmed.starts_with("wss://") || trimmed.starts_with("ws://") {
        trimmed.to_string()
    } else {
        format!("wss://{trimmed}")
    }
}

fn to_http_scheme(base_url: &str) -> String {
    let trimmed = if base_url.trim().is_empty() {
        DEFAULT_BASE_URL
    } else {
        base_url.trim()
    }
    .trim_end_matches('/');
    let http = if let Some(rest) = trimmed.strip_prefix("wss://") {
        format!("https://{rest}")
    } else if let Some(rest) = trimmed.strip_prefix("ws://") {
        format!("http://{rest}")
    } else if trimmed.starts_with("https://") || trimmed.starts_with("http://") {
        trimmed.to_string()
    } else {
        format!("https://{trimmed}")
    };
    http.strip_suffix(WSS_PATH)
        .or_else(|| http.strip_suffix("/edge/v1"))
        .unwrap_or(&http)
        .trim_end_matches('/')
        .to_string()
}

/// Construct the authenticated Edge Read Aloud WebSocket URL with GEC parameters.
pub fn build_edge_ws_url(
    base_url: &str,
    chromium_version: &str,
    sec_ms_gec: &str,
    connection_id: &str,
) -> String {
    let ws_base = to_ws_scheme(base_url);
    let endpoint = if ws_base.contains("/consumer/speech/synthesize") {
        ws_base
    } else {
        format!("{ws_base}{WSS_PATH}")
    };
    let sep = if endpoint.contains('?') { '&' } else { '?' };
    format!(
        "{endpoint}{sep}TrustedClientToken={TRUSTED_CLIENT_TOKEN}&Sec-MS-GEC={sec_ms_gec}&Sec-MS-GEC-Version=1-{chromium_version}&ConnectionId={connection_id}"
    )
}

fn edge_timestamp_string() -> String {
    chrono::Utc::now()
        .format("%a %b %d %Y %H:%M:%S GMT+0000 (Coordinated Universal Time)")
        .to_string()
}

fn infer_xml_lang(voice: &str) -> String {
    let mut parts = voice.trim().split('-');
    match (parts.next(), parts.next()) {
        (Some(lang), Some(region))
            if (2..=3).contains(&lang.len())
                && lang.chars().all(|c| c.is_ascii_alphabetic())
                && (2..=4).contains(&region.len())
                && region.chars().all(|c| c.is_ascii_alphanumeric()) =>
        {
            format!("{lang}-{region}")
        }
        _ => "en-US".to_string(),
    }
}

fn build_speech_config_message(ts: &str) -> String {
    format!(
        "X-Timestamp:{ts}\r\nContent-Type:application/json; charset=utf-8\r\nPath:speech.config\r\n\r\n{{\"context\":{{\"synthesis\":{{\"audio\":{{\"metadataoptions\":{{\"sentenceBoundaryEnabled\":\"false\",\"wordBoundaryEnabled\":\"false\"}},\"outputFormat\":\"{OUTPUT_FORMAT_MP3}\"}}}}}}}}"
    )
}

fn build_ssml_message(
    request_id: &str,
    ts: &str,
    voice: &str,
    pitch: &str,
    rate: &str,
    volume: &str,
    escaped_text: &str,
) -> String {
    let lang = infer_xml_lang(voice);
    let safe_voice = escape_ssml_text(voice);
    let safe_pitch = escape_ssml_text(pitch);
    let safe_rate = escape_ssml_text(rate);
    let safe_volume = escape_ssml_text(volume);
    format!(
        "X-RequestId:{request_id}\r\nContent-Type:application/ssml+xml\r\nX-Timestamp:{ts}Z\r\nPath:ssml\r\n\r\n<speak version='1.0' xmlns='http://www.w3.org/2001/10/synthesis' xml:lang='{lang}'><voice name='{safe_voice}'><prosody pitch='{safe_pitch}' rate='{safe_rate}' volume='{safe_volume}'>{escaped_text}</prosody></voice></speak>"
    )
}

fn parse_audio_binary_frame(data: &[u8]) -> Option<&[u8]> {
    if data.len() < 2 {
        return None;
    }
    let header_len = u16::from_be_bytes([data[0], data[1]]) as usize;
    let body_start = 2usize.checked_add(header_len)?;
    if body_start > data.len() {
        return None;
    }
    let header_str = std::str::from_utf8(&data[2..body_start]).ok()?;
    let is_audio = header_str
        .lines()
        .any(|line| line.trim().eq_ignore_ascii_case("Path:audio"));
    if is_audio {
        Some(&data[body_start..])
    } else {
        None
    }
}

fn build_ws_request(
    url: &str,
    chromium_version: &str,
    static_headers: &HashMap<String, String>,
) -> Result<
    tokio_tungstenite::tungstenite::http::Request<()>,
    (Option<u16>, String, AdapterFailureKind),
> {
    let mut req = url.into_client_request().map_err(|e| {
        (
            Some(500),
            format!("Invalid Edge TTS WebSocket URL: {e}"),
            AdapterFailureKind::RetryKeyAndTarget,
        )
    })?;
    let headers = req.headers_mut();
    headers.insert("Origin", HeaderValue::from_static(EDGE_ORIGIN));
    headers.insert("Pragma", HeaderValue::from_static("no-cache"));
    headers.insert("Cache-Control", HeaderValue::from_static("no-cache"));
    headers.insert(
        "Accept-Encoding",
        HeaderValue::from_static("gzip, deflate, br"),
    );
    headers.insert(
        "Accept-Language",
        HeaderValue::from_static("en-US,en;q=0.9"),
    );
    if let Ok(ua) = HeaderValue::from_str(&edge_user_agent(chromium_version)) {
        headers.insert("User-Agent", ua);
    }
    for (k, v) in static_headers {
        if let (Ok(hn), Ok(hv)) = (
            HeaderName::from_bytes(k.as_bytes()),
            HeaderValue::from_str(v),
        ) {
            headers.insert(hn, hv);
        }
    }
    Ok(req)
}

async fn synthesize_chunk(
    base_url: &str,
    chromium_version: &str,
    static_headers: &HashMap<String, String>,
    voice: &str,
    pitch: &str,
    rate: &str,
    volume: &str,
    escaped_text: &str,
    timeout: Duration,
) -> Result<Vec<u8>, (Option<u16>, String, AdapterFailureKind)> {
    let mut retried_skew = false;
    loop {
        let connection_id = uuid::Uuid::new_v4().simple().to_string();
        let request_id = uuid::Uuid::new_v4().simple().to_string();
        let now_unix = chrono::Utc::now().timestamp();
        let skew = EDGE_CLOCK_SKEW_SECS.load(Ordering::Relaxed);
        let gec = generate_sec_ms_gec(now_unix, skew);
        let ws_url = build_edge_ws_url(base_url, chromium_version, &gec, &connection_id);
        let req = build_ws_request(&ws_url, chromium_version, static_headers)?;

        let conn_res = tokio::time::timeout(timeout, connect_async(req)).await;
        let ws_stream = match conn_res {
            Ok(Ok((stream, _))) => stream,
            Ok(Err(WsError::Http(resp))) => {
                let code = resp.status().as_u16();
                if code == 403 && !retried_skew {
                    if let Some(server_secs) = resp
                        .headers()
                        .get("date")
                        .and_then(|v| v.to_str().ok())
                        .and_then(|s| chrono::DateTime::parse_from_rfc2822(s).ok())
                        .map(|dt| dt.timestamp())
                    {
                        EDGE_CLOCK_SKEW_SECS.store(
                            server_secs - chrono::Utc::now().timestamp(),
                            Ordering::Relaxed,
                        );
                        retried_skew = true;
                        continue;
                    }
                }
                return Err((
                    Some(code),
                    format!("Edge TTS WebSocket handshake failed with HTTP {code}"),
                    AdapterFailureKind::RetryKeyAndTarget,
                ));
            }
            Ok(Err(e)) => {
                return Err((
                    Some(502),
                    format!("Edge TTS WebSocket connection failed: {e}"),
                    AdapterFailureKind::RetryKeyAndTarget,
                ));
            }
            Err(_) => {
                return Err((
                    Some(504),
                    "Edge TTS WebSocket connection timed out".to_string(),
                    AdapterFailureKind::RetryKeyAndTarget,
                ));
            }
        };

        let (mut write, mut read) = ws_stream.split();
        let ts = edge_timestamp_string();
        let cfg_msg = build_speech_config_message(&ts);
        let ssml_msg =
            build_ssml_message(&request_id, &ts, voice, pitch, rate, volume, escaped_text);

        if let Err(e) = write.send(WsMessage::Text(cfg_msg)).await {
            return Err((
                Some(502),
                format!("Failed sending Edge speech.config: {e}"),
                AdapterFailureKind::RetryKeyAndTarget,
            ));
        }
        if let Err(e) = write.send(WsMessage::Text(ssml_msg)).await {
            return Err((
                Some(502),
                format!("Failed sending Edge SSML: {e}"),
                AdapterFailureKind::RetryKeyAndTarget,
            ));
        }

        let mut chunk_audio = Vec::new();
        let recv_fut = async {
            while let Some(frame) = read.next().await {
                match frame {
                    Ok(WsMessage::Binary(bin)) => {
                        if let Some(audio_slice) = parse_audio_binary_frame(&bin) {
                            chunk_audio.extend_from_slice(audio_slice);
                        }
                    }
                    Ok(WsMessage::Text(txt)) => {
                        if txt.contains("Path:turn.end") {
                            break;
                        }
                    }
                    Ok(WsMessage::Close(_)) => break,
                    Ok(WsMessage::Ping(payload)) => {
                        let _ = write.send(WsMessage::Pong(payload)).await;
                    }
                    Ok(_) => {}
                    Err(e) => {
                        return Err((
                            Some(502),
                            format!("Edge TTS WebSocket stream error: {e}"),
                            AdapterFailureKind::RetryKeyAndTarget,
                        ));
                    }
                }
            }
            Ok::<_, (Option<u16>, String, AdapterFailureKind)>(())
        };

        match tokio::time::timeout(timeout, recv_fut).await {
            Ok(Ok(())) => return Ok(chunk_audio),
            Ok(Err(e)) => return Err(e),
            Err(_) => {
                return Err((
                    Some(504),
                    "Edge TTS synthesis timed out waiting for turn.end".to_string(),
                    AdapterFailureKind::RetryKeyAndTarget,
                ));
            }
        }
    }
}

/// Synthesize speech using Microsoft Edge Read Aloud WebSocket protocol.
pub(crate) async fn synthesize_edge_tts(
    target: &TaskTargetConfig,
    base_url: &str,
    static_headers: &HashMap<String, String>,
    input: &Value,
    timeout: Duration,
) -> Result<(u16, AdapterResult), (Option<u16>, String, AdapterFailureKind)> {
    let text = input
        .get("text")
        .or_else(|| input.get("input"))
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())
        .ok_or_else(|| {
            (
                Some(400),
                "Missing 'text' for Edge TTS task".to_string(),
                AdapterFailureKind::ClientInvalid,
            )
        })?;

    let format = resolve_mapped_param("format", input, target, Some("mp3"))
        .unwrap_or_else(|| "mp3".to_string());
    if !format.trim().eq_ignore_ascii_case("mp3") {
        return Err((
            Some(400),
            format!(
                "Edge TTS only supports 'mp3' response_format (got '{}')",
                format
            ),
            AdapterFailureKind::ClientInvalid,
        ));
    }

    let raw_voice = resolve_mapped_param("voice", input, target, None)
        .or_else(|| {
            let m = target.model.trim();
            (!m.is_empty() && !m.eq_ignore_ascii_case("default")).then(|| m.to_string())
        })
        .unwrap_or_else(|| "en-US-AriaNeural".to_string());
    let voice = map_edge_voice(&raw_voice);

    let rate = input
        .get("rate")
        .and_then(Value::as_str)
        .map(str::to_string)
        .or_else(|| {
            input
                .get("speed")
                .or_else(|| target.static_params.get("speed"))
                .and_then(Value::as_f64)
                .map(speed_to_edge_rate)
        })
        .or_else(|| {
            target
                .static_params
                .get("rate")
                .and_then(Value::as_str)
                .map(str::to_string)
        })
        .unwrap_or_else(|| "+0%".to_string());

    let pitch = input
        .get("pitch")
        .and_then(Value::as_str)
        .or_else(|| target.static_params.get("pitch").and_then(Value::as_str))
        .unwrap_or("+0Hz")
        .to_string();

    let volume = input
        .get("volume")
        .and_then(Value::as_str)
        .or_else(|| target.static_params.get("volume").and_then(Value::as_str))
        .unwrap_or("+0%")
        .to_string();

    let chromium_version = target
        .static_params
        .get("chromium_version")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(DEFAULT_CHROMIUM_VERSION);

    let effective_base = if base_url.trim().is_empty() {
        DEFAULT_BASE_URL
    } else {
        base_url.trim()
    };

    let chunks = chunk_text_for_ssml(text, DEFAULT_MAX_ESCAPED_BYTES);
    let mut audio_out = Vec::new();
    for chunk in chunks {
        let escaped = escape_ssml_text(&chunk);
        if escaped.trim().is_empty() {
            continue;
        }
        let part = synthesize_chunk(
            effective_base,
            chromium_version,
            static_headers,
            &voice,
            &pitch,
            &rate,
            &volume,
            &escaped,
            timeout,
        )
        .await?;
        audio_out.extend_from_slice(&part);
    }

    if audio_out.is_empty() {
        return Err((
            Some(502),
            "Edge TTS upstream closed without returning audio frames".to_string(),
            AdapterFailureKind::RetryKeyAndTarget,
        ));
    }

    Ok((
        200,
        AdapterResult::Binary {
            bytes: audio_out,
            content_type: "audio/mpeg".to_string(),
            format: "mp3".to_string(),
        },
    ))
}

#[derive(Deserialize)]
struct EdgeVoiceRaw {
    #[serde(rename = "ShortName")]
    short_name: String,
    #[serde(rename = "FriendlyName", default)]
    friendly_name: String,
    #[serde(rename = "Locale", default)]
    locale: String,
    #[serde(rename = "Gender", default)]
    gender: String,
}

/// Fetch Microsoft Edge TTS voices from `voices/list`, cached per base URL for 1 hour.
pub(crate) async fn fetch_edge_voices(
    client: &reqwest::Client,
    provider_id: &str,
    base_url: &str,
    chromium_version: Option<&str>,
    force_refresh: bool,
) -> anyhow::Result<Vec<TtsVoiceInfo>> {
    let http_base = to_http_scheme(base_url);
    if !force_refresh {
        if let Ok(guard) = voices_cache().read() {
            if let Some(entry) = guard.get(&http_base) {
                if entry.fetched_at.elapsed() < Duration::from_secs(VOICES_CACHE_TTL_SECS) {
                    return Ok(entry.voices.clone());
                }
            }
        }
    }

    let chrom = chromium_version
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(DEFAULT_CHROMIUM_VERSION);
    let url = format!("{http_base}{VOICES_PATH}?trustedclienttoken={TRUSTED_CLIENT_TOKEN}");
    let resp = client
        .get(&url)
        .header("Origin", EDGE_ORIGIN)
        .header("User-Agent", edge_user_agent(chrom))
        .timeout(Duration::from_secs(15))
        .send()
        .await?;
    if !resp.status().is_success() {
        anyhow::bail!("Edge voices list returned HTTP {}", resp.status().as_u16());
    }
    let raw: Vec<EdgeVoiceRaw> = resp.json().await?;
    let voices: Vec<TtsVoiceInfo> = raw
        .into_iter()
        .map(|v| TtsVoiceInfo {
            id: v.short_name.clone(),
            name: if v.friendly_name.is_empty() {
                v.short_name
            } else {
                v.friendly_name
            },
            language: v.locale,
            gender: (!v.gender.is_empty()).then_some(v.gender),
            provider: provider_id.to_string(),
            format: "edge_tts".to_string(),
        })
        .collect();

    if let Ok(mut guard) = voices_cache().write() {
        guard.insert(
            http_base,
            CachedVoices {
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
    fn sec_ms_gec_matches_known_fixed_clock_vector() {
        // 2024-01-01T00:02:00Z -> unix 1704067320 -> rounds down cleanly to 1704067200
        let a = generate_sec_ms_gec(1_704_067_320, 0);
        let b = generate_sec_ms_gec(1_704_067_200, 0);
        assert_eq!(a, b);
        assert_eq!(a.len(), 64);
        assert!(a
            .chars()
            .all(|c| c.is_ascii_digit() || ('A'..='F').contains(&c)));
        // Verify exact value against precomputed integer ticks + token
        let win_secs = 1_704_067_200_i64 + 11_644_473_600_i64;
        let expected_input = format!("{}0000000{TRUSTED_CLIENT_TOKEN}", win_secs);
        let digest = Sha256::digest(expected_input.as_bytes());
        let expected_hex: String = digest.iter().map(|byte| format!("{byte:02X}")).collect();
        assert_eq!(a, expected_hex);
        // 5-minute boundary transition changes token
        assert_ne!(a, generate_sec_ms_gec(1_704_067_500, 0));
        // Clock skew shifts the bucket cleanly
        assert_eq!(generate_sec_ms_gec(1_704_067_100, 120), b);
    }

    #[test]
    fn ssml_escaping_handles_xml_entities_and_control_chars() {
        let raw = "Hello & <world> \"A\" 'B'\x01\x07\nLine2";
        assert_eq!(
            escape_ssml_text(raw),
            "Hello &amp; &lt;world&gt; &quot;A&quot; &apos;B&apos;\nLine2"
        );
    }

    #[test]
    fn ssml_chunking_respects_escaped_byte_budget_and_utf8() {
        let text = "Xin chào & tạm biệt. ".repeat(250);
        let chunks = chunk_text_for_ssml(&text, 500);
        assert!(chunks.len() > 1);
        for chunk in &chunks {
            assert!(escape_ssml_text(chunk).len() <= 500);
        }
        assert_eq!(chunks.concat().len(), text.len());
    }

    #[test]
    fn voice_and_speed_mapping_behave_as_expected() {
        assert_eq!(map_edge_voice("alloy"), "en-US-AriaNeural");
        assert_eq!(map_edge_voice("vi-VN-HoaiMyNeural"), "vi-VN-HoaiMyNeural");
        assert_eq!(speed_to_edge_rate(1.0), "+0%");
        assert_eq!(speed_to_edge_rate(1.25), "+25%");
        assert_eq!(speed_to_edge_rate(0.8), "-20%");
    }

    #[test]
    fn build_ws_url_handles_http_and_ws_schemes() {
        let u1 = build_edge_ws_url(
            "https://speech.platform.bing.com",
            "131.0.2903.51",
            "ABCDEF",
            "conn1",
        );
        assert!(u1.starts_with(
            "wss://speech.platform.bing.com/consumer/speech/synthesize/readaloud/edge/v1?"
        ));
        assert!(u1.contains("Sec-MS-GEC=ABCDEF"));
        assert!(u1.contains("Sec-MS-GEC-Version=1-131.0.2903.51"));
        assert!(u1.contains("ConnectionId=conn1"));
    }
}
