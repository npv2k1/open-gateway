use crate::tasks::*;

impl TaskGateway {
    pub(in crate::tasks) async fn invoke_adapter(
        &self,
        target: &TaskTargetConfig,
        base_url: &str,
        static_headers: &HashMap<String, String>,
        key: &ResolvedProviderKey,
        input: &Value,
        timeout: Duration,
    ) -> Result<(u16, AdapterResult), (Option<u16>, String, AdapterFailureKind)> {
        let base = base_url.trim_end_matches('/');

        let default_auth = |req: reqwest::RequestBuilder,
                            def_hdr: &str,
                            def_prefix: &str|
         -> reqwest::RequestBuilder {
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
                .unwrap_or(def_hdr);
            let prefix = target
                .auth_prefix
                .as_deref()
                .or(key.oauth_header_prefix.as_deref())
                .unwrap_or(def_prefix);
            let val = if prefix.is_empty()
                || sec
                    .to_ascii_lowercase()
                    .starts_with(&prefix.to_ascii_lowercase())
            {
                sec.clone()
            } else {
                format!("{}{}", prefix, sec)
            };
            req.header(hdr_name, val)
        };

        let append_query_key = |mut url: String| -> String {
            if let (Some(qp), Some(ref sec)) = (&key.query_param_name, &key.secret) {
                let encoded =
                    percent_encoding::utf8_percent_encode(sec, percent_encoding::NON_ALPHANUMERIC)
                        .to_string();
                url.push(if url.contains('?') { '&' } else { '?' });
                url.push_str(&format!("{}={}", qp, encoded));
            }
            url
        };

        let apply_headers = |mut req: reqwest::RequestBuilder| -> reqwest::RequestBuilder {
            for (k, v) in static_headers {
                req = req.header(k.as_str(), v.as_str());
            }
            for (k, v) in &key.oauth_extra_headers {
                req = req.header(k.as_str(), v.as_str());
            }
            req.timeout(timeout)
        };

        match target.adapter {
            TaskAdapter::OpenaiTts => {
                let text = input
                    .get("text")
                    .or_else(|| input.get("input"))
                    .and_then(Value::as_str)
                    .ok_or_else(|| {
                        (
                            Some(400),
                            "Missing 'text' for TTS task".into(),
                            AdapterFailureKind::ClientInvalid,
                        )
                    })?;
                let voice = resolve_mapped_param("voice", input, target, Some("alloy")).unwrap();
                let format = resolve_mapped_param("format", input, target, Some("mp3")).unwrap();
                let url = append_query_key(format!("{}/audio/speech", base));
                let mut payload = json!({
                    "model": target.model,
                    "input": text,
                    "voice": voice,
                    "response_format": format,
                });
                if let Some(sp) = input
                    .get("speed")
                    .or_else(|| target.static_params.get("speed"))
                    .and_then(Value::as_f64)
                {
                    payload["speed"] = json!(sp);
                }
                let req = apply_headers(default_auth(
                    self.client.post(&url),
                    "Authorization",
                    "Bearer ",
                ))
                .json(&payload);
                read_binary_response(req, &format, &format!("audio/{}", format)).await
            }

            TaskAdapter::ElevenlabsTts => {
                let text = input
                    .get("text")
                    .or_else(|| input.get("input"))
                    .and_then(Value::as_str)
                    .ok_or_else(|| {
                        (
                            Some(400),
                            "Missing 'text' for ElevenLabs TTS".into(),
                            AdapterFailureKind::ClientInvalid,
                        )
                    })?;
                let voice_id =
                    resolve_mapped_param("voice", input, target, Some("21m00Tcm4TlvDq8ikWAM"))
                        .unwrap();
                let format = resolve_mapped_param("format", input, target, Some("mp3")).unwrap();
                let path = if base.contains("/v1") {
                    format!("{}/text-to-speech/{}", base, voice_id)
                } else {
                    format!("{}/v1/text-to-speech/{}", base, voice_id)
                };
                let url = append_query_key(path);
                let mut payload = json!({
                    "text": text,
                    "model_id": if target.model.is_empty() { "eleven_multilingual_v2" } else { &target.model },
                });
                if let Some(vs) = target.static_params.get("voice_settings") {
                    payload["voice_settings"] = vs.clone();
                }
                let req = apply_headers(default_auth(self.client.post(&url), "xi-api-key", ""))
                    .json(&payload);
                read_binary_response(req, &format, &format!("audio/{}", format)).await
            }

            TaskAdapter::GeminiTts => {
                let text = input
                    .get("text")
                    .or_else(|| input.get("input"))
                    .and_then(Value::as_str)
                    .ok_or_else(|| {
                        (
                            Some(400),
                            "Missing 'text' for Gemini TTS".into(),
                            AdapterFailureKind::ClientInvalid,
                        )
                    })?;
                let voice = resolve_mapped_param("voice", input, target, Some("Kore")).unwrap();
                let path = if base.contains("/v1beta") || base.contains("/v1") {
                    format!("{}/models/{}:generateContent", base, target.model)
                } else {
                    format!("{}/v1beta/models/{}:generateContent", base, target.model)
                };
                let url = append_query_key(path);
                let payload = json!({
                    "contents": [{ "parts": [{ "text": text }] }],
                    "generationConfig": {
                        "responseModalities": ["AUDIO"],
                        "speechConfig": {
                            "voiceConfig": {
                                "prebuiltVoiceConfig": { "voiceName": voice }
                            }
                        }
                    }
                });
                let (sc, json_resp) = send_json_upstream(
                    apply_headers(default_auth(self.client.post(&url), "x-goog-api-key", ""))
                        .json(&payload),
                )
                .await?;

                let inline = json_resp
                    .get("candidates")
                    .and_then(|c| c.get(0))
                    .and_then(|c| c.get("content"))
                    .and_then(|c| c.get("parts"))
                    .and_then(|p| p.get(0))
                    .and_then(|p| p.get("inlineData"));
                if let Some(in_d) = inline {
                    let b64 = in_d.get("data").and_then(Value::as_str).unwrap_or("");
                    let mime = in_d
                        .get("mimeType")
                        .and_then(Value::as_str)
                        .unwrap_or("audio/wav");
                    let raw = base64::engine::general_purpose::STANDARD
                        .decode(b64)
                        .map_err(|e| {
                            (
                                Some(502),
                                format!("Invalid base64 from Gemini TTS: {}", e),
                                AdapterFailureKind::RetryKeyAndTarget,
                            )
                        })?;
                    let fmt = mime.split('/').nth(1).unwrap_or("wav").to_string();
                    Ok((
                        sc,
                        AdapterResult::Binary {
                            bytes: raw,
                            content_type: mime.to_string(),
                            format: fmt,
                        },
                    ))
                } else {
                    Ok((sc, AdapterResult::Json(json_resp)))
                }
            }

            TaskAdapter::EdgeTts => {
                edge_tts::synthesize_edge_tts(target, base_url, static_headers, input, timeout)
                    .await
            }

            TaskAdapter::GoogleTts => {
                google_tts::synthesize_google_tts(
                    &self.client,
                    target,
                    base_url,
                    static_headers,
                    key,
                    input,
                    timeout,
                )
                .await
            }

            TaskAdapter::OpenaiStt | TaskAdapter::GroqStt => {
                let is_groq = matches!(target.adapter, TaskAdapter::GroqStt);
                let b64 = input
                    .get("audio_base64")
                    .and_then(Value::as_str)
                    .ok_or_else(|| {
                        (
                            Some(400),
                            "Missing 'audio_base64' for STT task".into(),
                            AdapterFailureKind::ClientInvalid,
                        )
                    })?;
                let raw_audio = base64::engine::general_purpose::STANDARD
                    .decode(b64)
                    .map_err(|e| {
                        (
                            Some(400),
                            format!("Invalid audio_base64: {}", e),
                            AdapterFailureKind::ClientInvalid,
                        )
                    })?;
                let fmt = resolve_mapped_param("format", input, target, Some("wav")).unwrap();
                let model = if target.model.trim().is_empty() {
                    if is_groq {
                        "whisper-large-v3-turbo".to_string()
                    } else {
                        "whisper-1".to_string()
                    }
                } else {
                    target.model.clone()
                };
                let mut fields = vec![("model", model)];
                if let Some(lang) = resolve_mapped_param("language", input, target, None) {
                    fields.push(("language", lang));
                }
                if let Some(p) = input.get("prompt").and_then(Value::as_str) {
                    fields.push(("prompt", p.to_string()));
                }
                let default_resp_fmt = if is_groq { Some("verbose_json") } else { None };
                if let Some(rf) =
                    resolve_mapped_param("response_format", input, target, default_resp_fmt)
                {
                    fields.push(("response_format", rf));
                }
                if let Some(temp) = resolve_mapped_param("temperature", input, target, None) {
                    fields.push(("temperature", temp));
                }
                let boundary = format!("ogstt{}", uuid::Uuid::new_v4().simple());
                let body = build_multipart_audio(
                    &boundary,
                    &raw_audio,
                    &format!("audio.{}", fmt),
                    &format!("audio/{}", fmt),
                    &fields,
                );
                let effective_base = if is_groq && base.is_empty() {
                    "https://api.groq.com/openai/v1"
                } else {
                    base
                };
                let url = append_query_key(format!("{}/audio/transcriptions", effective_base));
                let req = apply_headers(default_auth(
                    self.client.post(&url),
                    "Authorization",
                    "Bearer ",
                ))
                .header(
                    "Content-Type",
                    format!("multipart/form-data; boundary={}", boundary),
                )
                .body(body);
                let (sc, json_resp) = send_json_upstream(req).await?;
                let duration = json_resp
                    .get("duration")
                    .cloned()
                    .filter(|v| !v.is_null())
                    .or_else(|| {
                        json_resp
                            .get("segments")
                            .and_then(Value::as_array)
                            .and_then(|segs| {
                                segs.iter()
                                    .filter_map(|s| s.get("end").and_then(Value::as_f64))
                                    .reduce(f64::max)
                            })
                            .map(|d| json!(d))
                    })
                    .unwrap_or(Value::Null);
                Ok((
                    sc,
                    AdapterResult::Json(json!({
                        "text": json_resp.get("text").and_then(Value::as_str).unwrap_or(""),
                        "language": json_resp.get("language").cloned().unwrap_or(Value::Null),
                        "duration_seconds": duration,
                    })),
                ))
            }

            TaskAdapter::DeepgramStt => {
                let b64 = input
                    .get("audio_base64")
                    .and_then(Value::as_str)
                    .ok_or_else(|| {
                        (
                            Some(400),
                            "Missing 'audio_base64' for Deepgram STT".into(),
                            AdapterFailureKind::ClientInvalid,
                        )
                    })?;
                let raw_audio = base64::engine::general_purpose::STANDARD
                    .decode(b64)
                    .map_err(|e| {
                        (
                            Some(400),
                            format!("Invalid audio_base64: {}", e),
                            AdapterFailureKind::ClientInvalid,
                        )
                    })?;
                let fmt = resolve_mapped_param("format", input, target, Some("wav")).unwrap();
                let mut url = format!("{}/listen?model={}", base, target.model);
                if let Some(lang) = resolve_mapped_param("language", input, target, None) {
                    url.push_str(&format!("&language={}", lang));
                }
                url = append_query_key(url);
                let req = apply_headers(default_auth(
                    self.client.post(&url),
                    "Authorization",
                    "Token ",
                ))
                .header("Content-Type", format!("audio/{}", fmt))
                .body(raw_audio);
                let (sc, json_resp) = send_json_upstream(req).await?;
                let transcript = json_resp
                    .pointer("/results/channels/0/alternatives/0/transcript")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string();
                let dur = json_resp
                    .pointer("/metadata/duration")
                    .cloned()
                    .unwrap_or(Value::Null);
                Ok((
                    sc,
                    AdapterResult::Json(json!({
                        "text": transcript,
                        "language": input.get("language").cloned().unwrap_or(Value::Null),
                        "duration_seconds": dur
                    })),
                ))
            }

            TaskAdapter::GeminiStt => {
                let b64 = input
                    .get("audio_base64")
                    .and_then(Value::as_str)
                    .ok_or_else(|| {
                        (
                            Some(400),
                            "Missing 'audio_base64' for Gemini STT".into(),
                            AdapterFailureKind::ClientInvalid,
                        )
                    })?;
                let fmt = resolve_mapped_param("format", input, target, Some("wav")).unwrap();
                let model = if target.model.trim().is_empty() {
                    "gemini-2.5-flash"
                } else {
                    target.model.trim()
                };
                let mut instruction =
                    String::from("Transcribe this audio accurately. Output only the transcript.");
                if let Some(lang) = resolve_mapped_param("language", input, target, None)
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty())
                {
                    instruction.push_str(&format!(" Language: {}.", lang));
                }
                if let Some(ctx) = input
                    .get("prompt")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    instruction.push_str(&format!(" Context: {}", ctx));
                }
                let path = if base.contains("/v1beta") || base.contains("/v1") {
                    format!("{}/models/{}:generateContent", base, model)
                } else {
                    format!("{}/v1beta/models/{}:generateContent", base, model)
                };
                let url = append_query_key(path);
                let payload = json!({
                    "contents": [{
                        "role": "user",
                        "parts": [
                            { "text": instruction },
                            { "inlineData": { "mimeType": format!("audio/{}", fmt), "data": b64 } }
                        ]
                    }]
                });
                let (sc, json_resp) = send_json_upstream(
                    apply_headers(default_auth(self.client.post(&url), "x-goog-api-key", ""))
                        .json(&payload),
                )
                .await?;
                let text = json_resp
                    .pointer("/candidates/0/content/parts/0/text")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .trim()
                    .to_string();
                Ok((
                    sc,
                    AdapterResult::Json(json!({
                        "text": text,
                        "language": input.get("language").cloned().unwrap_or(Value::Null),
                        "duration_seconds": Value::Null
                    })),
                ))
            }

