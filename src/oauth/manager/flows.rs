use crate::oauth::*;

impl OAuthManager {
    pub async fn test_pool(&self, pool_id: &str) -> anyhow::Result<OAuthPoolTestResult> {
        let pool = self
            .get_pool(pool_id)
            .ok_or_else(|| anyhow::anyhow!("Unknown OAuth pool '{}'", pool_id))?;
        let eff = resolve_effective_pool(&pool);
        let candidates = self.acquire_pool_candidates(pool_id).await?;
        let tok = candidates
            .into_iter()
            .next()
            .ok_or_else(|| anyhow::anyhow!("No active OAuth connections in pool '{}'", pool_id))?;

        if pool.grant == OAuthGrantType::McpDiscovery {
            let mcp_url = eff.resource.clone().or_else(|| {
                let cipher = self.cipher().ok()?;
                let row = crate::pg::ops_a::block(
                    crate::pg::ops_a::ops_a(&self.storage)
                        .get_oauth_connection_row(&tok.connection_id),
                )
                .ok()??;
                let plain = cipher
                    .decrypt(
                        &row.secret_ciphertext,
                        &connection_aad(&row.pool_id, &row.id),
                    )
                    .ok()?;
                let sec = serde_json::from_slice::<OAuthConnectionSecret>(&plain).ok()?;
                sec.resource
            });
            if let Some(mcp_url) = mcp_url {
                let rpc = json!({
                    "jsonrpc": "2.0",
                    "id": "oauth-test",
                    "method": "tools/list",
                    "params": {}
                });
                let mut req = self
                    .client
                    .post(&mcp_url)
                    .header("Accept", "application/json, text/event-stream")
                    .json(&rpc);
                req = tok.apply_to_reqwest(req);
                match req.send().await {
                    Ok(resp) => {
                        let st = resp.status().as_u16();
                        let ok = resp.status().is_success();
                        let body_txt = resp.text().await.unwrap_or_default();
                        let msg = if ok {
                            let count =
                                serde_json::from_str::<Value>(&body_txt).ok().and_then(|v| {
                                    v.get("result")?.get("tools")?.as_array().map(|a| a.len())
                                });
                            match count {
                                Some(n) => format!("MCP tools/list succeeded ({} tool(s))", n),
                                None => format!("MCP tools/list succeeded (HTTP {})", st),
                            }
                        } else {
                            format!("MCP tools/list returned HTTP {}", st)
                        };
                        return Ok(OAuthPoolTestResult {
                            ok,
                            pool_id: pool_id.to_string(),
                            connection_id: Some(tok.connection_id),
                            token_preview: Some(tok.token_preview),
                            status: Some(st),
                            message: msg,
                        });
                    }
                    Err(e) => {
                        return Ok(OAuthPoolTestResult {
                            ok: false,
                            pool_id: pool_id.to_string(),
                            connection_id: Some(tok.connection_id),
                            token_preview: Some(tok.token_preview),
                            status: None,
                            message: format!("MCP request failed: {}", e.without_url()),
                        });
                    }
                }
            }
        }

        if let Some(ref userinfo_url) = eff.userinfo_url {
            let mut req = self.client.get(userinfo_url);
            req = tok.apply_to_reqwest(req);
            match req.send().await {
                Ok(resp) => {
                    let st = resp.status().as_u16();
                    let ok = resp.status().is_success();
                    return Ok(OAuthPoolTestResult {
                        ok,
                        pool_id: pool_id.to_string(),
                        connection_id: Some(tok.connection_id),
                        token_preview: Some(tok.token_preview),
                        status: Some(st),
                        message: if ok {
                            format!("Userinfo check succeeded ({})", st)
                        } else {
                            format!("Userinfo check returned HTTP {}", st)
                        },
                    });
                }
                Err(e) => {
                    return Ok(OAuthPoolTestResult {
                        ok: false,
                        pool_id: pool_id.to_string(),
                        connection_id: Some(tok.connection_id),
                        token_preview: Some(tok.token_preview),
                        status: None,
                        message: format!("Userinfo request failed: {}", e.without_url()),
                    });
                }
            }
        }

        Ok(OAuthPoolTestResult {
            ok: true,
            pool_id: pool_id.to_string(),
            connection_id: Some(tok.connection_id),
            token_preview: Some(tok.token_preview),
            status: Some(200),
            message: "Active OAuth access token acquired cleanly".to_string(),
        })
    }

