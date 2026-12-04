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
    provider_fmt == Some(ProviderFormat::Jev)
        || (provider_fmt == Some(ProviderFormat::Gemini)
            && catalog::is_gemini_decision_model(model_id))
}

fn is_embedding_only_model(model: &LlmModelConfig, providers: &HashMap<String, LlmProviderConfig>) -> (bool, bool) {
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

fn is_decision_only_model(model: &LlmModelConfig, providers: &HashMap<String, LlmProviderConfig>) -> (bool, bool) {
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
        .map(|k| format!("{}:{}:{}", k.label.as_deref().unwrap_or(""), k.key, k.weight))
        .collect();
    format!(
        "{}|{}|{}|{}|{}",
        p.format.as_str(),
        p.base_url.trim().trim_end_matches('/'),
        p.api_key.as_deref().unwrap_or(""),
        p.api_key_pool.as_deref().unwrap_or(""),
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
    let has_default = gateways
        .values()
        .any(|g| g.kind == kind && g.default);
    gateways.entry(id.to_string()).or_insert_with(|| GatewayGroupConfig {
        kind,
        path: Some(format!("/{}/v1", id)),
        ingress: kind.default_ingress(),
        enabled,
        default: make_default && !has_default,
        description: None,
        providers: IndexMap::new(),
        combos: Vec::new(),
    })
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
            } else if target.api_key.is_some() {
                gp.api_key = target.api_key.clone();
                gp.api_keys.clear();
                gp.api_key_pool = None;
            } else if target.api_key_pool.is_some() {
                gp.api_key_pool = target.api_key_pool.clone();
                gp.api_keys.clear();
                gp.api_key = None;
            }
            Some((prov_name.clone(), gp))
        } else {
            None
        }
    } else if let Some(ref url) = target.url {
        let base_url = url.trim().to_string();
        let gp = GatewayProviderConfig {
            format: fmt,
            base_url,
            api_key: target.api_key.clone(),
            api_key_limits: Default::default(),
            api_keys: target.api_keys.clone(),
            key_strategy: target.key_strategy.clone(),
            api_key_pool: target.api_key_pool.clone(),
            auth_header: target.auth_header.clone(),
            auth_prefix: target.auth_prefix.clone(),
            headers: target.headers.clone(),
            timeout_seconds: target.timeout_seconds,
            description: None,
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
            enabled: t.enabled,
        });
    }

    group.combos.push(GatewayComboConfig {
        id: pipeline.id.clone(),
        aliases: Vec::new(),
        strategy: pipeline.strategy,
        targets,
        auto: None,
        vision_fallback_model: None,
        audio_fallback_model: None,
        vision_bridge_prompt: None,
        audio_bridge_prompt: None,
        cooldown_seconds: pipeline.cooldown_seconds,
        max_retries: pipeline.max_retries,
        description: pipeline.description.clone(),
        enabled: pipeline.enabled,
    });
}

impl GatewayConfig {
    /// Populate `self.gateways` from legacy `[llm]` and `[tasks]` if `[gateways]` is empty.
    pub fn normalize_gateways(&mut self) {
        if !self.gateways.is_empty() {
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
                    embedding_combos.push(GatewayComboConfig::from(model));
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
                    decision_combos.push(GatewayComboConfig::from(model));
                    continue;
                }
                if mixed_dec {
                    warnings.push(format!(
                        "Model '{}' mixes decision and chat targets; kept in group 'llm'",
                        model.id
                    ));
                }

                llm_combos.push(GatewayComboConfig::from(model));
            }

            let mut llm_providers = IndexMap::new();
            let mut prov_keys: Vec<&String> = self.llm.providers.keys().collect();
            prov_keys.sort();
            for k in prov_keys {
                let p = &self.llm.providers[k];
                if p.format != ProviderFormat::Jev {
                    llm_providers.insert(k.clone(), GatewayProviderConfig::from(p));
                }
            }