            TaskAdapter::GcloudStt => {
                let b64 = input
                    .get("audio_base64")
                    .and_then(Value::as_str)
                    .ok_or_else(|| {
                        (
                            Some(400),
                            "Missing 'audio_base64' for Google Cloud STT".into(),
                            AdapterFailureKind::ClientInvalid,
                        )
                    })?;
                let fmt = resolve_mapped_param("format", input, target, Some("wav"))
                    .unwrap()
                    .to_ascii_lowercase();
                let lang = normalize_gcloud_language(
                    resolve_mapped_param("language", input, target, None).as_deref(),
                );
                let model = target.model.trim();
                let project_id = resolve_mapped_param("project_id", input, target, None)
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty());
                let api_version = resolve_mapped_param("api_version", input, target, None)
                    .map(|s| s.trim().to_ascii_lowercase());
                let is_v2 = api_version.as_deref() == Some("v2")
                    || model.starts_with("chirp")
                    || base.contains("/v2/")
                    || project_id.is_some();

                let effective_base = if base.is_empty() {
                    "https://speech.googleapis.com"
                } else {
                    base
                };

                let (url, payload) = if is_v2 {
                    let location = resolve_mapped_param("location", input, target, Some("global"))
                        .unwrap()
                        .trim()
                        .to_string();
                    let recognizer = resolve_mapped_param("recognizer", input, target, Some("_"))
                        .unwrap()
                        .trim()
                        .to_string();
                    let full_url = if effective_base.ends_with(":recognize") {
                        effective_base.to_string()
                    } else {
                        let proj = project_id.ok_or_else(|| {
                            (
                                Some(400),
                                "Google Cloud STT v2 requires 'project_id' in static_params or input"
                                    .into(),
                                AdapterFailureKind::ClientInvalid,
                            )
                        })?;
                        let host_base = if location != "global"
                            && effective_base == "https://speech.googleapis.com"
                        {
                            format!("https://{}-speech.googleapis.com", location)
                        } else {
                            effective_base.to_string()
                        };
                        format!(
                            "{}/v2/projects/{}/locations/{}/recognizers/{}:recognize",
                            host_base, proj, location, recognizer
                        )
                    };
                    let v2_model = if model.is_empty() { "chirp_3" } else { model };
                    let mut cfg = json!({
                        "autoDecodingConfig": {},
                        "languageCodes": [lang],
                        "model": v2_model,
                    });
                    if target
                        .static_params
                        .get("enable_automatic_punctuation")
                        .and_then(Value::as_bool)
                        != Some(false)
                    {
                        cfg["features"] = json!({ "enableAutomaticPunctuation": true });
                    }
                    (
                        append_query_key(full_url),
                        json!({
                            "config": cfg,
                            "content": b64,
                        }),
                    )
                } else {
                    let full_url = if effective_base.ends_with(":recognize") {
                        effective_base.to_string()
                    } else if effective_base.ends_with("/v1") {
                        format!("{}/speech:recognize", effective_base)
                    } else {
                        format!("{}/v1/speech:recognize", effective_base)
                    };
                    let mut cfg = Map::new();
                    cfg.insert("languageCode".into(), json!(lang));
                    cfg.insert("enableAutomaticPunctuation".into(), json!(true));
                    if !model.is_empty() {
                        cfg.insert("model".into(), json!(model));
                    }
                    match fmt.as_str() {
                        "mp3" => {
                            cfg.insert("encoding".into(), json!("MP3"));
                        }
                        "ogg" | "opus" => {
                            cfg.insert("encoding".into(), json!("OGG_OPUS"));
                        }
                        "webm" => {
                            cfg.insert("encoding".into(), json!("WEBM_OPUS"));
                        }
                        // wav / flac carry headers that Cloud STT v1 reads automatically
                        _ => {}
                    }
                    if let Some(sr) = input
                        .get("sample_rate_hertz")
                        .or_else(|| target.static_params.get("sample_rate_hertz"))
                        .and_then(Value::as_u64)
                    {
                        cfg.insert("sampleRateHertz".into(), json!(sr));
                    }
                    if let Some(prompt) = input
                        .get("prompt")
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                    {
                        cfg.insert("speechContexts".into(), json!([{ "phrases": [prompt] }]));
                    }
                    (
                        append_query_key(full_url),
                        json!({
                            "config": Value::Object(cfg),
                            "audio": { "content": b64 },
                        }),
                    )
                };

