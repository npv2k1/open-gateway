//! Target eligibility rules shared by the chat router and the routing preview.
//!
//! The router uses [`config_exclusion`] and [`request_exclusion`] to filter targets.
//! [`preview`] evaluates the same rules for sample request metadata without
//! calling upstreams, writing usage, advancing round-robin counters or touching
//! cooldown state.

use crate::config::{
    AutoRoutingStrategy, LlmConfig, LlmModelConfig, LlmModelTarget, LlmRoutingStrategy,
    ProviderFormat,
};
use crate::llm::catalog;
use crate::llm::types::IngressFormat;
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// Reason a target cannot serve a request
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Exclusion {
    pub code: &'static str,
    pub message: String,
}

fn exclusion(code: &'static str, message: impl Into<String>) -> Option<Exclusion> {
    Some(Exclusion {
        code,
        message: message.into(),
    })
}

/// Configuration-level checks applied when a combo is resolved.
pub fn config_exclusion(config: &LlmConfig, target: &LlmModelTarget) -> Option<Exclusion> {
    if !target.enabled {
        return exclusion("target_disabled", "The target is disabled");
    }
    if let Some(id) = &target.combo {
        return if config
            .models
            .iter()
            .any(|model| model.enabled && model.id == *id)
        {
            None
        } else {
            exclusion("combo_missing", format!("Combo '{id}' is unavailable"))
        };
    }
    match config.providers.get(&target.provider) {
        None => exclusion(
            "provider_missing",
            format!("Provider '{}' is not configured", target.provider),
        ),
        Some(provider) if !provider.enabled => exclusion(
            "provider_disabled",
            format!("Provider '{}' is disabled", target.provider),
        ),
        Some(_) => None,
    }
}

/// Request-level checks applied after a route is resolved.
pub fn request_exclusion(
    config: &LlmConfig,
    provider: &str,
    model: &str,
    supports_tools: bool,
    ingress: IngressFormat,
    has_tools: bool,
) -> Option<Exclusion> {
    let format = config.providers.get(provider).map(|p| p.format);
    if matches!(
        format,
        Some(ProviderFormat::Jev | ProviderFormat::CloudflareClef)
    ) {
        return exclusion(
            "jev_provider",
            "Decision-only providers serve /decisions only, not chat",
        );
    }
    let is_gemini = format == Some(ProviderFormat::Gemini);
    let is_decision_model = format == Some(ProviderFormat::GeminiDecision)
        || (is_gemini && catalog::is_gemini_decision_model(model));
    let is_decision = ingress == IngressFormat::GeminiDecision;
    if is_decision && !is_decision_model {
        return exclusion(
            "ingress_mismatch",
            "Gemini /decisions requires a Gemini Decision 1 target",
        );
    }
    if !is_decision && is_decision_model {
        return exclusion(
            "ingress_mismatch",
            "Gemini Decision 1 targets serve /decisions only",
        );
    }
    if ingress == IngressFormat::Gemini && !is_gemini {
        return exclusion(
            "ingress_mismatch",
            "Native Gemini requests need a Gemini-format provider",
        );
    }
    if has_tools && !supports_tools {
        return exclusion(
            "tools_unsupported",
            "The request has tools, and this target does not support tool calling",
        );
    }
    None
}

/// Whether a chat request carries tool / function definitions
pub fn request_uses_tools(body: &Value) -> bool {
    let non_empty = |key: &str| match body.get(key) {
        Some(Value::Array(items)) => !items.is_empty(),
        Some(Value::Null) | None => false,
        Some(_) => true,
    };
    non_empty("tools") || non_empty("functions")
}

/// Error message when every target of a route was excluded for this request
pub fn no_target_message(ingress: IngressFormat, reasons: &[Exclusion]) -> &'static str {
    if !reasons.is_empty() && reasons.iter().all(|r| r.code == "tools_unsupported") {
        return "No target of this model supports tool calling";
    }
    match ingress {
        IngressFormat::GeminiDecision => "No Gemini Decision 1 target is configured for this model",
        IngressFormat::Gemini => "No Gemini text generation target is configured for this model. Use /decisions for Gemini Decision 1",
        _ => "No chat target is configured for this model. Use /decisions for Gemini Decision 1",
    }
}

/// Minimal sample request metadata entered by an administrator
#[derive(Debug, Clone, Deserialize)]
pub struct SampleRequest {
    #[serde(default)]
    pub gateway: Option<String>,
    pub model: String,
    #[serde(default = "default_ingress")]
    pub ingress: String,
    #[serde(default)]
    pub tools: bool,
    #[serde(default)]
    pub image: bool,
    #[serde(default)]
    pub audio: bool,
}

