use super::*;

#[derive(Deserialize)]
pub(super) struct VoicesQuery {
    combo: Option<String>,
    provider: Option<String>,
    #[serde(default, deserialize_with = "parse_bool_query")]
    refresh: Option<bool>,
}

/// `GET {ui.path}/api/gateways/:gw/voices` — fetch cached TTS voices for Edge, Google, OpenAI, or Gemini providers.
pub(super) async fn gw_voices_handler(
    State(state): State<AppState>,
    Path(gw): Path<String>,
    Query(q): Query<VoicesQuery>,
) -> Response {
    let Some(group) = state.config.gateways.get(&gw) else {
        return (StatusCode::NOT_FOUND, format!("Unknown gateway '{}'", gw)).into_response();
    };

    let mut target_providers: Vec<String> = Vec::new();
    if let Some(ref p) = q.provider {
        if !p.trim().is_empty() {
            target_providers.push(p.trim().to_string());
        }
    } else if let Some(ref combo_id) = q.combo {
        if let Some(combo) = group
            .combos
            .iter()
            .find(|c| c.id == *combo_id || c.aliases.iter().any(|a| a == combo_id))
        {
            for t in combo.targets.iter().filter(|t| t.enabled) {
                if !target_providers.contains(&t.provider) {
                    target_providers.push(t.provider.clone());
                }
            }
        }
    }
    if target_providers.is_empty() {
        for (pname, pcfg) in &group.providers {
            if pcfg.enabled && !target_providers.contains(pname) {
                target_providers.push(pname.clone());
            }
        }
    }

    let refresh = q.refresh.unwrap_or(false);
    let client = reqwest::Client::new();
    let llm_arc = state.gateways.llm_for(&gw);
    let mut voices: Vec<crate::tasks::TtsVoiceInfo> = Vec::new();
    let mut warnings: Vec<String> = Vec::new();

    for pname in target_providers {
        let Some(prov) = group.providers.get(&pname) else {
            continue;
        };
        if !prov.enabled {
            continue;
        }
        match prov.format {
            crate::config::GatewayProviderFormat::EdgeTts => {
                match crate::tasks::edge_tts::fetch_edge_voices(
                    &client,
                    &pname,
                    &prov.base_url,
                    prov.chromium_version.as_deref(),
                    refresh,
                )
                .await
                {
                    Ok(list) => voices.extend(list),
                    Err(e) => {
                        warnings.push(format!("{pname}: {e}"));
                        for (vid, lang, gender) in [
                            ("en-US-AriaNeural", "en-US", "Female"),
                            ("en-US-GuyNeural", "en-US", "Male"),
                            ("vi-VN-HoaiMyNeural", "vi-VN", "Female"),
                            ("en-GB-SoniaNeural", "en-GB", "Female"),
                        ] {
                            voices.push(crate::tasks::TtsVoiceInfo {
                                id: vid.to_string(),
                                name: vid.to_string(),
                                language: lang.to_string(),
                                gender: Some(gender.to_string()),
                                provider: pname.clone(),
                                format: "edge_tts".to_string(),
                            });
                        }
                    }
                }
            }
            crate::config::GatewayProviderFormat::GoogleTts => {
                let first_key = llm_arc.as_ref().and_then(|llm| {
                    let llm_prov = prov.to_llm_provider();
                    llm.key_balancer()
                        .candidate_keys(&pname, &llm_prov, llm.api_key_selectors())
                        .into_iter()
                        .find(|k| k.secret.is_some())
                });
                match crate::tasks::google_tts::fetch_google_voices(
                    &client,
                    &pname,
                    &prov.base_url,
                    &prov.headers,
                    first_key.as_ref(),
                    refresh,
                )
                .await
                {
                    Ok(list) => voices.extend(list),
                    Err(e) => {
                        warnings.push(format!("{pname}: {e}"));
                        for (vid, lang) in [
                            ("en-US-Neural2-C", "en-US"),
                            ("vi-VN-Wavenet-A", "vi-VN"),
                            ("en-US-Standard-C", "en-US"),
                        ] {
                            voices.push(crate::tasks::TtsVoiceInfo {
                                id: vid.to_string(),
                                name: vid.to_string(),
                                language: lang.to_string(),
                                gender: None,
                                provider: pname.clone(),
                                format: "google_tts".to_string(),
                            });
                        }
                    }
                }
            }
            crate::config::GatewayProviderFormat::OpenaiTts
            | crate::config::GatewayProviderFormat::Openai => {
                for vid in [
                    "alloy", "echo", "fable", "onyx", "nova", "shimmer", "ash", "coral", "sage",
                ] {
                    voices.push(crate::tasks::TtsVoiceInfo {
                        id: vid.to_string(),
                        name: vid.to_string(),
                        language: "en-US".to_string(),
                        gender: None,
                        provider: pname.clone(),
                        format: prov.format.as_str().to_string(),
                    });
                }
            }
            crate::config::GatewayProviderFormat::GeminiTts
            | crate::config::GatewayProviderFormat::Gemini => {
                for vid in ["Kore", "Puck", "Charon", "Fenrir", "Aoede"] {
                    voices.push(crate::tasks::TtsVoiceInfo {
                        id: vid.to_string(),
                        name: vid.to_string(),
                        language: "en-US".to_string(),
                        gender: None,
                        provider: pname.clone(),
                        format: prov.format.as_str().to_string(),
                    });
                }
            }
            _ => {}
        }
    }

    Json(serde_json::json!({
        "gateway": gw,
        "voices": voices,
        "warnings": warnings,
    }))
    .into_response()
}