            if let Some(ref auto) = self.llm.auto_routing {
                let dec_group = ensure_group(
                    &mut gateways,
                    "decision",
                    GatewayKind::Decision,
                    self.llm.enabled,
                    true,
                );
                if let Some(dec_prov) = self.llm.providers.get(&auto.decision_provider) {
                    dec_group
                        .providers
                        .entry(auto.decision_provider.clone())
                        .or_insert_with(|| GatewayProviderConfig::from(dec_prov));
                }
                let classifier_id = "auto-classifier".to_string();
                if !dec_group.combos.iter().any(|c| c.id == classifier_id) {
                    dec_group.combos.push(GatewayComboConfig {
                        id: classifier_id.clone(),
                        aliases: Vec::new(),
                        strategy: LlmRoutingStrategy::Priority,
                        targets: vec![GatewayTargetConfig {
                            provider: auto.decision_provider.clone(),
                            model: "gemini-decision-1".to_string(),
                            priority: 1,
                            weight: 1,
                            input_cost_per_million: 0.10,
                            output_cost_per_million: 0.0,
                            unit_cost: None,
                            supports_vision: false,
                            supports_audio: false,
                            supports_tools: false,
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
                            enabled: true,
                        }],
                        auto: None,
                        vision_fallback_model: None,
                        audio_fallback_model: None,
                        vision_bridge_prompt: None,
                        audio_bridge_prompt: None,
                        cooldown_seconds: None,
                        max_retries: None,
                        description: Some("Migrated auto-routing classifier".to_string()),
                        enabled: true,
                    });
                }

                let mut strong_combo = auto.strong_combo.clone();
                let mut fast_combo = auto.fast_combo.clone();
                if let Some(am) = auto_model_cfg {
                    if strong_combo.is_none() {
                        let inline_strong: Vec<GatewayTargetConfig> = am
                            .targets
                            .iter()
                            .filter(|t| t.priority == 1)
                            .map(GatewayTargetConfig::from)
                            .collect();
                        if !inline_strong.is_empty() {
                            let id = "auto-strong".to_string();
                            llm_combos.push(GatewayComboConfig {
                                id: id.clone(),
                                aliases: Vec::new(),
                                strategy: LlmRoutingStrategy::Priority,
                                targets: inline_strong,
                                auto: None,
                                vision_fallback_model: None,
                                audio_fallback_model: None,
                                vision_bridge_prompt: None,
                                audio_bridge_prompt: None,
                                cooldown_seconds: am.cooldown_seconds,
                                max_retries: am.max_retries,
                                description: Some("Migrated auto strong tier".to_string()),
                                enabled: true,
                            });
                            strong_combo = Some(id);
                        }
                    }
                    if fast_combo.is_none() {
                        let inline_fast: Vec<GatewayTargetConfig> = am
                            .targets
                            .iter()
                            .filter(|t| t.priority == 2)
                            .map(GatewayTargetConfig::from)
                            .collect();
                        if !inline_fast.is_empty() {
                            let id = "auto-fast".to_string();
                            llm_combos.push(GatewayComboConfig {
                                id: id.clone(),
                                aliases: Vec::new(),
                                strategy: LlmRoutingStrategy::Priority,
                                targets: inline_fast,
                                auto: None,
                                vision_fallback_model: None,
                                audio_fallback_model: None,
                                vision_bridge_prompt: None,
                                audio_bridge_prompt: None,
                                cooldown_seconds: am.cooldown_seconds,
                                max_retries: am.max_retries,
                                description: Some("Migrated auto fast tier".to_string()),
                                enabled: true,
                            });
                            fast_combo = Some(id);
                        }
                    }
                    llm_combos.push(GatewayComboConfig {
                        id: "auto".to_string(),
                        aliases: am.aliases.clone(),
                        strategy: LlmRoutingStrategy::Auto,
                        targets: Vec::new(),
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
            llm_group.providers = llm_providers;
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
                    let group = ensure_group(
                        &mut gateways,
                        group_id,
                        kind,
                        self.tasks.enabled,
                        true,
                    );
                    migrate_pipeline_to_group(pipeline, &self.llm.providers, group, &mut warnings);
                } else {
                    warnings.push(format!(
                        "Task pipeline '{}' has task_type '{:?}' which has no direct gateway kind; skipped automatic migration",
                        pipeline.id, pipeline.task_type
                    ));
                }
            }
        }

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
