//! Automatic migration from legacy `[llm]` + `[tasks]` to `[gateways.<id>]`.

use super::gateways::{
    ComboAutoConfig, ComboAutoMode, GatewayComboConfig, GatewayGroupConfig, GatewayKind,
    GatewayProviderConfig, GatewayProviderFormat, GatewayTargetConfig,
};
use super::{
    AutoRoutingStrategy, GatewayConfig, LlmModelConfig, LlmProviderConfig, LlmRoutingStrategy,
    ProviderFormat, TaskPipelineConfig, TaskTargetConfig, TaskType,
};
use crate::llm::catalog;
use indexmap::IndexMap;
use std::collections::{HashMap, HashSet};

fn is_embedding_model_ref(provider_fmt: Option<ProviderFormat>, model_id: &str) -> bool {
    let bare = model_id.strip_prefix("models/").unwrap_or(model_id);
    if bare.starts_with("text-embedding-") || bare.starts_with("gemini-embedding-") {
        return true;
    }
    let _ = provider_fmt;
    catalog::builtin_provider_catalog().iter().any(|p| {
        p.models
            .iter()
            .any(|m| m.id == bare && m.model_type == "embedding")
    })
}

fn is_decision_target(provider_fmt: Option<ProviderFormat>, model_id: &str) -> bool {
    matches!(
        provider_fmt,
        Some(ProviderFormat::Jev | ProviderFormat::GeminiDecision | ProviderFormat::CloudflareClef)
    ) || (provider_fmt == Some(ProviderFormat::Gemini)
        && catalog::is_gemini_decision_model(model_id))
}

fn is_embedding_only_model(
    model: &LlmModelConfig,
    providers: &HashMap<String, LlmProviderConfig>,
) -> (bool, bool) {
    if model.targets.is_empty() {
        return (false, false);
    }
    let mut any_emb = false;
    let mut all_emb = true;
    for t in &model.targets {
        let fmt = providers.get(&t.provider).map(|p| p.format);
        if is_embedding_model_ref(fmt, &t.model) {
            any_emb = true;
        } else {
            all_emb = false;
        }
    }
    (all_emb, any_emb && !all_emb)
}

fn is_decision_only_model(
    model: &LlmModelConfig,
    providers: &HashMap<String, LlmProviderConfig>,
) -> (bool, bool) {
    if model.targets.is_empty() {
        return (false, false);
    }
    let mut any_dec = false;
    let mut all_dec = true;
    for t in &model.targets {
        let fmt = providers.get(&t.provider).map(|p| p.format);
        if is_decision_target(fmt, &t.model) {
            any_dec = true;
        } else {
            all_dec = false;
        }
    }
    (all_dec, any_dec && !all_dec)
}

fn task_type_to_kind(task_type: TaskType) -> Option<(GatewayKind, &'static str)> {
    match task_type {
        TaskType::TextToAudio => Some((GatewayKind::Tts, "tts")),
        TaskType::AudioToText => Some((GatewayKind::Stt, "stt")),
        TaskType::TextToImage => Some((GatewayKind::Image, "image")),
        TaskType::Embedding => Some((GatewayKind::Embedding, "embedding")),
        TaskType::Rerank => Some((GatewayKind::Rerank, "rerank")),
        TaskType::JevDecision => Some((GatewayKind::Decision, "decision")),
        TaskType::ImageToText | TaskType::Custom => None,
    }
}

fn credential_fingerprint(p: &GatewayProviderConfig) -> String {
    let keys_part: Vec<String> = p
        .api_keys
        .iter()
        .map(|k| {
            format!(
                "{}:{}:{}:{}",
                k.label.as_deref().unwrap_or(""),
                k.key,
                k.account_id.as_deref().unwrap_or(""),
                k.weight
            )
        })
        .collect();
    format!(
        "{}|{}|{}|{}|{}|{}|{}",
        p.format.as_str(),
        p.base_url.trim().trim_end_matches('/'),
        p.account_id.as_deref().unwrap_or(""),
        p.api_key.as_deref().unwrap_or(""),
        p.api_key_pool.as_deref().unwrap_or(""),
        p.oauth_pool.as_deref().unwrap_or(""),
        keys_part.join(",")
    )
}

fn ensure_group<'a>(
    gateways: &'a mut IndexMap<String, GatewayGroupConfig>,
    id: &str,
    kind: GatewayKind,
    enabled: bool,
    make_default: bool,
) -> &'a mut GatewayGroupConfig {
    let has_default = gateways.values().any(|g| g.kind == kind && g.default);
    gateways
        .entry(id.to_string())
        .or_insert_with(|| GatewayGroupConfig {
            kind,
            path: Some(format!("/{}/v1", id)),
            ingress: kind.default_ingress(),
            enabled,
            default: make_default && !has_default,
            description: None,
            providers: IndexMap::new(),
            combos: Vec::new(),
            implicit_default: false,
        })
}