    pub async fn probe_mcp(&self, mcp_url: &str) -> McpOAuthProbeResult {
        discovery::probe_mcp_oauth(&self.client, mcp_url).await
    }

    /// Start browser PKCE S256 Authorization Code flow for `authorization_code` or `mcp_discovery` pools.
    pub async fn start_connect_flow(
        &self,
        pool_id: &str,
        actor: &str,
        custom_label: Option<String>,
    ) -> anyhow::Result<ConnectFlowResponse> {
        let _cipher = self.cipher()?;
        let pool = self
            .get_pool(pool_id)
            .ok_or_else(|| anyhow::anyhow!("Unknown OAuth pool '{}'", pool_id))?;
        let eff = resolve_effective_pool(&pool);
        let redirect_uri = self.pool_redirect_uri(&pool).ok_or_else(|| {
            anyhow::anyhow!(
                "oauth.public_base_url (or the pool's redirect_uri) must be configured before connecting browser OAuth flows"
            )
        })?;

        let mut discovered: Option<McpOAuthProbeResult> = None;
        let (
            authorize_url,
            token_url,
            revoke_url,
            userinfo_url,
            client_id,
            client_secret,
            dcr_client_id,
            dcr_client_secret,
            resource,
            scopes,
        ) = match pool.grant {
            OAuthGrantType::AuthorizationCode => {
                let auth_u = eff.authorize_url.ok_or_else(|| {
                    anyhow::anyhow!("OAuth pool '{}' requires authorize_url", pool_id)
                })?;
                let tok_u = eff.token_url.ok_or_else(|| {
                    anyhow::anyhow!("OAuth pool '{}' requires token_url", pool_id)
                })?;
                let cid = resolve_opt_env(eff.client_id).ok_or_else(|| {
                    anyhow::anyhow!("OAuth pool '{}' requires client_id", pool_id)
                })?;
                let csec = resolve_opt_env(eff.client_secret);
                (
                    auth_u,
                    tok_u,
                    eff.revoke_url,
                    eff.userinfo_url,
                    cid,
                    csec,
                    None,
                    None,
                    eff.resource,
                    eff.scopes,
                )
            }
            OAuthGrantType::McpDiscovery => {
                let mcp_url = eff.resource.clone().ok_or_else(|| {
                    anyhow::anyhow!(
                        "OAuth pool '{}' with grant=mcp_discovery requires resource URL",
                        pool_id
                    )
                })?;
                let mut auth_u = eff.authorize_url.clone();
                let mut tok_u = eff.token_url.clone();
                let mut rev_u = eff.revoke_url.clone();
                let mut ui_u = eff.userinfo_url.clone();
                let mut reg_u: Option<String> = None;
                let mut res_val = Some(mcp_url.clone());
                let mut scopes = eff.scopes.clone();

                let static_cid = resolve_opt_env(eff.client_id);

                // Without a client ID, discovery is also needed for the registration endpoint.
                if auth_u.is_none() || tok_u.is_none() || static_cid.is_none() {
                    let probe = discovery::probe_mcp_oauth(&self.client, &mcp_url).await;
                    if let Some(err) = probe.error.clone() {
                        if probe.authorization_endpoint.is_none() || probe.token_endpoint.is_none()
                        {
                            anyhow::bail!("MCP OAuth discovery failed for '{}': {}", mcp_url, err);
                        }
                    }
                    auth_u = auth_u.or_else(|| probe.authorization_endpoint.clone());
                    tok_u = tok_u.or_else(|| probe.token_endpoint.clone());
                    rev_u = rev_u.or_else(|| probe.revocation_endpoint.clone());
                    ui_u = ui_u.or_else(|| probe.userinfo_endpoint.clone());
                    reg_u = probe.registration_endpoint.clone();
                    if let Some(ref discovered_res) = probe.resource {
                        res_val = Some(discovered_res.clone());
                    }
                    if scopes.is_empty() && !probe.suggested_scopes.is_empty() {
                        scopes = probe.suggested_scopes.clone();
                    }
                    discovered = Some(probe);
                }

                let auth_u = auth_u.ok_or_else(|| {
                    anyhow::anyhow!("MCP discovery did not yield an authorization_endpoint")
                })?;
                let tok_u = tok_u.ok_or_else(|| {
                    anyhow::anyhow!("MCP discovery did not yield a token_endpoint")
                })?;

                let static_csec = resolve_opt_env(eff.client_secret);
                let (cid, csec, dcr_cid, dcr_csec) = if let Some(cid) = static_cid {
                    (cid, static_csec, None, None)
                } else if let Some(ref reg_ep) = reg_u {
                    let reg = discovery::register_dynamic_client(
                        &self.client,
                        reg_ep,
                        &redirect_uri,
                        &format!("open-gateway ({})", pool_id),
                        &scopes,
                    )
                    .await?;
                    (
                        reg.client_id.clone(),
                        reg.client_secret.clone(),
                        Some(reg.client_id),
                        reg.client_secret,
                    )
                } else {
                    anyhow::bail!(
                        "OAuth pool '{}' has no static client_id and MCP Authorization Server exposes no registration_endpoint (RFC 7591)",
                        pool_id
                    );
                };

                (
                    auth_u, tok_u, rev_u, ui_u, cid, csec, dcr_cid, dcr_csec, res_val, scopes,
                )
            }
            _ => {
                anyhow::bail!(
                    "OAuth pool '{}' uses '{}' grant and does not support browser Authorization Code connect flow",
                    pool_id,
                    pool.grant.as_str()
                );
            }
        };

        let (code_verifier, code_challenge) = generate_pkce_s256()?;
        let state = generate_random_b64url(24)?;
        let now = now_unix();
        let expires_in_secs = 600i64;

        let mut url = reqwest::Url::parse(&authorize_url)
            .map_err(|e| anyhow::anyhow!("Invalid authorize_url '{}': {}", authorize_url, e))?;
        // Google rejects repeated parameters, and the `google` preset URL already carries
        // access_type/prompt: only add the ones that are missing.
        let has_param = |name: &str| url.query_pairs().any(|(k, _)| k == name);
        let add_access_type = !has_param("access_type");
        let add_prompt = !has_param("prompt");
        {
            let mut q = url.query_pairs_mut();
            q.append_pair("response_type", "code");
            q.append_pair("client_id", &client_id);
            q.append_pair("redirect_uri", &redirect_uri);
            q.append_pair("state", &state);
            q.append_pair("code_challenge", &code_challenge);
            q.append_pair("code_challenge_method", "S256");
            if !scopes.is_empty() {
                q.append_pair("scope", &scopes.join(" "));
            }
            if let Some(ref res) = resource {
                q.append_pair("resource", res);
            }
            if authorize_url.contains("accounts.google.com") {
                if add_access_type {
                    q.append_pair("access_type", "offline");
                }
                if add_prompt {
                    q.append_pair("prompt", "consent");
                }
            }
        }

        let pending = PendingOAuthState {
            pool_id: pool_id.to_string(),
            code_verifier,
            redirect_uri: redirect_uri.clone(),
            token_url,
            revoke_url,
            userinfo_url,
            client_id,
            client_secret,
            dcr_client_id,
            dcr_client_secret,
            resource,
            scopes,
            label: custom_label,
            actor: actor.to_string(),
            expires_at: now + expires_in_secs,
        };

        {
            let mut guard = self
                .pending_states
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            guard.retain(|_, v| v.expires_at > now);
            guard.insert(state.clone(), pending);
        }

        Ok(ConnectFlowResponse {
            pool_id: pool_id.to_string(),
            authorize_url: url.to_string(),
            redirect_uri,
            state,
            expires_in_secs,
            discovered,
        })
    }

