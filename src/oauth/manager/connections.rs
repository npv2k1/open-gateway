use crate::oauth::*;

impl OAuthManager {
    pub fn list_connections(
        &self,
        pool_id: Option<&str>,
    ) -> anyhow::Result<Vec<OAuthConnectionSummary>> {
        crate::pg::ops_a::block(
            crate::pg::ops_a::ops_a(&self.storage).list_oauth_connections(pool_id),
        )
    }

    pub fn list_audit(
        &self,
        pool_id: Option<&str>,
        limit: usize,
    ) -> anyhow::Result<Vec<OAuthAuditEntry>> {
        crate::pg::ops_a::block(
            crate::pg::ops_a::ops_a(&self.storage).list_oauth_audit(pool_id, limit),
        )
    }

    pub async fn create_connection(
        &self,
        pool_id: &str,
        req: CreateOAuthConnectionRequest,
        actor: &str,
    ) -> anyhow::Result<OAuthConnectionSummary> {
        let cipher = self.cipher()?;
        let pool = self
            .get_pool(pool_id)
            .ok_or_else(|| anyhow::anyhow!("Unknown OAuth pool '{}'", pool_id))?;
        let eff = resolve_effective_pool(&pool);
        let now = now_unix();
        let ts = now_iso();
        let conn_id = format!("oa_{}", &uuid::Uuid::new_v4().simple().to_string()[..12]);

        let (secret, scopes, subject, email, expires_at, metadata) = match pool.grant {
            OAuthGrantType::StaticToken => {
                let raw = req
                    .access_token
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .ok_or_else(|| {
                        anyhow::anyhow!("Static token connection requires access_token")
                    })?;
                let exp = req
                    .expires_at
                    .or_else(|| req.expires_in.map(|ttl| now + ttl));
                let sec = OAuthConnectionSecret {
                    access_token: raw.to_string(),
                    refresh_token: req.refresh_token.clone(),
                    token_type: Some("Bearer".to_string()),
                    ..Default::default()
                };
                (
                    sec,
                    req.scopes.unwrap_or_else(|| eff.scopes.clone()),
                    None,
                    None,
                    exp,
                    json!({ "grant": "static_token" }),
                )
            }
            OAuthGrantType::ClientCredentials => {
                let token_url = req
                    .token_url
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string)
                    .or(eff.token_url)
                    .ok_or_else(|| {
                        anyhow::anyhow!(
                            "OAuth pool '{}' requires token_url for client_credentials",
                            pool_id
                        )
                    })?;
                let client_id = req
                    .client_id
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string)
                    .or(eff.client_id)
                    .ok_or_else(|| {
                        anyhow::anyhow!(
                            "OAuth pool '{}' requires client_id for client_credentials",
                            pool_id
                        )
                    })?;
                let client_secret = req
                    .client_secret
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string)
                    .or(eff.client_secret);

                let scopes = req.scopes.unwrap_or_else(|| eff.scopes.clone());
                let tok = self
                    .exchange_client_credentials(
                        &token_url,
                        &client_id,
                        client_secret.as_deref(),
                        &scopes,
                        eff.resource.as_deref(),
                    )
                    .await
                    .map_err(|e| anyhow::anyhow!(e))?;