fn normalize_target_priorities(targets: &mut [GatewayTargetConfig]) {
    if targets.is_empty() {
        return;
    }
    targets.sort_by_key(|t| t.priority);
    let mut prev_orig: Option<u32> = None;
    let mut next_rank = 0u32;
    for t in targets.iter_mut() {
        if prev_orig != Some(t.priority) {
            next_rank += 1;
            prev_orig = Some(t.priority);
        }
        t.priority = next_rank;
    }
}

fn kind_sort_rank(kind: GatewayKind) -> u8 {
    match kind {
        GatewayKind::Llm => 0,
        GatewayKind::Embedding => 1,
        GatewayKind::Decision => 2,
        GatewayKind::Stt => 3,
        GatewayKind::Tts => 4,
        GatewayKind::Image => 5,
        GatewayKind::Rerank => 6,
        GatewayKind::Live => 7,
    }
}

fn classify_unreferenced_provider(
    name: &str,
    p: &LlmProviderConfig,
) -> Option<(GatewayKind, &'static str, Option<GatewayProviderFormat>)> {
    let lower = name.to_ascii_lowercase();
    let url_lower = p.base_url.to_ascii_lowercase();

    if p.format == ProviderFormat::Jev {
        return Some((
            GatewayKind::Decision,
            "decision",
            Some(GatewayProviderFormat::Jev),
        ));
    }
    if p.format == ProviderFormat::GeminiDecision {
        return Some((
            GatewayKind::Decision,
            "decision",
            Some(GatewayProviderFormat::GeminiDecision),
        ));
    }
    if p.format == ProviderFormat::CloudflareClef {
        return Some((
            GatewayKind::Decision,
            "decision",
            Some(GatewayProviderFormat::CloudflareClef),
        ));
    }

    if let Some(entry) = catalog::find_catalog_provider_entry(name, &p.base_url) {
        if entry.id == name && !entry.models.is_empty() {
            let all_audio = entry.models.iter().all(|m| m.model_type == "audio");
            if all_audio {
                if lower.contains("tts") || lower.contains("speech") || lower.contains("eleven") {
                    return Some((
                        GatewayKind::Tts,
                        "tts",
                        Some(if p.format == ProviderFormat::Gemini {
                            GatewayProviderFormat::GeminiTts
                        } else {
                            GatewayProviderFormat::OpenaiTts
                        }),
                    ));
                }
                let fmt = if lower.contains("gcloud") || url_lower.contains("speech.googleapis.com")
                {
                    GatewayProviderFormat::GcloudStt
                } else if lower.contains("groq") {
                    GatewayProviderFormat::GroqStt
                } else if lower.contains("deepgram") {
                    GatewayProviderFormat::DeepgramStt
                } else if p.format == ProviderFormat::Gemini {
                    GatewayProviderFormat::GeminiStt
                } else {
                    GatewayProviderFormat::OpenaiStt
                };
                return Some((GatewayKind::Stt, "stt", Some(fmt)));
            }
            if entry.models.iter().all(|m| m.model_type == "embedding") {
                return Some((GatewayKind::Embedding, "embedding", None));
            }
            if entry.models.iter().all(|m| m.model_type == "image") {
                return Some((GatewayKind::Image, "image", None));
            }
            if entry.models.iter().all(|m| m.model_type == "rerank") {
                return Some((
                    GatewayKind::Rerank,
                    "rerank",
                    Some(if lower.contains("jina") {
                        GatewayProviderFormat::JinaRerank
                    } else {
                        GatewayProviderFormat::CohereRerank
                    }),
                ));
            }
            if entry
                .models
                .iter()
                .all(|m| m.model_type == "decision" || m.model_type == "jev")
            {
                return Some((GatewayKind::Decision, "decision", None));
            }
            if entry.models.iter().all(|m| m.model_type == "chat") {
                return None;
            }
        }
    }

    if lower.contains("stt")
        || lower.contains("whisper")
        || lower.contains("asr")
        || lower.contains("transcrib")
        || url_lower.contains("speech.googleapis.com")
    {
        let fmt = if lower.contains("gcloud") || url_lower.contains("speech.googleapis.com") {
            GatewayProviderFormat::GcloudStt
        } else if lower.contains("groq") {
            GatewayProviderFormat::GroqStt
        } else if lower.contains("deepgram") {
            GatewayProviderFormat::DeepgramStt
        } else if p.format == ProviderFormat::Gemini {
            GatewayProviderFormat::GeminiStt
        } else {
            GatewayProviderFormat::OpenaiStt
        };
        return Some((GatewayKind::Stt, "stt", Some(fmt)));
    }
    if lower.contains("tts") || lower.contains("elevenlabs") || lower.contains("speech") {
        let fmt = if lower.contains("eleven") {
            GatewayProviderFormat::ElevenlabsTts
        } else if p.format == ProviderFormat::Gemini {
            GatewayProviderFormat::GeminiTts
        } else {
            GatewayProviderFormat::OpenaiTts
        };
        return Some((GatewayKind::Tts, "tts", Some(fmt)));
    }
    if lower.contains("embed") {
        return Some((GatewayKind::Embedding, "embedding", None));
    }
    if lower.contains("rerank") {
        return Some((
            GatewayKind::Rerank,
            "rerank",
            Some(if lower.contains("jina") {
                GatewayProviderFormat::JinaRerank
            } else {
                GatewayProviderFormat::CohereRerank
            }),
        ));
    }
    if lower.contains("image") || lower.contains("dall") || lower.contains("imagen") {
        return Some((GatewayKind::Image, "image", None));
    }
    if lower.contains("decision") || lower.contains("jev") || lower.contains("systemone") {
        return Some((GatewayKind::Decision, "decision", None));
    }
    None
}