    /// Atomically consume a single-use OAuth state, exchange the code with PKCE verifier, and store the encrypted connection.
    pub async fn complete_callback(
        &self,
        code: &str,
        state: &str,
    ) -> anyhow::Result<CallbackResult> {
        let code = code.trim();
        let state = state.trim();
        if code.is_empty() {
            anyhow::bail!("Missing authorization code");
        }
        if state.is_empty() {
            anyhow::bail!("Missing OAuth state");
        }

        let now = now_unix();
        let pending = {
            let mut guard = self
                .pending_states
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            guard.retain(|k, v| k == state || v.expires_at > now);
            guard.remove(state)
        };

        let Some(pending) = pending else {
            anyhow::bail!("Invalid or already used OAuth state");
        };
        if now > pending.expires_at {
            anyhow::bail!("OAuth state expired (10 minute window exceeded)");
        }

        let cipher = self.cipher()?;
        let mut form = vec![
            ("grant_type".to_string(), "authorization_code".to_string()),
            ("code".to_string(), code.to_string()),
            ("redirect_uri".to_string(), pending.redirect_uri.clone()),
            ("client_id".to_string(), pending.client_id.clone()),
            ("code_verifier".to_string(), pending.code_verifier.clone()),
        ];
        if let Some(ref cs) = pending.client_secret {
            form.push(("client_secret".to_string(), cs.clone()));
        }
        if let Some(ref res) = pending.resource {
            form.push(("resource".to_string(), res.clone()));
        }

        let tok = self
            .post_token_form(&pending.token_url, &form)
            .await
            .map_err(|e| anyhow::anyhow!("Authorization code exchange failed: {}", e))?;

        let access = tok
            .access_token
            .filter(|s| !s.trim().is_empty())
            .ok_or_else(|| anyhow::anyhow!("Token endpoint response missing access_token"))?;
        let granted_scopes = parse_scope_response(tok.scope.as_deref(), &pending.scopes);
        let issued_at = now_unix();
        let exp = tok.expires_in.map(|ttl| issued_at + ttl);

        let mut account_label = pending.label.clone();
        let mut subject: Option<String> = None;
        let mut email: Option<String> = None;
        if let Some(ref ui_url) = pending.userinfo_url {
            if let Ok(resp) = self
                .client
                .get(ui_url)
                .bearer_auth(&access)
                .header("Accept", "application/json")
                .send()
                .await
            {
                if resp.status().is_success() {
                    if let Ok(info) = resp.json::<Value>().await {
                        email = info
                            .get("email")
                            .and_then(Value::as_str)
                            .map(str::to_string);
                        subject = info.get("sub").or_else(|| info.get("id")).and_then(|v| {
                            v.as_str()
                                .map(str::to_string)
                                .or_else(|| v.as_i64().map(|n| n.to_string()))
                        });
                        if account_label.is_none() {
                            account_label = email
                                .clone()
                                .or_else(|| {
                                    info.get("login")
                                        .and_then(Value::as_str)
                                        .map(str::to_string)
                                })
                                .or_else(|| {
                                    info.get("name").and_then(Value::as_str).map(str::to_string)
                                })
                                .or_else(|| subject.clone());
                        }
                    }
                }
            }
        }

        let sec = OAuthConnectionSecret {
            access_token: access,
            refresh_token: tok.refresh_token,
            token_type: tok.token_type.or_else(|| Some("Bearer".to_string())),
            id_token: tok.id_token,
            dcr_client_id: pending.dcr_client_id,
            dcr_client_secret: pending.dcr_client_secret,
            client_id: Some(pending.client_id),
            client_secret: pending.client_secret,
            token_url: Some(pending.token_url),
            revoke_url: pending.revoke_url,
            resource: pending.resource.clone(),
            ..Default::default()
        };

        let preview = mask_token_preview(&sec.access_token);
        let conn_id = uuid::Uuid::new_v4().to_string();
        let ciphertext = cipher.encrypt(
            &serde_json::to_vec(&sec)?,
            &connection_aad(&pending.pool_id, &conn_id),
        )?;
        let ts = now_iso();
        let row = OAuthConnectionRow {
            id: conn_id.clone(),
            pool_id: pending.pool_id.clone(),
            owner: None,
            label: account_label,
            subject,
            email,
            scopes: granted_scopes,
            state: OAUTH_STATE_ACTIVE.to_string(),
            enabled: true,
            token_preview: preview,
            secret_ciphertext: ciphertext,
            issued_at: Some(issued_at),
            expires_at: exp,
            last_refreshed_at: Some(issued_at),
            last_used_at: None,
            use_count: 0,
            last_error: None,
            metadata: json!({
                "grant": if pending.resource.is_some() { "mcp_discovery_or_code" } else { "authorization_code" },
                "resource": pending.resource,
            }),
            created_at: ts.clone(),
            updated_at: ts.clone(),
        };

        crate::pg::ops_a::ops_a(&self.storage)
            .upsert_oauth_connection(&row)
            .await?;
        let detail_str = json!({ "scopes": row.scopes, "resource": pending.resource }).to_string();
        let _ = crate::pg::ops_a::ops_a(&self.storage)
            .insert_oauth_audit(
                &ts,
                &pending.actor,
                "connect",
                &pending.pool_id,
                Some(&conn_id),
                Some(&detail_str),
            )
            .await;
        self.sync_metrics();
        info!(
            "Connected OAuth account '{}' into pool '{}'",
            row.id, pending.pool_id
        );

        Ok(CallbackResult {
            ok: true,
            pool_id: pending.pool_id,
            connection: OAuthConnectionSummary::from(&row),
            message: "Connected".to_string(),
        })
    }
}