fn default_ingress() -> String {
    "openai".into()
}

fn parse_ingress(value: &str) -> Result<IngressFormat, String> {
    match value {
        "openai" => Ok(IngressFormat::OpenAi),
        "anthropic" => Ok(IngressFormat::Anthropic),
        "gemini" => Ok(IngressFormat::Gemini),
        "gemini_decision" => Ok(IngressFormat::GeminiDecision),
        other => Err(format!(
            "Unknown ingress '{other}'. Use openai, anthropic, gemini or gemini_decision"
        )),
    }
}

/// One configured target and how the router would treat it
#[derive(Debug, Serialize)]
pub struct TargetPreview {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub combo: Option<String>,
    pub provider: String,
    pub model: String,
    pub priority: u32,
    pub weight: u32,
    /// Position in the attempt order, starting at 1. `None` when excluded.
    pub order: Option<usize>,
    pub eligible: bool,
    pub reasons: Vec<Exclusion>,
    pub notes: Vec<String>,
    pub cooling_down: bool,
    /// False when the target is eligible but past the retry budget
    pub within_attempt_budget: bool,
}

/// A part of the result that depends on runtime state, not configuration alone
#[derive(Debug, Serialize)]
pub struct Uncertainty {
    pub kind: &'static str,
    pub message: String,
}

#[derive(Debug, Serialize)]
pub struct RoutePreview {
    pub source: String,
    pub requested_model: String,
    pub ingress: String,
    /// Combo or model the request resolves to
    pub resolved_model: Option<String>,
    /// How the requested name matched: id, alias or provider_passthrough
    pub matched_by: Option<&'static str>,
    pub strategy: Option<LlmRoutingStrategy>,
    pub max_attempts: usize,
    pub targets: Vec<TargetPreview>,
    /// Combos auto routing may pick; set only for the `auto` model
    pub candidate_combos: Vec<String>,
    pub deterministic: bool,
    pub uncertainties: Vec<Uncertainty>,
    pub error: Option<String>,
}