fn copy_needed_providers(
    src: &HashMap<String, LlmProviderConfig>,
    combos: &[GatewayComboConfig],
    dest: &mut GatewayGroupConfig,
) {
    let mut referenced: HashSet<&str> = HashSet::new();
    for combo in combos {
        for t in &combo.targets {
            referenced.insert(t.provider.as_str());
        }
    }
    let mut keys: Vec<&String> = src.keys().collect();
    keys.sort();
    for k in keys {
        if referenced.contains(k.as_str()) {
            dest.providers
                .entry(k.clone())
                .or_insert_with(|| GatewayProviderConfig::from(&src[k]));
        }
    }
}

fn resolve_task_target_provider(
    target: &TaskTargetConfig,
    llm_providers: &HashMap<String, LlmProviderConfig>,
    group: &mut GatewayGroupConfig,
    pipeline_id: &str,
    target_idx: usize,
) -> Option<(String, GatewayProviderFormat)> {
    let fmt = GatewayProviderFormat::from_task_adapter(target.adapter);
    let mut candidate = if let Some(ref prov_name) = target.provider {
        if let Some(lp) = llm_providers.get(prov_name) {
            let mut gp = GatewayProviderConfig::from(lp);
            gp.format = fmt;
            gp.auth_header = target.auth_header.clone();
            gp.auth_prefix = target.auth_prefix.clone();
            if !target.headers.is_empty() {
                for (hk, hv) in &target.headers {
                    gp.headers.insert(hk.clone(), hv.clone());
                }
            }
            if !target.api_keys.is_empty() {
                gp.api_keys = target.api_keys.clone();
                gp.key_strategy = target.key_strategy.clone();
                gp.api_key = None;
                gp.api_key_pool = None;
                gp.oauth_pool = None;
            } else if target.api_key.is_some() {
                gp.api_key = target.api_key.clone();
                gp.api_keys.clear();
                gp.api_key_pool = None;
                gp.oauth_pool = None;
            } else if target.api_key_pool.is_some() {
                gp.api_key_pool = target.api_key_pool.clone();
                gp.api_keys.clear();
                gp.api_key = None;
                gp.oauth_pool = None;
            } else if target.oauth_pool.is_some() {
                gp.oauth_pool = target.oauth_pool.clone();
                gp.api_keys.clear();
                gp.api_key = None;
                gp.api_key_pool = None;
            }
            Some((prov_name.clone(), gp))
        } else {
            None
        }
    } else if let Some(ref url) = target.url {
        let base_url = url.trim().to_string();
        let gp = GatewayProviderConfig {
            host: None,
            format: fmt,
            base_url,
            account_id: None,
            api_key: target.api_key.clone(),
            api_key_limits: Default::default(),
            api_keys: target.api_keys.clone(),
            key_strategy: target.key_strategy.clone(),
            api_key_pool: target.api_key_pool.clone(),
            oauth_pool: target.oauth_pool.clone(),
            auth_header: target.auth_header.clone(),
            auth_prefix: target.auth_prefix.clone(),
            headers: target.headers.clone(),
            api_revision: None,
            poll_interval_ms: None,
            max_poll_timeout_seconds: None,
            timeout_seconds: target.timeout_seconds,
            description: None,
            decision_gateway: None,
            decision_rerank: None,
            native_tools: Vec::new(),
            chromium_version: None,
            enabled: target.enabled,
        };
        Some((format!("{}-{}", pipeline_id, target_idx + 1), gp))
    } else {
        None
    }?;

    // Deduplicate identical url + format + credential providers within the group
    let fp = credential_fingerprint(&candidate.1);
    if let Some((existing_name, _)) = group
        .providers
        .iter()
        .find(|(_, ep)| credential_fingerprint(ep) == fp)
    {
        return Some((existing_name.clone(), fmt));
    }

    let mut name = candidate.0.clone();
    let mut suffix = 2usize;
    while group.providers.contains_key(&name) {
        name = format!("{}-{}", candidate.0, suffix);
        suffix += 1;
    }
    candidate.0 = name.clone();
    group.providers.insert(name.clone(), candidate.1);
    Some((name, fmt))
}

