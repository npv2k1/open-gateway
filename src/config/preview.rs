//! Configuration comparison for dashboard previews. Values are used for comparison
//! only. The response contains resource identifiers and change kinds.
use super::GatewayConfig;
use serde::Serialize;
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};

pub fn revision(config: &GatewayConfig) -> String {
    let mut value = serde_json::json!(config);
    value.sort_all_objects();
    format!("\"{:x}\"", Sha256::digest(value.to_string().as_bytes()))
}

#[derive(Debug, Serialize)]
pub struct Change {
    section: &'static str,
    name: String,
    action: &'static str,
}

#[derive(Debug, Serialize)]
pub struct Preview {
    pub revision: String,
    changes: Vec<Change>,
    impacted_routes: BTreeSet<String>,
    impacted_models: BTreeSet<String>,
}

type Resources = BTreeMap<(&'static str, String), Value>;

fn resources(config: &GatewayConfig) -> Resources {
    let root = serde_json::json!(config);
    let mut items = Resources::new();
    for section in [
        "server",
        "health",
        "metrics",
        "admin",
        "ui",
        "master_access_token",
        "static_files",
        "tasks",
        "mcp",
        "oauth",
        "alerts",
        "budget",
    ] {
        items.insert((section, section.to_owned()), root[section].clone());
    }
    for (section, values) in [
        ("api_key_pools", &root["api_key_pools"]),
        ("hosts", &root["hosts"]),
        ("oauth_pools", &root["oauth_pools"]),
        ("providers", &root["llm"]["providers"]),
    ] {
        if let Some(obj) = values.as_object() {
            for (name, value) in obj {
                items.insert((section, name.clone()), value.clone());
            }
        }
    }
    for (gw_id, gw) in &config.gateways {
        let gw_val = &root["gateways"][gw_id];
        let mut settings = gw_val.clone();
        if let Some(obj) = settings.as_object_mut() {
            obj.remove("providers");
            obj.remove("combos");
        }
        items.insert(("gateway", gw_id.clone()), settings);
        for (prov_name, _) in &gw.providers {
            items.insert(
                ("gateway_providers", format!("{}/{}", gw_id, prov_name)),
                gw_val["providers"][prov_name].clone(),
            );
        }
        for (idx, combo) in gw.combos.iter().enumerate() {
            items.insert(
                ("gateway_combos", format!("{}/{}", gw_id, combo.id)),
                gw_val["combos"][idx].clone(),
            );
        }
    }
    // Keep duplicate route paths together and retain their relative precedence.
    for (index, route) in config.routes.iter().enumerate() {
        let group = items
            .entry(("routes", route.path.clone()))
            .or_insert_with(|| Value::Array(Vec::new()));
        group
            .as_array_mut()
            .unwrap()
            .push(root["routes"][index].clone());
    }
    for (index, model) in config.llm.models.iter().enumerate() {
        items.insert(
            ("models", model.id.clone()),
            root["llm"]["models"][index].clone(),
        );
    }
    let mut llm_settings = root["llm"].clone();
    let settings = llm_settings.as_object_mut().unwrap();
    settings.remove("providers");
    settings.remove("models");
    if let Some(auto_routing) = settings.remove("auto_routing") {
        items.insert(("llm_auto_routing", "auto".into()), auto_routing);
    }
    items.insert(("llm", "settings".into()), llm_settings);
    items
}

pub fn compare(old: &GatewayConfig, new: &GatewayConfig) -> Preview {
    let before = resources(old);
    let after = resources(new);
    let mut changes = Vec::new();
    let mut routes = BTreeSet::new();
    let mut models = BTreeSet::new();
    let mut providers = BTreeSet::new();
    let mut pools = BTreeSet::new();
    let mut hosts = BTreeSet::new();
    let mut oauth_pools = BTreeSet::new();
    let mut all_models = false;
    let mut all_routes = false;
    for key in before.keys().chain(after.keys()).collect::<BTreeSet<_>>() {
        let (section, name) = key;
        let action = match (before.get(key), after.get(key)) {
            (Some(a), Some(b)) if a == b => continue,
            (Some(_), Some(_)) => "modified",
            (None, _) => "added",
            _ => "removed",
        };
        changes.push(Change {
            section,
            name: name.clone(),
            action,
        });
        match *section {
            "routes" => {
                routes.insert(name.clone());
            }
            "models" | "llm_auto_routing" => {
                models.insert(name.clone());
            }
            "gateway_combos" => {
                if let Some((_, combo_id)) = name.split_once('/') {
                    models.insert(combo_id.to_string());
                } else {
                    models.insert(name.clone());
                }
            }
            "providers" | "gateway_providers" => {
                providers.insert(name.clone());
            }
            "gateway" => all_models = true,
            "api_key_pools" => {
                pools.insert(name.clone());
            }
            "hosts" => {
                hosts.insert(name.clone());
            }
            "oauth_pools" => {
                oauth_pools.insert(name.clone());
            }
            "llm" => all_models = true,
            "server" | "master_access_token" => {
                all_models = true;
                all_routes = true;
            }
            _ => {}
        }
    }
    // Route precedence and duplicate model aliases can depend on declaration order.
    // Compare only resources present on both sides so additions remain additions.
    for (section, old_order, new_order, impacted) in [
        (
            "routes",
            old.routes.iter().map(|r| &r.path).collect::<Vec<_>>(),
            new.routes.iter().map(|r| &r.path).collect::<Vec<_>>(),
            &mut routes,
        ),
        (
            "models",
            old.llm.models.iter().map(|m| &m.id).collect(),
            new.llm.models.iter().map(|m| &m.id).collect(),
            &mut models,
        ),
    ] {
        let retained_old: Vec<_> = old_order
            .into_iter()
            .filter(|id| after.contains_key(&(section, (*id).clone())))
            .collect();
        let retained_new: Vec<_> = new_order
            .into_iter()
            .filter(|id| before.contains_key(&(section, (*id).clone())))
            .collect();
        if retained_old != retained_new {
            changes.push(Change {
                section,
                name: "declaration order".into(),
                action: "modified",
            });
            impacted.extend(retained_old.into_iter().chain(retained_new).cloned());
        }
    }
    for config in [old, new] {
        for (name, provider) in &config.llm.providers {
            if provider.host.as_ref().is_some_and(|h| hosts.contains(h))
                || provider
                    .api_key_pool
                    .as_ref()
                    .is_some_and(|p| pools.contains(p))
                || provider
                    .oauth_pool
                    .as_ref()
                    .is_some_and(|p| oauth_pools.contains(p))
            {
                providers.insert(name.clone());
            }
        }
        for (gw_id, gw) in &config.gateways {
            for (prov_name, provider) in &gw.providers {
                if provider.host.as_ref().is_some_and(|h| hosts.contains(h))
                    || provider
                        .api_key_pool
                        .as_ref()
                        .is_some_and(|p| pools.contains(p))
                    || provider
                        .oauth_pool
                        .as_ref()
                        .is_some_and(|p| oauth_pools.contains(p))
                {
                    providers.insert(format!("{}/{}", gw_id, prov_name));
                    providers.insert(prov_name.clone());
                }
            }
        }
        for route in &config.routes {
            if all_routes
                || route
                    .api_key_pool
                    .as_ref()
                    .is_some_and(|p| pools.contains(p))
                || route
                    .oauth_pool
                    .as_ref()
                    .is_some_and(|p| oauth_pools.contains(p))
            {
                routes.insert(route.path.clone());
            }
        }
    }
    for model in old.llm.models.iter().chain(&new.llm.models) {
        if all_models
            || model
                .targets
                .iter()
                .any(|t| providers.contains(&t.provider))
        {
            models.insert(model.id.clone());
        }
    }
    for (gw_id, gw) in old.gateways.iter().chain(new.gateways.iter()) {
        for combo in &gw.combos {
            if all_models
                || combo.targets.iter().any(|t| {
                    providers.contains(&format!("{}/{}", gw_id, t.provider))
                        || providers.contains(&t.provider)
                })
            {
                models.insert(combo.id.clone());
            }
        }
    }
    for config in [old, new] {
        if config.llm.auto_routing.as_ref().is_some_and(|routing| {
            providers.contains(&routing.decision_provider)
                || [routing.fast_combo.as_ref(), routing.strong_combo.as_ref()]
                    .into_iter()
                    .flatten()
                    .any(|id| models.contains(id))
                || routing
                    .rules
                    .iter()
                    .any(|rule| models.contains(&rule.combo))
        }) {
            models.insert("auto".into());
        }
    }
    // Bridge helpers resolve a virtual model/alias or a direct provider/model.
    let mut affected_helpers = models.clone();
    for config in [old, new] {
        for model in &config.llm.models {
            if models.contains(&model.id) {
                affected_helpers.extend(model.aliases.iter().cloned());
            }
        }
    }
    for config in [old, new] {
        for model in &config.llm.models {
            let helpers = [
                model
                    .vision_fallback_model
                    .as_ref()
                    .or(config.llm.default_vision_fallback_model.as_ref()),
                model
                    .audio_fallback_model
                    .as_ref()
                    .or(config.llm.default_audio_fallback_model.as_ref()),
            ];
            if helpers.into_iter().flatten().any(|name| {
                affected_helpers.contains(name)
                    || name
                        .split_once('/')
                        .is_some_and(|(p, _)| providers.contains(p))
            }) {
                models.insert(model.id.clone());
            }
        }
    }
    Preview {
        revision: revision(old),
        changes,
        impacted_routes: routes,
        impacted_models: models,
    }
}