/// Evaluate routing for a sample request against `config`.
///
/// `cooling_down(combo, provider, model)` reads cooldown state; it must not modify it.
pub fn preview(
    config: &LlmConfig,
    source: &str,
    request: &SampleRequest,
    cooling_down: &dyn Fn(Option<&str>, &str, &str) -> bool,
) -> Result<RoutePreview, String> {
    let ingress = parse_ingress(request.ingress.trim())?;
    let requested = request.model.trim();
    let mut out = RoutePreview {
        source: source.into(),
        requested_model: requested.into(),
        ingress: ingress.as_str().into(),
        resolved_model: None,
        matched_by: None,
        strategy: None,
        max_attempts: 0,
        targets: Vec::new(),
        candidate_combos: Vec::new(),
        deterministic: true,
        uncertainties: Vec::new(),
        error: None,
    };
    if requested.is_empty() {
        out.error = Some("Model cannot be empty".into());
        return Ok(out);
    }
    if !config.enabled {
        out.error = Some("The LLM router is disabled in this configuration".into());
        return Ok(out);
    }

    let found = config
        .models
        .iter()
        .find(|m| m.enabled && (m.id == requested || m.aliases.iter().any(|a| a == requested)));
    let (targets, model_cfg): (Vec<LlmModelTarget>, Option<&LlmModelConfig>) = match found {
        Some(model) => {
            out.matched_by = Some(if model.id == requested { "id" } else { "alias" });
            out.resolved_model = Some(model.id.clone());
            out.strategy = Some(model.strategy);
            (model.targets.clone(), Some(model))
        }
        None => match requested.split_once('/') {
            Some((provider_name, upstream)) if config.providers.contains_key(provider_name) => {
                let provider = &config.providers[provider_name];
                out.matched_by = Some("provider_passthrough");
                out.resolved_model = Some(requested.into());
                if !provider.enabled {
                    out.error = Some(format!("Provider '{provider_name}' is disabled"));
                    return Ok(out);
                }
                if upstream.trim().is_empty() {
                    out.error = Some(format!("Upstream model missing in '{requested}'"));
                    return Ok(out);
                }
                let passthrough = LlmModelTarget {
                    combo: None,
                    provider: provider_name.into(),
                    model: upstream.into(),
                    priority: 1,
                    weight: 1,
                    input_cost_per_million: 0.0,
                    output_cost_per_million: 0.0,
                    supports_vision: true,
                    supports_audio: provider.format == ProviderFormat::Gemini,
                    supports_tools: true,
                    native_tools: None,
                    enabled: true,
                };
                (vec![passthrough], None)
            }
            _ => {
                out.error = Some(format!("Unknown model '{requested}'"));
                return Ok(out);
            }
        },
    };

    if let Some(split) = model_cfg
        .and_then(|model| model.split.as_ref())
        .filter(|_| out.strategy == Some(LlmRoutingStrategy::Split))
    {
        out.candidate_combos = std::iter::once(split.planner.clone())
            .chain(std::iter::once(split.worker.clone()))
            .chain(split.aggregator.clone())
            .collect();
        out.candidate_combos.dedup();
        out.deterministic = false;
        out.uncertainties.push(Uncertainty {
            kind: "planner",
            message: format!(
                "The planner chooses up to {} subtasks; workers run at most {} in parallel",
                split.max_subtasks, split.max_parallel
            ),
        });
        if ingress != IngressFormat::OpenAi {
            out.error = Some("Split is supported only on /chat/completions".into());
        }
        return Ok(out);
    }

    if let Some(model) = model_cfg.filter(|m| m.strategy == LlmRoutingStrategy::Auto) {
        if let Some(auto) = model.auto.as_ref() {
            let mut combos: Vec<String> = match auto.mode {
                crate::config::gateways::ComboAutoMode::Difficulty => {
                    [auto.fast_combo.clone(), auto.strong_combo.clone()]
                        .into_iter()
                        .flatten()
                        .collect()
                }
                crate::config::gateways::ComboAutoMode::Rules => auto
                    .rules
                    .iter()
                    .map(|r| r.combo.clone())
                    .chain(auto.strong_combo.clone())
                    .collect(),
            };
            combos.dedup();
            out.candidate_combos = combos;
            out.deterministic = false;
            let mode_label = match auto.mode {
                crate::config::gateways::ComboAutoMode::Difficulty => "difficulty",
                crate::config::gateways::ComboAutoMode::Rules => "rules",
            };
            out.uncertainties.push(Uncertainty {
                kind: "classifier",
                message: format!(
                    "Combo '{}' uses strategy 'auto' (mode={}, decision_gateway='{}', decision_combo='{}', shadow={}): a classifier call at request time picks the combo",
                    model.id, mode_label, auto.decision_gateway, auto.decision_combo, auto.shadow
                ),
            });
            if ingress != IngressFormat::OpenAi {
                out.error = Some("Auto routing is supported only on /chat/completions".into());
            }
        }
    } else if let Some(model) = model_cfg.filter(|m| m.id == "auto") {
        if let Some(auto) = config.auto_routing.as_ref() {
            let mut combos: Vec<String> = match auto.strategy {
                AutoRoutingStrategy::Difficulty => {
                    [auto.fast_combo.clone(), auto.strong_combo.clone()]
                        .into_iter()
                        .flatten()
                        .collect()
                }
                AutoRoutingStrategy::CustomRules => auto
                    .rules
                    .iter()
                    .map(|r| r.combo.clone())
                    .chain(auto.strong_combo.clone())
                    .collect(),
            };
            combos.dedup();
            out.candidate_combos = combos;
            out.deterministic = false;
            out.uncertainties.push(Uncertainty {
                kind: "classifier",
                message: format!(
                    "Model '{}' uses auto routing: a classifier call at request time picks the combo. The preview does not call it, so the targets below are the auto model's own targets, not the final choice",
                    model.id
                ),
            });
            if ingress != IngressFormat::OpenAi {
                out.error = Some("Auto routing is supported only on /chat/completions".into());
            }
        }
    }

    let helper = |own: Option<&String>, default: &Option<String>| {
        own.or(default.as_ref())
            .map(|s| s.trim())
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
    };
    let vision_helper = helper(
        model_cfg.and_then(|m| m.vision_fallback_model.as_ref()),
        &config.default_vision_fallback_model,
    );
    let audio_helper = helper(
        model_cfg.and_then(|m| m.audio_fallback_model.as_ref()),
        &config.default_audio_fallback_model,
    );

    let nested = targets.iter().any(|target| target.combo.is_some());
    let mut eligible: Vec<usize> = Vec::new();
    for (index, target) in targets.iter().enumerate() {
        let mut item = TargetPreview {
            combo: target.combo.clone(),
            provider: target.provider.clone(),
            model: target.model.clone(),
            priority: target.priority,
            weight: target.weight,
            order: None,
            eligible: false,
            reasons: Vec::new(),
            notes: Vec::new(),
            cooling_down: false,
            within_attempt_budget: false,
        };
        item.reasons.extend(config_exclusion(config, target));
        if let Some(child) = &target.combo {
            if item.reasons.is_empty() {
                let chat = matches!(
                    ingress,
                    IngressFormat::OpenAi | IngressFormat::Anthropic | IngressFormat::Gemini
                );
                let eligible_leaf = chat
                    && config.any_combo_leaf(child, 1, &|leaf| {
                        config_exclusion(config, leaf).is_none()
                            && request_exclusion(
                                config,
                                &leaf.provider,
                                &leaf.model,
                                leaf.supports_tools,
                                ingress,
                                request.tools,
                            )
                            .is_none()
                            && (!request.image || leaf.supports_vision)
                            && (!request.audio || leaf.supports_audio)
                    });
                if !eligible_leaf {
                    item.reasons.extend(exclusion(
                        "no_eligible_leaf",
                        "No enabled leaf can serve the request",
                    ));
                }
                item.notes.push(
                    "This combo applies its own strategy and retry budget when reached".into(),
                );
            }
        } else if item.reasons.is_empty() {
            item.reasons.extend(request_exclusion(
                config,
                &target.provider,
                &target.model,
                target.supports_tools,
                ingress,
                request.tools,
            ));
        }
        if target.combo.is_none()
            && item.reasons.is_empty()
            && ingress != IngressFormat::GeminiDecision
        {
            for (needed, native, helper, kind) in [
                (
                    request.image,
                    target.supports_vision,
                    if nested { &None } else { &vision_helper },
                    "vision",
                ),
                (
                    request.audio,
                    target.supports_audio,
                    if nested { &None } else { &audio_helper },
                    "audio",
                ),
            ] {
                if !needed || native {
                    continue;
                }
                match helper {
                    Some(helper) => item.notes.push(format!(
                        "No native {kind} support: the helper model '{helper}' describes the input first"
                    )),
                    None => item.reasons.push(Exclusion {
                        code: "modality_unsupported",
                        message: format!("No native {kind} support and no {kind} fallback helper model is configured"),
                    }),
                }
            }
        }
        if item.reasons.is_empty() {
            item.eligible = true;
            item.cooling_down = target.combo.is_none()
                && cooling_down(
                    model_cfg.map(|combo| combo.id.as_str()),
                    &target.provider,
                    &target.model,
                );
            eligible.push(index);
        }
        out.targets.push(item);
    }

    // Same ordering as LlmSelector::order_candidates, without advancing counters.
    let (mut healthy, cooled): (Vec<usize>, Vec<usize>) = eligible
        .into_iter()
        .partition(|&i| !out.targets[i].cooling_down);
    match out.strategy.unwrap_or_default() {
        LlmRoutingStrategy::Priority | LlmRoutingStrategy::Auto | LlmRoutingStrategy::Split => {
            healthy.sort_by_key(|&i| targets[i].priority)
        }
        strategy if healthy.len() > 1 => {
            out.deterministic = false;
            let (kind, message) = match strategy {
                LlmRoutingStrategy::RoundRobin => ("round_robin", "Round robin rotates the first target on each request. Targets are shown in configuration order"),
                LlmRoutingStrategy::Weighted => ("random", "Weighted strategy draws the order at random by weight. Targets are shown in configuration order"),
                _ => ("random", "Random strategy shuffles the order on each request. Targets are shown in configuration order"),
            };
            out.uncertainties.push(Uncertainty {
                kind,
                message: message.into(),
            });
        }
        _ => {}
    }
    if !cooled.is_empty() {
        out.uncertainties.push(Uncertainty {
            kind: "cooldown",
            message: "Some targets are cooling down on the running gateway and move to the end of the order until it expires".into(),
        });
    }
    let order: Vec<usize> = healthy.into_iter().chain(cooled).collect();
    let max_retries = model_cfg
        .and_then(|m| m.max_retries)
        .unwrap_or(if model_cfg.is_some() {
            config.default_max_retries
        } else {
            0
        });
    out.max_attempts = (1 + max_retries as usize).min(order.len());
    for (position, &index) in order.iter().enumerate() {
        let item = &mut out.targets[index];
        item.order = Some(position + 1);
        item.within_attempt_budget = position < out.max_attempts;
        if item.cooling_down {
            item.notes
                .push("Cooling down on the running gateway".into());
        }
        if !item.within_attempt_budget {
            item.notes.push(format!(
                "Beyond the retry budget of {} attempt(s); tried only if an earlier target is skipped before sending",
                out.max_attempts
            ));
        }
    }
    if order.is_empty() && out.error.is_none() && out.candidate_combos.is_empty() {
        let reasons: Vec<Exclusion> = out.targets.iter().flat_map(|t| t.reasons.clone()).collect();
        out.error = Some(if targets.is_empty() {
            "The model has no targets".into()
        } else if reasons.iter().all(|r| r.code == "modality_unsupported") {
            "No target can accept this request's media input".into()
        } else {
            no_target_message(ingress, &reasons).into()
        });
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn config(supports_tools_second: bool) -> LlmConfig {
        serde_json::from_value(json!({
            "enabled": true,
            "providers": {
                "alpha": {"base_url": "https://alpha.invalid/v1"},
                "beta": {"base_url": "https://beta.invalid/v1"},
            },
            "models": [{
                "id": "combo",
                "aliases": ["combo-alias"],
                "targets": [
                    {"provider": "alpha", "model": "tool-model", "priority": 1},
                    {"provider": "beta", "model": "plain-model", "priority": 2, "supports_tools": supports_tools_second},
                ]
            }]
        }))
        .unwrap()
    }

    fn sample(model: &str, tools: bool) -> SampleRequest {
        SampleRequest {
            gateway: None,
            model: model.into(),
            ingress: "openai".into(),
            tools,
            image: false,
            audio: false,
        }
    }

    #[test]
    fn tools_request_keeps_only_tool_capable_target_with_reason() {
        let cfg = config(false);
        let out = preview(&cfg, "active", &sample("combo-alias", true), &|_, _, _| {
            false
        })
        .unwrap();
        assert_eq!(out.resolved_model.as_deref(), Some("combo"));
        assert_eq!(out.matched_by, Some("alias"));
        assert!(out.deterministic);
        assert!(out.error.is_none());
        assert_eq!(out.targets[0].order, Some(1));
        assert!(out.targets[0].eligible);
        assert!(!out.targets[1].eligible);
        assert_eq!(out.targets[1].order, None);
        assert_eq!(out.targets[1].reasons[0].code, "tools_unsupported");

        let plain = preview(&cfg, "active", &sample("combo", false), &|_, _, _| false).unwrap();
        assert!(plain.targets.iter().all(|t| t.eligible));
        assert_eq!(plain.targets[1].order, Some(2));
    }

    #[test]
    fn random_strategies_and_cooldown_are_flagged() {
        let mut cfg = config(true);
        cfg.models[0].strategy = LlmRoutingStrategy::Weighted;
        let out = preview(&cfg, "draft", &sample("combo", false), &|_, _, _| false).unwrap();
        assert!(!out.deterministic);
        assert!(out.uncertainties.iter().any(|u| u.kind == "random"));
        // Cooldown is reported, but a single healthy target is still deterministic.
        let mut cfg = config(true);
        cfg.models[0].targets[1].enabled = false;
        let out = preview(&cfg, "draft", &sample("combo", false), &|_, _, _| true).unwrap();
        assert!(out.targets[0].cooling_down);
        assert_eq!(out.targets[1].reasons[0].code, "target_disabled");
        assert!(out.uncertainties.iter().any(|u| u.kind == "cooldown"));
    }

    #[test]
    fn auto_model_is_marked_classifier_dependent() {
        let cfg: LlmConfig = serde_json::from_value(json!({
            "enabled": true,
            "providers": {"g": {"base_url": "https://g.invalid", "format": "gemini"}},
            "models": [
                {"id": "fast", "targets": [{"provider": "g", "model": "gemini-2.5-flash"}]},
                {"id": "auto", "targets": [{"provider": "g", "model": "gemini-2.5-pro"}]}
            ],
            "auto_routing": {"decision_provider": "g", "fast_combo": "fast"}
        }))
        .unwrap();
        let out = preview(&cfg, "active", &sample("auto", false), &|_, _, _| false).unwrap();
        assert!(!out.deterministic);
        assert_eq!(out.uncertainties[0].kind, "classifier");
        assert_eq!(out.candidate_combos, vec!["fast".to_string()]);
    }

    #[test]
    fn unknown_model_and_bad_ingress() {
        let cfg = config(true);
        let out = preview(&cfg, "active", &sample("nope", false), &|_, _, _| false).unwrap();
        assert_eq!(out.error.as_deref(), Some("Unknown model 'nope'"));
        let mut bad = sample("combo", false);
        bad.ingress = "grpc".into();
        assert!(preview(&cfg, "active", &bad, &|_, _, _| false).is_err());
    }

    #[test]
    fn detects_tools_in_request_body() {
        assert!(request_uses_tools(
            &json!({"tools": [{"type": "function"}]})
        ));
        assert!(request_uses_tools(&json!({"functions": [{"name": "f"}]})));
        assert!(!request_uses_tools(&json!({"tools": []})));
        assert!(!request_uses_tools(&json!({"messages": []})));
    }
}