fn migrate_pipeline_to_group(
    pipeline: &TaskPipelineConfig,
    llm_providers: &HashMap<String, LlmProviderConfig>,
    group: &mut GatewayGroupConfig,
    warnings: &mut Vec<String>,
) {
    if group.combos.iter().any(|c| c.id == pipeline.id) {
        warnings.push(format!(
            "Task pipeline '{}' conflicts with an existing combo id in group; skipped duplicate",
            pipeline.id
        ));
        return;
    }

    let mut targets = Vec::new();
    for (idx, t) in pipeline.targets.iter().enumerate() {
        let Some((provider_name, fmt)) =
            resolve_task_target_provider(t, llm_providers, group, &pipeline.id, idx)
        else {
            warnings.push(format!(
                "Task pipeline '{}' target[{}] could not resolve provider or URL",
                pipeline.id, idx
            ));
            continue;
        };
        if !fmt.is_valid_for_kind(group.kind) {
            warnings.push(format!(
                "Task pipeline '{}' target[{}] adapter '{}' may not match group kind '{}'",
                pipeline.id,
                idx,
                fmt.as_str(),
                group.kind.as_str()
            ));
        }
        targets.push(GatewayTargetConfig {
            combo: None,
            provider: provider_name,
            model: t.model.clone(),
            priority: t.priority,
            weight: t.weight,
            input_cost_per_million: 0.0,
            output_cost_per_million: 0.0,
            unit_cost: None,
            supports_vision: false,
            supports_audio: false,
            supports_tools: false,
            native_tools: None,
            adapter: Some(t.adapter),
            method: t.method.clone(),
            endpoint_path: t.endpoint_path.clone(),
            headers: t.headers.clone(),
            static_params: t.static_params.clone(),
            param_value_map: t.param_value_map.clone(),
            request_template: t.request_template.clone(),
            response_map: t.response_map.clone(),
            output_mode: t.output_mode,
            timeout_seconds: t.timeout_seconds,
            max_concurrent_sessions: None,
            audio_input_cost_per_million: None,
            audio_output_cost_per_million: None,
            video_input_cost_per_million: None,
            default_voice: None,
            context_compression: None,
            transparent_resume: None,
            enabled: t.enabled,
        });
    }

    normalize_target_priorities(&mut targets);

    group.combos.push(GatewayComboConfig {
        cache: None,
        mcp_tools: None,
        json_guard: None,
        id: pipeline.id.clone(),
        aliases: Vec::new(),
        strategy: pipeline.strategy,
        targets,
        auto: None,
        split: None,
        vision_fallback_model: None,
        audio_fallback_model: None,
        vision_bridge_prompt: None,
        audio_bridge_prompt: None,
        cooldown_seconds: pipeline.cooldown_seconds,
        max_retries: pipeline.max_retries,
        nested_timeout_seconds: None,
        nested_max_sends: None,
        description: pipeline.description.clone(),
        enabled: pipeline.enabled,
    });
}