                let use_bearer = key.oauth_connection_id.is_some()
                    || key.secret.as_deref().is_some_and(|s| {
                        s.starts_with("ya29.")
                            || (s.len() >= 7 && s[..7].eq_ignore_ascii_case("bearer "))
                    });
                let req = self.client.post(&url);
                let req = if use_bearer {
                    default_auth(req, "Authorization", "Bearer ")
                } else {
                    default_auth(req, "x-goog-api-key", "")
                };
                let (sc, json_resp) = send_json_upstream(apply_headers(req).json(&payload)).await?;

                let transcript = json_resp
                    .get("results")
                    .and_then(Value::as_array)
                    .map(|results| {
                        results
                            .iter()
                            .filter_map(|r| {
                                r.pointer("/alternatives/0/transcript")
                                    .and_then(Value::as_str)
                                    .map(str::trim)
                                    .filter(|s| !s.is_empty())
                            })
                            .collect::<Vec<_>>()
                            .join(" ")
                    })
                    .unwrap_or_default();
                let resp_lang = json_resp
                    .pointer("/results/0/languageCode")
                    .and_then(Value::as_str)
                    .map(|s| json!(s))
                    .unwrap_or_else(|| json!(lang));
                let duration =
                    parse_gcloud_duration_secs(json_resp.pointer("/metadata/totalBilledTime"))
                        .or_else(|| {
                            json_resp
                                .get("results")
                                .and_then(Value::as_array)
                                .and_then(|results| {
                                    results
                                        .iter()
                                        .filter_map(|r| {
                                            parse_gcloud_duration_secs(
                                                r.get("resultEndTime")
                                                    .or_else(|| r.get("resultEndOffset")),
                                            )
                                        })
                                        .reduce(f64::max)
                                })
                        })
                        .map(|d| json!(d))
                        .unwrap_or(Value::Null);

