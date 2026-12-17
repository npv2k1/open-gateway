use crate::tasks::*;

impl TaskGateway {
    pub(in crate::tasks) async fn resolve_target_conn_async(
        &self,
        task_id: &str,
        target_idx: usize,
        target: &TaskTargetConfig,
        state: &AppState,
    ) -> anyhow::Result<ResolvedTargetConn> {
        let mut conn =
            self.resolve_target_base_and_keys(task_id, target_idx, target, &state.llm)?;
        let oauth_pool = if let Some(ref p) = target.oauth_pool {
            Some(p.clone())
        } else if target.api_keys.is_empty()
            && target.api_key.is_none()
            && target.api_key_pool.is_none()
        {
            if let Some(ref prov_name) = target.provider {
                let active_llm = self.effective_llm(&state.llm);
                active_llm
                    .config()
                    .providers
                    .get(prov_name)
                    .or_else(|| self.llm_config.providers.get(prov_name))
                    .and_then(|p| p.oauth_pool.clone())
            } else {
                None
            }
        } else {
            None
        };

        if let Some(pool_id) = oauth_pool {
            let oauth_mgr = self
                .oauth
                .as_ref()
                .or_else(|| state.llm.oauth())
                .unwrap_or(&state.oauth);
            let tokens = oauth_mgr.acquire_pool_candidates(&pool_id).await?;
            conn.2 = tokens.iter().map(ResolvedProviderKey::from_oauth).collect();
        }
        Ok(conn)
    }

    pub(in crate::tasks) fn candidate_keys_for_standalone(
        &self,
        slot: &str,
        single_key: Option<&str>,
        inline_keys: &[ProviderApiKeyConfig],
        strategy: ApiKeyStrategy,
        pool_ref: Option<&str>,
    ) -> Vec<ResolvedProviderKey> {
        if !inline_keys.is_empty() {
            let mut items: Vec<(usize, &ProviderApiKeyConfig, String)> = inline_keys
                .iter()
                .enumerate()
                .filter_map(|(i, k)| {
                    if !k.enabled {
                        return None;
                    }
                    resolve_env_value(&k.key).map(|sec| (i, k, sec))
                })
                .collect();
            if !items.is_empty() {
                match strategy {
                    ApiKeyStrategy::RoundRobin => {
                        if let Ok(mut rr) = self.standalone_key_rr.write() {
                            let c = rr.entry(slot.to_string()).or_insert(0);
                            let off = *c % items.len();
                            *c = c.wrapping_add(1);
                            items.rotate_left(off);
                        }
                    }
                    ApiKeyStrategy::Random => {
                        let mut rng = rand::thread_rng();
                        for i in (1..items.len()).rev() {
                            let j = rng.gen_range(0..=i);
                            items.swap(i, j);
                        }
                    }
                    ApiKeyStrategy::Weight => {
                        let mut rng = rand::thread_rng();
                        let mut weighted = Vec::with_capacity(items.len());
                        while !items.is_empty() {
                            let total_w: u32 = items.iter().map(|(_, k, _)| k.weight.max(1)).sum();
                            let pick = rng.gen_range(0..total_w);
                            let mut acc = 0u32;
                            let mut chosen = 0;
                            for (idx, (_, k, _)) in items.iter().enumerate() {
                                acc += k.weight.max(1);
                                if pick < acc {
                                    chosen = idx;
                                    break;
                                }
                            }
                            weighted.push(items.remove(chosen));
                        }
                        items = weighted;
                    }
                }
                return items
                    .into_iter()
                    .map(|(i, k, sec)| ResolvedProviderKey {
                        quota: QuotaKey::configured(slot, &sec, k.limits),
                        key_index: Some(i),
                        pool: None,
                        label: k
                            .label
                            .as_deref()
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                            .map(str::to_string)
                            .unwrap_or_else(|| format!("key#{}", i + 1)),
                        secret: Some(sec),
                        account_id: k.account_id.as_deref().and_then(resolve_env_value),
                        header_name: None,
                        query_param_name: None,
                        oauth_connection_id: None,
                        oauth_header_prefix: None,
                        oauth_extra_headers: HashMap::new(),
                    })
                    .collect();
            }
        }

        if let Some(pool_name) = pool_ref {
            if let Some(sel) = self.api_key_selectors.get(pool_name) {
                let scope = format!("pool:{}", pool_name);
                let mut seen = Vec::new();
                for (index, entry) in sel.ordered_entries() {
                    if let Some(sec) = resolve_env_value(&entry.key) {
                        if !seen.iter().any(|s: &ResolvedProviderKey| {
                            s.secret.as_deref() == Some(sec.as_str())
                        }) {
                            seen.push(ResolvedProviderKey {
                                quota: QuotaKey::configured(&scope, &sec, entry.limits),
                                key_index: Some(index),
                                pool: Some(pool_name.to_string()),
                                label: format!("pool:{}/{}", pool_name, index + 1),
                                secret: Some(sec),
                                account_id: entry.account_id.as_deref().and_then(resolve_env_value),
                                header_name: Some(sel.header_name.clone()),
                                query_param_name: sel.query_param_name.clone(),
                                oauth_connection_id: None,
                                oauth_header_prefix: None,
                                oauth_extra_headers: HashMap::new(),
                            });
                        }
                    }
                }
                if !seen.is_empty() {
                    return seen;
                }
            }
        }

        let sec = single_key.and_then(resolve_env_value);
        vec![ResolvedProviderKey {
            quota: None,
            key_index: None,
            pool: None,
            label: if sec.is_some() {
                "default".into()
            } else {
                "keyless".into()
            },
            secret: sec,
            account_id: None,
            header_name: None,
            query_param_name: None,
            oauth_connection_id: None,
            oauth_header_prefix: None,
            oauth_extra_headers: HashMap::new(),
        }]
    }
}