impl GatewayConfig {
    /// Populate `self.gateways` from legacy `[llm]` and `[tasks]` if `[gateways]` is empty,
    /// and ensure a default `[gateways.live]` group exists when missing.
    pub fn normalize_gateways(&mut self) {
        if !self.gateways.is_empty() {
            let any_enabled = self.gateways.values().any(|g| g.enabled);
            if ensure_default_live_gateway(&mut self.gateways, &self.llm.providers, any_enabled) {
                self.gateways.sort_by(|id_a, g_a, id_b, g_b| {
                    kind_sort_rank(g_a.kind)
                        .cmp(&kind_sort_rank(g_b.kind))
                        .then_with(|| g_b.default.cmp(&g_a.default))
                        .then_with(|| id_a.cmp(id_b))
                });
            }
            return;
        }
        let has_legacy_llm = self.llm.enabled
            || !self.llm.providers.is_empty()
            || !self.llm.models.is_empty()
            || self.llm.auto_routing.is_some();
        let has_legacy_tasks = self.tasks.enabled || !self.tasks.pipelines.is_empty();
        if !has_legacy_llm && !has_legacy_tasks {
            return;
        }

        let mut warnings = Vec::new();
        let mut gateways: IndexMap<String, GatewayGroupConfig> = IndexMap::new();

        if has_legacy_llm {
            let mut llm_combos = Vec::new();
            let mut embedding_combos = Vec::new();
            let mut decision_combos = Vec::new();

            let mut auto_model_cfg: Option<&LlmModelConfig> = None;
            for model in &self.llm.models {
                if self.llm.auto_routing.is_some() && model.id == "auto" {
                    auto_model_cfg = Some(model);
                    continue;
                }
                let (all_emb, mixed_emb) = is_embedding_only_model(model, &self.llm.providers);
                if all_emb {
                    let mut combo = GatewayComboConfig::from(model);
                    normalize_target_priorities(&mut combo.targets);
                    embedding_combos.push(combo);
                    continue;
                }
                if mixed_emb {
                    warnings.push(format!(
                        "Model '{}' mixes embedding and chat targets; kept in group 'llm'",
                        model.id
                    ));
                }

                let (all_dec, mixed_dec) = is_decision_only_model(model, &self.llm.providers);
                if all_dec {
                    let mut combo = GatewayComboConfig::from(model);
                    normalize_target_priorities(&mut combo.targets);
                    decision_combos.push(combo);
                    continue;
                }
                if mixed_dec {
                    warnings.push(format!(
                        "Model '{}' mixes decision and chat targets; kept in group 'llm'",
                        model.id
                    ));
                }

                let mut combo = GatewayComboConfig::from(model);
                normalize_target_priorities(&mut combo.targets);
                llm_combos.push(combo);
            }

            if let Some(ref auto) = self.llm.auto_routing {
                let dec_group = ensure_group(
                    &mut gateways,
                    "decision",
                    GatewayKind::Decision,
                    self.llm.enabled,
                    true,
                );
                let dec_prov_cfg = self.llm.providers.get(&auto.decision_provider);
                if let Some(dec_prov) = dec_prov_cfg {
                    dec_group
                        .providers
                        .entry(auto.decision_provider.clone())
                        .or_insert_with(|| GatewayProviderConfig::from(dec_prov));
                }
                let classifier_id = "auto-classifier".to_string();
                if !dec_group.combos.iter().any(|c| c.id == classifier_id) {
                    let (clf_model, clf_in_cost, clf_out_cost) = if let Some(target) =
                        decision_combos
                            .iter()
                            .flat_map(|c| c.targets.iter())
                            .find(|t| t.provider == auto.decision_provider)
                    {
                        let (in_c, out_c) = if target.input_cost_per_million == 0.0
                            && target.output_cost_per_million == 0.0
                        {
                            dec_prov_cfg
                                .and_then(|dp| {
                                    catalog::lookup_model_pricing(
                                        &auto.decision_provider,
                                        &dp.base_url,
                                        &target.model,
                                    )
                                })
                                .unwrap_or((0.0, 0.0))
                        } else {
                            (
                                target.input_cost_per_million,
                                target.output_cost_per_million,
                            )
                        };
                        (target.model.clone(), in_c, out_c)
                    } else if let Some((m, in_c, out_c)) = dec_prov_cfg.and_then(|dp| {
                        catalog::lookup_decision_model_for_provider(
                            &auto.decision_provider,
                            dp.format,
                            &dp.base_url,
                        )
                    }) {
                        (m, in_c, out_c)
                    } else if let Some(target) =
                        decision_combos.iter().flat_map(|c| c.targets.iter()).next()
                    {
                        let (in_c, out_c) = dec_prov_cfg
                            .and_then(|dp| {
                                catalog::lookup_model_pricing(
                                    &auto.decision_provider,
                                    &dp.base_url,
                                    &target.model,
                                )
                            })
                            .unwrap_or_else(|| {
                                warnings.push(format!(
                                    "Could not determine catalog pricing for auto-classifier model '{}' on provider '{}'; defaulted to 0.0",
                                    target.model, auto.decision_provider
                                ));
                                (0.0, 0.0)
                            });
                        (target.model.clone(), in_c, out_c)
                    } else {
                        warnings.push(format!(
                            "Auto-routing decision provider '{}' has no configured decision model or catalog pricing; defaulted auto-classifier model to empty and cost to 0.0",
                            auto.decision_provider
                        ));
                        (String::new(), 0.0, 0.0)
                    };

                    dec_group.combos.push(GatewayComboConfig {
                        cache: None,
                        mcp_tools: None,
                        json_guard: None,
                        id: classifier_id.clone(),
                        aliases: Vec::new(),
                        strategy: LlmRoutingStrategy::Priority,
                        targets: vec![GatewayTargetConfig {
                            combo: None,
                            provider: auto.decision_provider.clone(),
                            model: clf_model,
                            priority: 1,
                            weight: 1,
                            input_cost_per_million: clf_in_cost,
                            output_cost_per_million: clf_out_cost,
                            unit_cost: None,
                            supports_vision: false,
                            supports_audio: false,
                            supports_tools: false,
                            native_tools: None,
                            adapter: None,
                            method: None,
                            endpoint_path: None,
                            headers: HashMap::new(),
                            static_params: HashMap::new(),
                            param_value_map: HashMap::new(),
                            request_template: None,
                            response_map: HashMap::new(),
                            output_mode: Default::default(),
                            timeout_seconds: None,
                            max_concurrent_sessions: None,
                            audio_input_cost_per_million: None,
                            audio_output_cost_per_million: None,
                            video_input_cost_per_million: None,
                            default_voice: None,
                            context_compression: None,
                            transparent_resume: None,
                            enabled: true,
                        }],
                        auto: None,
                        split: None,
                        vision_fallback_model: None,
                        audio_fallback_model: None,
                        vision_bridge_prompt: None,
                        audio_bridge_prompt: None,
                        cooldown_seconds: None,
                        max_retries: None,
                        nested_timeout_seconds: None,
                        nested_max_sends: None,
                        description: Some("Migrated auto-routing classifier".to_string()),
                        enabled: true,
                    });
                }

                let mut strong_combo = auto.strong_combo.clone();
                let mut fast_combo = auto.fast_combo.clone();
                if let Some(am) = auto_model_cfg {
                    if strong_combo.is_none() {
                        let mut inline_strong: Vec<GatewayTargetConfig> = am
                            .targets
                            .iter()
                            .filter(|t| t.priority == 1)
                            .map(GatewayTargetConfig::from)
                            .collect();
                        normalize_target_priorities(&mut inline_strong);
                        if !inline_strong.is_empty() {
                            let id = "auto-strong".to_string();
                            llm_combos.push(GatewayComboConfig {
                                cache: None,
                                mcp_tools: None,
                                json_guard: None,
                                id: id.clone(),
                                aliases: Vec::new(),
                                strategy: LlmRoutingStrategy::Priority,
                                targets: inline_strong,
                                auto: None,
                                split: None,
                                vision_fallback_model: None,
                                audio_fallback_model: None,
                                vision_bridge_prompt: None,
                                audio_bridge_prompt: None,
                                cooldown_seconds: am.cooldown_seconds,
                                max_retries: am.max_retries,
                                nested_timeout_seconds: None,
                                nested_max_sends: None,
                                description: Some("Migrated auto strong tier".to_string()),
                                enabled: true,
                            });
                            strong_combo = Some(id);
                        }
                    }
                    if fast_combo.is_none() {
                        let mut inline_fast: Vec<GatewayTargetConfig> = am
                            .targets
                            .iter()
                            .filter(|t| t.priority == 2)
                            .map(GatewayTargetConfig::from)
                            .collect();
                        normalize_target_priorities(&mut inline_fast);
                        if !inline_fast.is_empty() {
                            let id = "auto-fast".to_string();
                            llm_combos.push(GatewayComboConfig {
                                cache: None,
                                mcp_tools: None,
                                json_guard: None,
                                id: id.clone(),
                                aliases: Vec::new(),
                                strategy: LlmRoutingStrategy::Priority,
                                targets: inline_fast,
                                auto: None,
                                split: None,
                                vision_fallback_model: None,
                                audio_fallback_model: None,
                                vision_bridge_prompt: None,
                                audio_bridge_prompt: None,
                                cooldown_seconds: am.cooldown_seconds,
                                max_retries: am.max_retries,
                                nested_timeout_seconds: None,
                                nested_max_sends: None,
                                description: Some("Migrated auto fast tier".to_string()),
                                enabled: true,
                            });
                            fast_combo = Some(id);
                        }
                    }
                    llm_combos.push(GatewayComboConfig {
                        cache: None,
                        mcp_tools: None,
                        json_guard: None,
                        id: "auto".to_string(),
                        aliases: am.aliases.clone(),
                        strategy: LlmRoutingStrategy::Auto,
                        targets: Vec::new(),
                        split: None,
                        auto: Some(ComboAutoConfig {
                            decision_combo: classifier_id,
                            decision_gateway: "decision".to_string(),
                            mode: match auto.strategy {
                                AutoRoutingStrategy::Difficulty => ComboAutoMode::Difficulty,
                                AutoRoutingStrategy::CustomRules => ComboAutoMode::Rules,
                            },
                            fast_combo,
                            strong_combo,
                            fast_threshold: auto.fast_threshold,
                            timeout_ms: auto.timeout_ms,
                            shadow: auto.shadow,
                            rules: auto.rules.clone(),
                        }),
                        vision_fallback_model: am.vision_fallback_model.clone(),
                        audio_fallback_model: am.audio_fallback_model.clone(),
                        vision_bridge_prompt: am.vision_bridge_prompt.clone(),
                        audio_bridge_prompt: am.audio_bridge_prompt.clone(),
                        cooldown_seconds: am.cooldown_seconds,
                        max_retries: am.max_retries,
                        nested_timeout_seconds: None,
                        nested_max_sends: None,
                        description: am.description.clone(),
                        enabled: am.enabled,
                    });
                }
            }

            let llm_group = ensure_group(
                &mut gateways,
                "llm",
                GatewayKind::Llm,
                self.llm.enabled,
                true,
            );
            copy_needed_providers(&self.llm.providers, &llm_combos, llm_group);
            llm_group.combos = llm_combos;

            if !embedding_combos.is_empty() {
                let emb_group = ensure_group(
                    &mut gateways,
                    "embedding",
                    GatewayKind::Embedding,
                    self.llm.enabled,
                    true,
                );
                copy_needed_providers(&self.llm.providers, &embedding_combos, emb_group);
                emb_group.combos.extend(embedding_combos);
            }

            if !decision_combos.is_empty()
                || self
                    .llm
                    .providers
                    .values()
                    .any(|p| p.format == ProviderFormat::Jev)
            {
                let dec_group = ensure_group(
                    &mut gateways,
                    "decision",
                    GatewayKind::Decision,
                    self.llm.enabled,
                    true,
                );
                copy_needed_providers(&self.llm.providers, &decision_combos, dec_group);
                for (pname, p) in &self.llm.providers {
                    if p.format == ProviderFormat::Jev {
                        dec_group
                            .providers
                            .entry(pname.clone())
                            .or_insert_with(|| GatewayProviderConfig::from(p));
                    }
                }
                dec_group.combos.extend(decision_combos);
            }
        }

        if has_legacy_tasks {
            for pipeline in &self.tasks.pipelines {
                if let Some((kind, group_id)) = task_type_to_kind(pipeline.task_type) {
                    let group =
                        ensure_group(&mut gateways, group_id, kind, self.tasks.enabled, true);
                    migrate_pipeline_to_group(pipeline, &self.llm.providers, group, &mut warnings);
                } else {
                    warnings.push(format!(
                        "Task pipeline '{}' has task_type '{:?}' which has no direct gateway kind; skipped automatic migration",
                        pipeline.id, pipeline.task_type
                    ));
                }
            }
        }

        if has_legacy_llm {
            let mut referenced_anywhere: HashSet<String> = HashSet::new();
            for g in gateways.values() {
                for pname in g.providers.keys() {
                    referenced_anywhere.insert(pname.clone());
                }
                for c in &g.combos {
                    for t in &c.targets {
                        referenced_anywhere.insert(t.provider.clone());
                    }
                }
            }
            if let Some(ref auto) = self.llm.auto_routing {
                referenced_anywhere.insert(auto.decision_provider.clone());
            }

            let mut unused_keys: Vec<&String> = self
                .llm
                .providers
                .keys()
                .filter(|k| !referenced_anywhere.contains(*k))
                .collect();
            unused_keys.sort();

            for pname in unused_keys {
                let p = &self.llm.providers[pname];
                if let Some((kind, default_id, override_fmt)) =
                    classify_unreferenced_provider(pname, p)
                {
                    let enabled = match kind {
                        GatewayKind::Stt
                        | GatewayKind::Tts
                        | GatewayKind::Image
                        | GatewayKind::Rerank => self.tasks.enabled || self.llm.enabled,
                        _ => self.llm.enabled,
                    };
                    let grp = ensure_group(&mut gateways, default_id, kind, enabled, true);
                    let mut gp = GatewayProviderConfig::from(p);
                    if let Some(fmt) = override_fmt {
                        gp.format = fmt;
                    }
                    grp.providers.entry(pname.clone()).or_insert(gp);
                } else {
                    let llm_grp = ensure_group(
                        &mut gateways,
                        "llm",
                        GatewayKind::Llm,
                        self.llm.enabled,
                        true,
                    );
                    llm_grp
                        .providers
                        .entry(pname.clone())
                        .or_insert_with(|| GatewayProviderConfig::from(p));
                    warnings.push(format!(
                        "Provider '{}' is not referenced by any combo; placed in group 'llm'",
                        pname
                    ));
                }
            }
        }

        // Default `[gateways.live]` group with Gemini Live combo (reusing Gemini key/pool if configured)
        ensure_default_live_gateway(&mut gateways, &self.llm.providers, self.llm.enabled);

        gateways.sort_by(|id_a, g_a, id_b, g_b| {
            kind_sort_rank(g_a.kind)
                .cmp(&kind_sort_rank(g_b.kind))
                .then_with(|| g_b.default.cmp(&g_a.default))
                .then_with(|| id_a.cmp(id_b))
        });

        self.gateways = gateways;
        self.migration_warnings = warnings;
    }