                Ok((
                    sc,
                    AdapterResult::Json(json!({
                        "text": transcript,
                        "language": resp_lang,
                        "duration_seconds": duration
                    })),
                ))
            }

            TaskAdapter::GeminiLiveTranscribeStt => Err((
                Some(400),
                "Gemini Live Transcribe requires WebSocket streaming: use GET /audio/stream on the STT gateway or GET /v1/tasks/<task_id>/stream"
                    .into(),
                AdapterFailureKind::ClientInvalid,
            )),

            TaskAdapter::GeminiLiveStt | TaskAdapter::DeepgramLiveStt => Err((
                Some(400),
                "Adapter requires WebSocket streaming endpoint: GET /v1/tasks/<task_id>/stream"
                    .into(),
                AdapterFailureKind::ClientInvalid,
            )),

            TaskAdapter::OpenaiImage => {
                let prompt = input
                    .get("prompt")
                    .or_else(|| input.get("text"))
                    .and_then(Value::as_str)
                    .ok_or_else(|| {
                        (
                            Some(400),
                            "Missing 'prompt' for image task".into(),
                            AdapterFailureKind::ClientInvalid,
                        )
                    })?;
                let size = resolve_mapped_param("size", input, target, Some("1024x1024")).unwrap();
                let n = input.get("n").and_then(Value::as_u64).unwrap_or(1);
                let url = append_query_key(format!("{}/images/generations", base));
                let payload = json!({
                    "model": target.model,
                    "prompt": prompt,
                    "size": size,
                    "n": n,
                });
                let (sc, json_resp) = send_json_upstream(
                    apply_headers(default_auth(
                        self.client.post(&url),
                        "Authorization",
                        "Bearer ",
                    ))
                    .json(&payload),
                )
                .await?;
                let images: Vec<Value> = json_resp
                    .get("data")
                    .and_then(Value::as_array)
                    .cloned()
                    .unwrap_or_default()
                    .into_iter()
                    .map(|item| {
                        json!({
                            "b64_json": item.get("b64_json").cloned().unwrap_or(Value::Null),
                            "url": item.get("url").cloned().unwrap_or(Value::Null),
                            "mime_type": "image/png"
                        })
                    })
                    .collect();
                Ok((sc, AdapterResult::Json(json!({ "images": images }))))
            }

            TaskAdapter::GeminiImage => {
                let prompt = input
                    .get("prompt")
                    .or_else(|| input.get("text"))
                    .and_then(Value::as_str)
                    .ok_or_else(|| {
                        (
                            Some(400),
                            "Missing 'prompt' for Gemini image task".into(),
                            AdapterFailureKind::ClientInvalid,
                        )
                    })?;
                let path = if base.contains("/v1beta") || base.contains("/v1") {
                    format!("{}/models/{}:predict", base, target.model)
                } else {
                    format!("{}/v1beta/models/{}:predict", base, target.model)
                };
                let url = append_query_key(path);
                let payload = json!({
                    "instances": [{ "prompt": prompt }],
                    "parameters": { "sampleCount": input.get("n").and_then(Value::as_u64).unwrap_or(1) }
                });
                let (sc, json_resp) = send_json_upstream(
                    apply_headers(default_auth(self.client.post(&url), "x-goog-api-key", ""))
                        .json(&payload),
                )
                .await?;
                let images: Vec<Value> = json_resp
                    .get("predictions")
                    .and_then(Value::as_array)
                    .cloned()
                    .unwrap_or_default()
                    .into_iter()
                    .map(|p| {
                        json!({
                            "b64_json": p.get("bytesBase64Encoded").cloned().unwrap_or(Value::Null),
                            "url": Value::Null,
                            "mime_type": p.get("mimeType").and_then(Value::as_str).unwrap_or("image/png")
                        })
                    })
                    .collect();
                Ok((sc, AdapterResult::Json(json!({ "images": images }))))
            }

            TaskAdapter::OpenaiEmbedding => {
                let estimated = count_embedding_input_tokens(input);
                let mut payload = input.clone();
                if let Some(obj) = payload.as_object_mut() {
                    obj.insert("model".to_string(), json!(target.model));
                }
                let url = append_query_key(format!("{}/embeddings", base));
                let (sc, json_resp) = send_json_upstream(
                    apply_headers(default_auth(
                        self.client.post(&url),
                        "Authorization",
                        "Bearer ",
                    ))
                    .json(&payload),
                )
                .await?;
                let vectors: Vec<Value> = json_resp
                    .get("data")
                    .and_then(Value::as_array)
                    .cloned()
                    .unwrap_or_default()
                    .into_iter()
                    .filter_map(|d| d.get("embedding").cloned())
                    .collect();
                let dims = vectors
                    .first()
                    .and_then(Value::as_array)
                    .map(|a| a.len())
                    .unwrap_or(0);
                let mut u = extract_openai_usage(&json_resp);
                if u.prompt_tokens == 0 && u.total_tokens == 0 && estimated > 0 {
                    u.prompt_tokens = estimated;
                    u.total_tokens = estimated;
                }
                let usage_val = if u.prompt_tokens > 0 || u.total_tokens > 0 {
                    json!({
                        "prompt_tokens": u.prompt_tokens,
                        "total_tokens": u.total_tokens
                    })
                } else {
                    json_resp.get("usage").cloned().unwrap_or(Value::Null)
                };
                Ok((
                    sc,
                    AdapterResult::Json(json!({
                        "embeddings": vectors,
                        "dimensions": dims,
                        "usage": usage_val
                    })),
                ))
            }

            TaskAdapter::GeminiEmbedding => {
                let estimated = count_embedding_input_tokens(input);
                let (payload, is_batch) = openai_embedding_to_gemini_payload(input, &target.model)
                    .map_err(|e| (Some(400), e.to_string(), AdapterFailureKind::ClientInvalid))?;
                let action = if is_batch {
                    "batchEmbedContents"
                } else {
                    "embedContent"
                };
                let path = if base.contains("/v1beta") || base.contains("/v1") {
                    format!("{}/models/{}:{}", base, target.model, action)
                } else {
                    format!("{}/v1beta/models/{}:{}", base, target.model, action)
                };
                let url = append_query_key(path);
                let (sc, json_resp) = send_json_upstream(
                    apply_headers(default_auth(self.client.post(&url), "x-goog-api-key", ""))
                        .json(&payload),
                )
                .await?;
                let (oa_norm, usage) =
                    gemini_embedding_to_openai(&json_resp, &target.model, None, estimated);
                let vectors: Vec<Value> = oa_norm
                    .get("data")
                    .and_then(Value::as_array)
                    .cloned()
                    .unwrap_or_default()
                    .into_iter()
                    .filter_map(|d| d.get("embedding").cloned())
                    .collect();
                let dims = vectors
                    .first()
                    .and_then(Value::as_array)
                    .map(|a| a.len())
                    .unwrap_or(0);
                Ok((
                    sc,
                    AdapterResult::Json(json!({
                        "embeddings": vectors,
                        "dimensions": dims,
                        "usage": {
                            "prompt_tokens": usage.prompt_tokens,
                            "total_tokens": usage.total_tokens
                        }
                    })),
                ))
            }

            TaskAdapter::CohereRerank | TaskAdapter::JinaRerank => {
                let mut payload = input.clone();
                if let Some(obj) = payload.as_object_mut() {
                    obj.insert("model".to_string(), json!(target.model));
                }
                let url = append_query_key(format!("{}/rerank", base));
                let (sc, json_resp) = send_json_upstream(
                    apply_headers(default_auth(
                        self.client.post(&url),
                        "Authorization",
                        "Bearer ",
                    ))
                    .json(&payload),
                )
                .await?;
                let results = json_resp
                    .get("results")
                    .cloned()
                    .unwrap_or_else(|| json!([]));
                Ok((sc, AdapterResult::Json(json!({ "results": results }))))
            }

            TaskAdapter::DecisionRerank => Err((
                Some(500),
                "DecisionRerank adapter is dispatched inside execute_task_structured_with_context"
                    .to_string(),
                AdapterFailureKind::FallbackNextTarget,
            )),

            TaskAdapter::JevSystemone => {
                let mut payload = input.clone();
                if let Some(obj) = payload.as_object_mut() {
                    obj.insert("model".to_string(), json!(target.model));
                }
                let url = append_query_key(crate::llm::jev::build_jev_upstream_url(base));
                let (sc, json_resp) = send_json_upstream(
                    apply_headers(default_auth(
                        self.client.post(&url),
                        "Authorization",
                        "Bearer ",
                    ))
                    .json(&payload),
                )
                .await?;
                let (norm, _) = normalize_jev_response(&json_resp, &target.model);
                Ok((sc, AdapterResult::Json(norm)))
            }

            TaskAdapter::Template => {
                let full_url = if let Some(ref ep) = target.endpoint_path {
                    let rendered_ep = render_string_template(ep, input, target);
                    if rendered_ep.starts_with("http://") || rendered_ep.starts_with("https://") {
                        rendered_ep
                    } else {
                        format!(
                            "{}/{}",
                            base.trim_end_matches('/'),
                            rendered_ep.trim_start_matches('/')
                        )
                    }
                } else {
                    base.to_string()
                };
                let url = append_query_key(full_url);
                let method_str = target
                    .method
                    .as_deref()
                    .unwrap_or("POST")
                    .to_ascii_uppercase();
                let method = reqwest::Method::from_bytes(method_str.as_bytes())
                    .unwrap_or(reqwest::Method::POST);

                let mut req = apply_headers(default_auth(
                    self.client.request(method, &url),
                    "Authorization",
                    "Bearer ",
                ));
                if let Some(ref tpl) = target.request_template {
                    let rendered = render_json_template(tpl, input, target);
                    req = req.json(&rendered);
                } else {
                    let mut body = input.clone();
                    if let Some(obj) = body.as_object_mut() {
                        if !target.model.is_empty() {
                            obj.entry("model".to_string())
                                .or_insert_with(|| json!(target.model));
                        }
                        for (k, v) in &target.static_params {
                            obj.entry(k.clone()).or_insert_with(|| v.clone());
                        }
                    }
                    req = req.json(&body);
                }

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
                    .unwrap_or("application/octet-stream")
                    .to_string();
                let is_binary_ct = ct.starts_with("audio/")
                    || ct.starts_with("image/")
                    || ct.contains("octet-stream");

                if matches!(
                    target.output_mode,
                    TaskOutputMode::BinaryBase64 | TaskOutputMode::BinaryRaw
                ) || (target.output_mode == TaskOutputMode::Auto && is_binary_ct)
                {
                    let bytes = resp
                        .bytes()
                        .await
                        .map_err(|e| {
                            (
                                Some(sc),
                                e.to_string(),
                                AdapterFailureKind::RetryKeyAndTarget,
                            )
                        })?
                        .to_vec();
                    let fmt = ct
                        .split('/')
                        .nth(1)
                        .and_then(|s| s.split(';').next())
                        .unwrap_or("bin")
                        .to_string();
                    return Ok((
                        sc,
                        AdapterResult::Binary {
                            bytes,
                            content_type: ct,
                            format: fmt,
                        },
                    ));
                }

                let parsed: Value = resp.json().await.map_err(|e| {
                    (
                        Some(sc),
                        format!("Invalid JSON response: {}", e),
                        AdapterFailureKind::RetryKeyAndTarget,
                    )
                })?;
                if target.response_map.is_empty() {
                    return Ok((sc, AdapterResult::Json(parsed)));
                }
                let mut mapped = Map::new();
                for (out_key, src_path) in &target.response_map {
                    if let Some(v) = extract_dot_path(&parsed, src_path) {
                        mapped.insert(out_key.clone(), v.clone());
                    }
                }
                Ok((sc, AdapterResult::Json(Value::Object(mapped))))
            }
        }
    }
}