                let access = tok.access_token.ok_or_else(|| {
                    anyhow::anyhow!("Token endpoint response missing access_token")
                })?;
                let exp = tok.expires_in.map(|ttl| now + ttl);
                let granted_scopes = parse_scope_response(tok.scope.as_deref(), &scopes);
                let sec = OAuthConnectionSecret {
                    access_token: access,
                    refresh_token: tok.refresh_token,
                    token_type: tok.token_type,
                    client_id: req.client_id,
                    client_secret: req.client_secret,
                    token_url: Some(token_url),
                    ..Default::default()
                };
                (
                    sec,
                    granted_scopes,
                    Some(client_id),
                    None,
                    exp,
                    json!({ "grant": "client_credentials" }),
                )
            }
            OAuthGrantType::GoogleServiceAccount => {
                let sa_raw = req
                    .service_account_json
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .ok_or_else(|| {
                        anyhow::anyhow!(
                            "Google Service Account connection requires service_account_json"
                        )
                    })?;
                let creds = jwt::parse_service_account_json(sa_raw)?;
                let scopes = req.scopes.unwrap_or_else(|| eff.scopes.clone());
                let token_url = eff
                    .token_url
                    .or_else(|| creds.token_uri.clone())
                    .unwrap_or_else(|| jwt::DEFAULT_GOOGLE_TOKEN_URI.to_string());
                let assertion = jwt::build_service_account_jwt_assertion(
                    &creds,
                    &scopes,
                    Some(&token_url),
                    now,
                )?;
                let tok = self
                    .exchange_jwt_assertion(&token_url, &assertion)
                    .await
                    .map_err(|e| anyhow::anyhow!(e))?;
                let access = tok.access_token.ok_or_else(|| {
                    anyhow::anyhow!("Google token endpoint response missing access_token")
                })?;
                let exp = tok.expires_in.map(|ttl| now + ttl);
                let sec = OAuthConnectionSecret {
                    access_token: access,
                    token_type: tok.token_type.or_else(|| Some("Bearer".to_string())),
                    service_account_json: Some(sa_raw.to_string()),
                    token_url: Some(token_url),
                    ..Default::default()
                };
                (
                    sec,
                    scopes,
                    Some(creds.client_email.clone()),
                    Some(creds.client_email.clone()),
                    exp,
                    json!({
                        "grant": "google_service_account",
                        "project_id": creds.project_id,
                    }),
                )
            }
            OAuthGrantType::AuthorizationCode | OAuthGrantType::McpDiscovery => {
                anyhow::bail!(
                    "OAuth pool '{}' uses '{}' grant; start browser authorization via POST /oauth/pools/{}/connect",
                    pool_id,
                    pool.grant.as_str(),
                    pool_id
                );
            }
        };

        let preview = mask_token_preview(&secret.access_token);
        let secret_json = serde_json::to_vec(&secret)?;
        let ciphertext = cipher.encrypt(&secret_json, &connection_aad(pool_id, &conn_id))?;
        let row = OAuthConnectionRow {
            id: conn_id.clone(),
            pool_id: pool_id.to_string(),
            owner: req.owner,
            label: req
                .label
                .or_else(|| email.clone())
                .or_else(|| subject.clone()),
            subject,
            email,
            scopes,
            state: OAUTH_STATE_ACTIVE.to_string(),
            enabled: true,
            token_preview: preview,
            secret_ciphertext: ciphertext,
            issued_at: Some(now),
            expires_at,
            last_refreshed_at: Some(now),
            last_used_at: None,
            use_count: 0,
            last_error: None,
            metadata,
            created_at: ts.clone(),
            updated_at: ts.clone(),
        };
        crate::pg::ops_a::ops_a(&self.storage)
            .upsert_oauth_connection(&row)
            .await?;
        let _ = crate::pg::ops_a::ops_a(&self.storage)
            .insert_oauth_audit(
                &ts,
                actor,
                "connect",
                pool_id,
                Some(&conn_id),
                Some(&format!("grant={}", pool.grant.as_str())),
            )
            .await;
        self.sync_metrics();
        Ok(OAuthConnectionSummary::from(&row))
    }

    pub async fn acquire_pool_candidates(
        &self,
        pool_id: &str,
    ) -> anyhow::Result<Vec<ResolvedOAuthToken>> {
        let pool = self
            .get_pool(pool_id)
            .ok_or_else(|| anyhow::anyhow!("Unknown OAuth pool '{}'", pool_id))?;
        if !pool.enabled {
            anyhow::bail!("OAuth pool '{}' is disabled", pool_id);
        }
        let mut rows = crate::pg::ops_a::ops_a(&self.storage)
            .list_oauth_connection_rows(Some(pool_id))
            .await?;
        if rows.is_empty() && has_configured_client_credentials(&pool) {
            // Single-flight so concurrent first requests create one connection.
            let lock = self.connection_lock(&format!("auto:{pool_id}"));
            let _guard = lock.lock().await;
            if crate::pg::ops_a::ops_a(&self.storage)
                .list_oauth_connection_rows(Some(pool_id))
                .await?
                .is_empty()
            {
                self.create_connection(pool_id, CreateOAuthConnectionRequest::default(), "auto")
                    .await
                    .map_err(|e| {
                        anyhow::anyhow!("OAuth pool '{}' could not connect: {}", pool_id, e)
                    })?;
            }
            rows = crate::pg::ops_a::ops_a(&self.storage)
                .list_oauth_connection_rows(Some(pool_id))
                .await?;
        }
        let now = now_unix();

        let mut usable: Vec<(OAuthConnectionRow, OAuthConnectionSecret)> = Vec::new();
        for row in rows {
            if !row.enabled {
                continue;
            }
            if !matches!(
                row.state.as_str(),
                OAUTH_STATE_ACTIVE | OAUTH_STATE_EXPIRING | "refreshing"
            ) {
                continue;
            }
            let expired = row.expires_at.is_some_and(|e| e <= now);
            let proactive = should_proactively_refresh(&row, now);

            if (expired || proactive) && pool.grant != OAuthGrantType::StaticToken {
                match self
                    .refresh_connection_inner(&row.id, None, None, false)
                    .await
                {
                    Ok((updated_row, updated_sec)) => {
                        usable.push((updated_row, updated_sec));
                        continue;
                    }
                    Err(e) => {
                        if expired {
                            warn!(
                                "OAuth connection {} expired and refresh failed: {}",
                                row.id, e
                            );
                            continue;
                        }
                    }
                }
            } else if expired && pool.grant == OAuthGrantType::StaticToken {
                let _ = crate::pg::ops_a::ops_a(&self.storage)
                    .update_oauth_connection_state(
                        &row.id,
                        OAUTH_STATE_ERROR,
                        Some("Static token expired"),
                        &now_iso(),
                    )
                    .await;
                self.sync_metrics();
                continue;
            }

            let cipher = self.cipher()?;
            let plain = cipher.decrypt(
                &row.secret_ciphertext,
                &connection_aad(&row.pool_id, &row.id),
            )?;
            let sec: OAuthConnectionSecret = serde_json::from_slice(&plain)?;
            usable.push((row, sec));
        }

        if usable.is_empty() {
            anyhow::bail!("OAuth pool '{}' has no active connections", pool_id);
        }

        match pool.strategy {
            OAuthPoolStrategy::Failover => {
                // Keep created_at ASC order from storage
            }
            OAuthPoolStrategy::RoundRobin => {
                let offset = {
                    let mut rr = self.rr_counters.lock().unwrap_or_else(|e| e.into_inner());
                    let entry = rr.entry(pool_id.to_string()).or_insert(0);
                    let cur = *entry % usable.len();
                    *entry = entry.wrapping_add(1);
                    cur
                };
                usable.rotate_left(offset);
            }
            OAuthPoolStrategy::LeastUsed => {
                usable.sort_by_key(|(r, _)| (r.use_count, r.last_used_at.unwrap_or(0)));
            }
        }

        let header_name = pool.inject.header.clone();
        let header_prefix = pool.inject.prefix.clone();
        let extra_headers = pool.extra_headers.clone();

        Ok(usable
            .into_iter()
            .map(|(row, sec)| ResolvedOAuthToken {
                label: short_conn_label(pool_id, &row.id, &row.token_preview),
                connection_id: row.id,
                pool_id: row.pool_id,
                access_token: sec.access_token,
                token_preview: row.token_preview,
                header_name: header_name.clone(),
                header_prefix: header_prefix.clone(),
                extra_headers: extra_headers.clone(),
            })
            .collect())
    }

    pub fn mark_connection_used(&self, connection_id: &str) {
        let _ = crate::pg::ops_a::ops_a(&self.storage)
            .record_oauth_connection_used(connection_id, now_unix());
    }

    pub async fn force_refresh_connection(
        &self,
        connection_id: &str,
        actor: Option<&str>,
        failed_token: Option<&str>,
    ) -> anyhow::Result<ResolvedOAuthToken> {
        let (row, sec) = self
            .refresh_connection_inner(connection_id, actor, failed_token, true)
            .await?;
        let pool = self
            .get_pool(&row.pool_id)
            .ok_or_else(|| anyhow::anyhow!("Unknown OAuth pool '{}'", row.pool_id))?;
        Ok(ResolvedOAuthToken {
            label: short_conn_label(&row.pool_id, &row.id, &row.token_preview),
            connection_id: row.id,
            pool_id: row.pool_id,
            access_token: sec.access_token,
            token_preview: row.token_preview,
            header_name: pool.inject.header,
            header_prefix: pool.inject.prefix,
            extra_headers: pool.extra_headers,
        })
    }

    pub(in crate::oauth) async fn refresh_connection_inner(
        &self,
        connection_id: &str,
        actor: Option<&str>,
        failed_token: Option<&str>,
        force: bool,
    ) -> anyhow::Result<(OAuthConnectionRow, OAuthConnectionSecret)> {
        let lock = self.connection_lock(connection_id);
        let _guard = lock.lock().await;

        let mut row = crate::pg::ops_a::ops_a(&self.storage)
            .get_oauth_connection_row(connection_id)
            .await?
            .ok_or_else(|| anyhow::anyhow!("OAuth connection '{}' not found", connection_id))?;
        let pool = self
            .get_pool(&row.pool_id)
            .ok_or_else(|| anyhow::anyhow!("Unknown OAuth pool '{}'", row.pool_id))?;
        let eff = resolve_effective_pool(&pool);
        let cipher = self.cipher()?;
        let plain = cipher.decrypt(
            &row.secret_ciphertext,
            &connection_aad(&row.pool_id, &row.id),
        )?;
        let mut secret: OAuthConnectionSecret = serde_json::from_slice(&plain)?;
        let now = now_unix();

        // Single-flight short-circuit: another concurrent caller already rotated the token!
        if let Some(prev) = failed_token {
            if secret.access_token != prev && row.state == OAUTH_STATE_ACTIVE {
                return Ok((row, secret));
            }
        } else if !force
            && row.state == OAUTH_STATE_ACTIVE
            && !should_proactively_refresh(&row, now)
        {
            return Ok((row, secret));
        }

        let res: Result<OAuthTokenEndpointResp, RefreshFailure> = match pool.grant {
            OAuthGrantType::StaticToken => {
                if row.expires_at.is_some_and(|e| e <= now) {
                    Err(RefreshFailure::InvalidGrant(
                        "Static token expired and cannot refresh".to_string(),
                    ))
                } else {
                    if row.expires_at.is_some_and(|e| e - now <= 300) {
                        let _ = crate::pg::ops_a::ops_a(&self.storage)
                            .update_oauth_connection_state(
                                &row.id,
                                OAUTH_STATE_EXPIRING,
                                None,
                                &now_iso(),
                            )
                            .await;
                        self.sync_metrics();
                    }
                    return Ok((row, secret));
                }
            }
            OAuthGrantType::GoogleServiceAccount => {
                let sa_raw = secret
                    .service_account_json
                    .as_deref()
                    .ok_or_else(|| anyhow::anyhow!("Stored service account credentials missing"))?;
                let creds = jwt::parse_service_account_json(sa_raw)?;
                let token_url = eff
                    .token_url
                    .or_else(|| secret.token_url.clone())
                    .or_else(|| creds.token_uri.clone())
                    .unwrap_or_else(|| jwt::DEFAULT_GOOGLE_TOKEN_URI.to_string());
                let scopes = if row.scopes.is_empty() {
                    eff.scopes.clone()
                } else {
                    row.scopes.clone()
                };
                let assertion = jwt::build_service_account_jwt_assertion(
                    &creds,
                    &scopes,
                    Some(&token_url),
                    now,
                )?;
                self.exchange_jwt_assertion(&token_url, &assertion).await
            }
            OAuthGrantType::ClientCredentials => {
                let token_url =
                    secret.token_url.clone().or(eff.token_url).ok_or_else(|| {
                        anyhow::anyhow!("Missing token_url for client_credentials")
                    })?;
                let client_id = resolve_opt_env(secret.client_id.clone().or(eff.client_id))
                    .ok_or_else(|| anyhow::anyhow!("Missing client_id for client_credentials"))?;
                let client_secret =
                    resolve_opt_env(secret.client_secret.clone().or(eff.client_secret));
                let scopes = if row.scopes.is_empty() {
                    eff.scopes.clone()
                } else {
                    row.scopes.clone()
                };
                self.exchange_client_credentials(
                    &token_url,
                    &client_id,
                    client_secret.as_deref(),
                    &scopes,
                    secret.resource.as_deref().or(eff.resource.as_deref()),
                )
                .await
            }
            OAuthGrantType::AuthorizationCode | OAuthGrantType::McpDiscovery => {
                let refresh_tok = match secret.refresh_token.clone() {
                    Some(rt) if !rt.trim().is_empty() => rt,
                    _ => {
                        return self.handle_invalid_grant(
                            &row,
                            "No refresh_token available; reconnect required",
                            actor,
                        );
                    }
                };
                let token_url = secret
                    .token_url
                    .clone()
                    .or(eff.token_url)
                    .ok_or_else(|| anyhow::anyhow!("Missing token_url for refresh"))?;
                let client_id = resolve_opt_env(secret.dcr_client_id.clone().or(eff.client_id));
                let client_secret =
                    resolve_opt_env(secret.dcr_client_secret.clone().or(eff.client_secret));
                self.exchange_refresh_token(
                    &token_url,
                    &refresh_tok,
                    client_id.as_deref(),
                    client_secret.as_deref(),
                    secret.resource.as_deref().or(eff.resource.as_deref()),
                )
                .await
            }
        };

        let ts = now_iso();
        match res {
            Ok(tok) => {
                let Some(access) = tok.access_token.filter(|s| !s.trim().is_empty()) else {
                    self.metrics.record_oauth_refresh(&row.pool_id, "error");
                    let msg = "Token endpoint succeeded without access_token".to_string();
                    let _ = crate::pg::ops_a::ops_a(&self.storage)
                        .update_oauth_connection_state(&row.id, OAUTH_STATE_ERROR, Some(&msg), &ts)
                        .await;
                    self.sync_metrics();
                    self.emit_refresh_alert(&row, crate::alerts::AlertStatus::Firing, msg.clone());
                    anyhow::bail!(msg);
                };
                secret.access_token = access;
                if let Some(rt) = tok.refresh_token.filter(|s| !s.trim().is_empty()) {
                    secret.refresh_token = Some(rt);
                }
                if let Some(tt) = tok.token_type {
                    secret.token_type = Some(tt);
                }
                if let Some(id_tok) = tok.id_token {
                    secret.id_token = Some(id_tok);
                }

                row.token_preview = mask_token_preview(&secret.access_token);
                row.secret_ciphertext = cipher.encrypt(
                    &serde_json::to_vec(&secret)?,
                    &connection_aad(&row.pool_id, &row.id),
                )?;
                row.issued_at = Some(now);
                row.expires_at = tok.expires_in.map(|ttl| now + ttl);
                row.last_refreshed_at = Some(now);
                row.state = OAUTH_STATE_ACTIVE.to_string();
                row.last_error = None;
                row.updated_at = ts.clone();
                if let Some(ref sc) = tok.scope {
                    row.scopes = parse_scope_response(Some(sc), &row.scopes);
                }

                crate::pg::ops_a::ops_a(&self.storage)
                    .upsert_oauth_connection(&row)
                    .await?;
                self.metrics.record_oauth_refresh(&row.pool_id, "ok");
                self.sync_metrics();
                self.live_logs.emit(LiveLogEvent::OAuthRefreshed {
                    timestamp: ts.clone(),
                    pool: row.pool_id.clone(),
                    connection_id: row.id.clone(),
                    expires_in: tok.expires_in,
                });
                let _ = crate::pg::ops_a::ops_a(&self.storage)
                    .insert_oauth_audit(
                        &ts,
                        actor.unwrap_or("scheduler"),
                        "refresh",
                        &row.pool_id,
                        Some(&row.id),
                        None,
                    )
                    .await;
                self.emit_refresh_alert(
                    &row,
                    crate::alerts::AlertStatus::Resolved,
                    format!(
                        "OAuth connection '{}' refreshed successfully",
                        row.label.as_deref().unwrap_or(&row.id)
                    ),
                );
                Ok((row, secret))
            }
            Err(RefreshFailure::InvalidGrant(reason)) => {
                self.handle_invalid_grant(&row, &reason, actor)
            }
            Err(RefreshFailure::Transient(err)) => {
                let still_valid = row.expires_at.is_none_or(|e| e > now);
                let next_state = if still_valid {
                    OAUTH_STATE_EXPIRING
                } else {
                    OAUTH_STATE_ERROR
                };
                let _ = crate::pg::ops_a::ops_a(&self.storage)
                    .update_oauth_connection_state(&row.id, next_state, Some(&err), &ts)
                    .await;
                self.metrics.record_oauth_refresh(&row.pool_id, "error");
                self.sync_metrics();
                self.live_logs.emit(LiveLogEvent::OAuthRefreshFailed {
                    timestamp: ts.clone(),
                    pool: row.pool_id.clone(),
                    connection_id: row.id.clone(),
                    error: err.clone(),
                });
                self.emit_refresh_alert(
                    &row,
                    crate::alerts::AlertStatus::Firing,
                    format!(
                        "OAuth transient refresh error on pool '{}': {}",
                        row.pool_id, err
                    ),
                );
                let _ = crate::pg::ops_a::ops_a(&self.storage)
                    .insert_oauth_audit(
                        &ts,
                        actor.unwrap_or("scheduler"),
                        "refresh_failed",
                        &row.pool_id,
                        Some(&row.id),
                        Some(&err),
                    )
                    .await;
                anyhow::bail!("OAuth refresh failed for {}: {}", row.id, err)
            }
        }
    }

    pub(in crate::oauth) fn handle_invalid_grant(
        &self,
        row: &OAuthConnectionRow,
        reason: &str,
        actor: Option<&str>,
    ) -> anyhow::Result<(OAuthConnectionRow, OAuthConnectionSecret)> {
        let ts = now_iso();
        let _ = crate::pg::ops_a::block(
            crate::pg::ops_a::ops_a(&self.storage).update_oauth_connection_state(
                &row.id,
                OAUTH_STATE_NEEDS_REAUTH,
                Some(reason),
                &ts,
            ),
        );
        self.metrics
            .record_oauth_refresh(&row.pool_id, "invalid_grant");
        self.sync_metrics();
        self.live_logs.emit(LiveLogEvent::OAuthNeedsReauth {
            timestamp: ts.clone(),
            pool: row.pool_id.clone(),
            connection_id: row.id.clone(),
            reason: reason.to_string(),
        });
        self.emit_refresh_alert(
            row,
            crate::alerts::AlertStatus::Firing,
            format!(
                "OAuth connection in pool '{}' requires re-auth: {}",
                row.pool_id, reason
            ),
        );
        let _ = crate::pg::ops_a::block(crate::pg::ops_a::ops_a(&self.storage).insert_oauth_audit(
            &ts,
            actor.unwrap_or("scheduler"),
            "needs_reauth",
            &row.pool_id,
            Some(&row.id),
            Some(reason),
        ));
        anyhow::bail!(
            "OAuth connection {} requires re-authorization: {}",
            row.id,
            reason
        )
    }

    pub fn set_connection_enabled(
        &self,
        connection_id: &str,
        enabled: bool,
        actor: &str,
    ) -> anyhow::Result<bool> {
        let row = crate::pg::ops_a::block(
            crate::pg::ops_a::ops_a(&self.storage).get_oauth_connection_row(connection_id),
        )?;
        let ts = now_iso();
        let updated = crate::pg::ops_a::block(
            crate::pg::ops_a::ops_a(&self.storage).set_oauth_connection_enabled(
                connection_id,
                enabled,
                &ts,
            ),
        )?;
        if updated {
            if let Some(r) = row {
                let _ = crate::pg::ops_a::block(
                    crate::pg::ops_a::ops_a(&self.storage).insert_oauth_audit(
                        &ts,
                        actor,
                        if enabled { "enable" } else { "disable" },
                        &r.pool_id,
                        Some(connection_id),
                        None,
                    ),
                );
            }
            self.sync_metrics();
        }
        Ok(updated)
    }

    pub async fn delete_connection(
        &self,
        connection_id: &str,
        actor: &str,
    ) -> anyhow::Result<bool> {
        let row = crate::pg::ops_a::ops_a(&self.storage)
            .get_oauth_connection_row(connection_id)
            .await?;
        let ts = now_iso();
        if let Some(ref r) = row {
            // Best-effort RFC 7009 revoke if revoke_url is configured and cipher is available
            if let Some(pool) = self.get_pool(&r.pool_id) {
                let eff = resolve_effective_pool(&pool);
                if let Ok(cipher) = self.cipher() {
                    if let Ok(plain) =
                        cipher.decrypt(&r.secret_ciphertext, &connection_aad(&r.pool_id, &r.id))
                    {
                        if let Ok(sec) = serde_json::from_slice::<OAuthConnectionSecret>(&plain) {
                            let revoke_url = sec.revoke_url.or(eff.revoke_url);
                            if let Some(url) = revoke_url {
                                let token_to_revoke = sec.refresh_token.unwrap_or(sec.access_token);
                                let client_id =
                                    resolve_opt_env(sec.dcr_client_id.or(eff.client_id));
                                let client_secret =
                                    resolve_opt_env(sec.dcr_client_secret.or(eff.client_secret));
                                let mut params = vec![("token".to_string(), token_to_revoke)];
                                if let Some(cid) = client_id {
                                    params.push(("client_id".to_string(), cid));
                                }
                                if let Some(cs) = client_secret {
                                    params.push(("client_secret".to_string(), cs));
                                }
                                let _ = self.client.post(&url).form(&params).send().await;
                            }
                        }
                    }
                }
            }
        }
        let deleted = crate::pg::ops_a::ops_a(&self.storage)
            .delete_oauth_connection(connection_id)
            .await?;
        if deleted {
            if let Some(r) = row {
                let _ = crate::pg::ops_a::ops_a(&self.storage)
                    .insert_oauth_audit(&ts, actor, "revoke", &r.pool_id, Some(connection_id), None)
                    .await;
            }
            self.sync_metrics();
        }
        Ok(deleted)
    }
}