    /// Return a copy stripped of legacy `[llm.providers]`, `[[llm.models]]`, `[llm.auto_routing]`,
    /// and `[[tasks.pipelines]]` so saved TOML files write only the `[gateways.*]` schema.
    pub fn to_canonical_for_save(&self) -> Self {
        let mut out = self.clone();
        out.normalize_gateways();
        out.llm.providers.clear();
        out.llm.models.clear();
        out.llm.auto_routing = None;
        out.tasks.pipelines.clear();
        out.tasks.enabled = false;
        out
    }
}

fn find_gemini_provider_for_live(
    gateways: &IndexMap<String, GatewayGroupConfig>,
    legacy_llm_providers: &HashMap<String, LlmProviderConfig>,
) -> GatewayProviderConfig {
    let is_gemini_candidate = |name: &str, fmt: GatewayProviderFormat, base_url: &str| -> bool {
        matches!(
            fmt,
            GatewayProviderFormat::Gemini | GatewayProviderFormat::GeminiDecision
        ) && !name.contains("gcloud")
            && !base_url.contains("speech.googleapis.com")
    };

    // 1. Prefer existing `[gateways.*]` providers (llm first, then decision, then any)
    let mut ordered_groups: Vec<&GatewayGroupConfig> = gateways
        .iter()
        .filter(|(id, g)| *id == "llm" || g.kind == GatewayKind::Llm)
        .map(|(_, g)| g)
        .collect();
    for (id, g) in gateways {
        if id != "llm" && g.kind != GatewayKind::Llm {
            ordered_groups.push(g);
        }
    }
    let from_gateways = ordered_groups.iter().find_map(|g| {
        g.providers
            .get("gemini")
            .filter(|p| is_gemini_candidate("gemini", p.format, &p.base_url))
            .or_else(|| {
                g.providers
                    .iter()
                    .find(|(k, p)| is_gemini_candidate(k, p.format, &p.base_url))
                    .map(|(_, p)| p)
            })
            .cloned()
    });

    let mut gp = if let Some(found) = from_gateways {
        found
    } else if let Some(legacy_src) = legacy_llm_providers.get("gemini").or_else(|| {
        legacy_llm_providers.iter().find_map(|(k, p)| {
            if p.format == ProviderFormat::Gemini
                && !k.contains("gcloud")
                && !p.base_url.contains("speech.googleapis.com")
            {
                Some(p)
            } else {
                None
            }
        })
    }) {
        GatewayProviderConfig::from(legacy_src)
    } else {
        GatewayProviderConfig {
            host: None,
            format: GatewayProviderFormat::Gemini,
            base_url: "https://generativelanguage.googleapis.com".to_string(),
            account_id: None,
            api_key: Some("$GEMINI_API_KEY".to_string()),
            api_key_limits: Default::default(),
            api_keys: Vec::new(),
            key_strategy: Default::default(),
            api_key_pool: None,
            oauth_pool: None,
            auth_header: None,
            auth_prefix: None,
            headers: HashMap::new(),
            api_revision: None,
            poll_interval_ms: None,
            max_poll_timeout_seconds: None,
            timeout_seconds: None,
            description: Some("Google Gemini Live API".to_string()),
            decision_gateway: None,
            decision_rerank: None,
            native_tools: Vec::new(),
            chromium_version: None,
            enabled: true,
        }
    };

    gp.format = GatewayProviderFormat::Gemini;
    let trimmed_base = gp.base_url.trim();
    if trimmed_base.is_empty() || trimmed_base.contains("generativelanguage.googleapis.com") {
        gp.base_url = "https://generativelanguage.googleapis.com".to_string();
    }
    gp
}

fn ensure_default_live_gateway(
    gateways: &mut IndexMap<String, GatewayGroupConfig>,
    legacy_llm_providers: &HashMap<String, LlmProviderConfig>,
    enabled_default: bool,
) -> bool {
    if gateways.values().any(|g| g.kind == GatewayKind::Live)
        || gateways.contains_key("live")
        || gateways
            .iter()
            .any(|(id, g)| g.effective_path(id) == "/live/v1")
    {
        return false;
    }

    let live_provider = find_gemini_provider_for_live(gateways, legacy_llm_providers);
    let live_group = ensure_group(gateways, "live", GatewayKind::Live, enabled_default, true);
    live_group.implicit_default = true;
    live_group.description = Some("Realtime Gemini Live gateway".to_string());
    live_group
        .providers
        .insert("gemini".to_string(), live_provider);
    live_group.combos.push(GatewayComboConfig {
        cache: None,
        mcp_tools: None,
        json_guard: None,
        id: "gemini-live".to_string(),
        aliases: Vec::new(),
        strategy: LlmRoutingStrategy::Priority,
        targets: vec![
            GatewayTargetConfig {
                combo: None,
                provider: "gemini".to_string(),
                model: "gemini-4-live".to_string(),
                priority: 1,
                weight: 1,
                input_cost_per_million: 0.0,
                output_cost_per_million: 0.0,
                unit_cost: None,
                supports_vision: true,
                supports_audio: true,
                supports_tools: true,
                native_tools: None,
                adapter: None,
                method: None,
                endpoint_path: None,
                headers: HashMap::new(),
                static_params: HashMap::new(),
                param_value_map: HashMap::new(),
                request_template: None,
                response_map: HashMap::new(),
                output_mode: Default::default(),
                timeout_seconds: None,
                max_concurrent_sessions: None,
                audio_input_cost_per_million: None,
                audio_output_cost_per_million: None,
                video_input_cost_per_million: None,
                default_voice: None,
                context_compression: None,
                transparent_resume: None,
                enabled: true,
            },
            GatewayTargetConfig {
                combo: None,
                provider: "gemini".to_string(),
                model: "gemini-3.8-live".to_string(),
                priority: 2,
                weight: 1,
                input_cost_per_million: 0.0,
                output_cost_per_million: 0.0,
                unit_cost: None,
                supports_vision: true,
                supports_audio: true,
                supports_tools: true,
                native_tools: None,
                adapter: None,
                method: None,
                endpoint_path: None,
                headers: HashMap::new(),
                static_params: HashMap::new(),
                param_value_map: HashMap::new(),
                request_template: None,
                response_map: HashMap::new(),
                output_mode: Default::default(),
                timeout_seconds: None,
                max_concurrent_sessions: None,
                audio_input_cost_per_million: None,
                audio_output_cost_per_million: None,
                video_input_cost_per_million: None,
                default_voice: None,
                context_compression: None,
                transparent_resume: None,
                enabled: true,
            },
        ],
        auto: None,
        split: None,
        vision_fallback_model: None,
        audio_fallback_model: None,
        vision_bridge_prompt: None,
        audio_bridge_prompt: None,
        cooldown_seconds: None,
        max_retries: None,
        nested_timeout_seconds: None,
        nested_max_sends: None,
        description: Some("Gemini 4 Live with Gemini 3.8 Live fallback".to_string()),
        enabled: true,
    });
    true
}
