use crate::llm::*;

impl LlmRouter {
    /// Authenticate an incoming LLM request and enforce Virtual Key budget + RPM/TPM limits
    pub fn authenticate(
        &self,
        headers: &HeaderMap,
        master: &MasterAccessTokenConfig,
    ) -> Result<AuthenticatedClient, (StatusCode, &'static str, String)> {
        let client = self.authenticate_identity(headers, master)?;
        self.enforce_client_limits(&client)?;
        Ok(client)
    }

    pub(in crate::llm) fn authenticate_identity(
        &self,
        headers: &HeaderMap,
        master: &MasterAccessTokenConfig,
    ) -> Result<AuthenticatedClient, (StatusCode, &'static str, String)> {
        let auth_header = headers
            .get("authorization")
            .and_then(|v| v.to_str().ok())
            .map(str::trim)
            .unwrap_or("");
        let x_api_key = headers
            .get("x-api-key")
            .and_then(|v| v.to_str().ok())
            .map(str::trim)
            .unwrap_or("");

        let raw_token = if let Some(stripped) = auth_header
            .strip_prefix("Bearer ")
            .or_else(|| auth_header.strip_prefix("bearer "))
        {
            stripped.trim()
        } else if !auth_header.is_empty() {
            auth_header
        } else {
            x_api_key
        };

        // 1. Check Virtual API Key in SQLite
        if !raw_token.is_empty() {
            // TODO(pg-sync): authenticate_identity is synchronous.
            if let Ok(Some(vk)) = crate::pg::ops_a::block(
                crate::pg::ops_a::ops_a(&self.storage).get_virtual_key_by_raw(raw_token),
            ) {
                usable_virtual_key(&vk)?;
                crate::request_trace::identify(&self.gateway_id, None, Some(&vk.id));
                crate::request_trace::authenticated_body(raw_token, vk.capture != "never");
                return Ok(AuthenticatedClient::VirtualKey(Box::new(vk)));
            }
        }

        // 2. Reject unrecognised `sk-og-...` tokens immediately
        if raw_token.starts_with("sk-og-") {
            return Err((
                StatusCode::UNAUTHORIZED,
                "authentication_error",
                "Invalid virtual API key".to_string(),
            ));
        }

        // 3. Check Master Access Token if enabled
        if master.enabled || self.shop.is_some() {
            let header_val = headers
                .get(&master.header_name)
                .and_then(|v| v.to_str().ok())
                .unwrap_or("");
            let valid = master.validate_token(header_val)
                || (!raw_token.is_empty()
                    && (master.validate_token(raw_token)
                        || master.validate_token(&format!("Bearer {}", raw_token))));
            if master.enabled && valid {
                let credential = if !header_val.is_empty() && master.validate_token(header_val) {
                    header_val
                        .strip_prefix("Bearer ")
                        .or_else(|| header_val.strip_prefix("bearer "))
                        .unwrap_or(header_val)
                        .trim()
                } else {
                    raw_token
                };
                crate::request_trace::authenticated_body(credential, true);
                return Ok(AuthenticatedClient::Master);
            }
            return Err((
                StatusCode::UNAUTHORIZED,
                "authentication_error",
                "Invalid or missing API key / access token".to_string(),
            ));
        }

        Ok(AuthenticatedClient::Anonymous)
    }

    /// Authenticate an MCP request that carries an OAuth access token issued by
    /// the MCP authorization server. `subject` is what the owner approved on
    /// the consent page: `master` or `vk:<virtual key id>`.
    pub fn authenticate_oauth_subject(
        &self,
        subject: &str,
        credential: &str,
        master: &MasterAccessTokenConfig,
    ) -> Result<AuthenticatedClient, (StatusCode, &'static str, String)> {
        let denied = |msg: &str| {
            (
                StatusCode::UNAUTHORIZED,
                "authentication_error",
                msg.to_string(),
            )
        };
        let client = if subject == "master" {
            if !master.enabled {
                return Err(denied("Master access is not enabled"));
            }
            crate::request_trace::authenticated_body(credential, true);
            AuthenticatedClient::Master
        } else if let Some(id) = subject.strip_prefix("vk:") {
            // TODO(pg-sync): authenticate_oauth_subject is synchronous.
            let vk =
                crate::pg::ops_a::block(crate::pg::ops_a::ops_a(&self.storage).get_virtual_key(id))
                    .ok()
                    .flatten()
                    .ok_or_else(|| denied("The virtual API key of this grant no longer exists"))?;
            usable_virtual_key(&vk)?;
            crate::request_trace::identify(&self.gateway_id, None, Some(&vk.id));
            crate::request_trace::authenticated_body(credential, vk.capture != "never");
            AuthenticatedClient::VirtualKey(Box::new(vk))
        } else {
            return Err(denied("Invalid OAuth grant"));
        };
        self.enforce_client_limits(&client)?;
        Ok(client)
    }

    pub(crate) fn enforce_client_limits(
        &self,
        client: &AuthenticatedClient,
    ) -> Result<(), (StatusCode, &'static str, String)> {
        if let Some(vk) = client.virtual_key() {
            if let Some(budget) = vk.max_budget_usd {
                if vk.spend_usd >= budget {
                    return Err((
                        StatusCode::TOO_MANY_REQUESTS,
                        "rate_limit_error",
                        format!(
                            "Virtual API key budget exceeded (${:.4} / ${:.4})",
                            vk.spend_usd, budget
                        ),
                    ));
                }
            }
            self.check_and_record_rpm_tpm(vk)?;
        }
        Ok(())
    }

    pub(in crate::llm) fn check_and_record_rpm_tpm(
        &self,
        vk: &VirtualKeyRecord,
    ) -> Result<(), (StatusCode, &'static str, String)> {
        if vk.rpm_limit.is_none() && vk.tpm_limit.is_none() {
            return Ok(());
        }
        let now = Instant::now();
        let cutoff = now - Duration::from_secs(60);
        let mut guard = self.rate_limiter.lock().map_err(|_| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                "internal_error",
                "Rate limiter lock poisoned".to_string(),
            )
        })?;
        let entries = guard.entry(vk.id.clone()).or_default();
        while entries.front().map(|(t, _)| *t < cutoff).unwrap_or(false) {
            entries.pop_front();
        }
        if let Some(rpm) = vk.rpm_limit {
            if entries.len() >= rpm as usize {
                return Err((
                    StatusCode::TOO_MANY_REQUESTS,
                    "rate_limit_error",
                    format!("RPM limit ({}) exceeded for key '{}'", rpm, vk.name),
                ));
            }
        }
        if let Some(tpm) = vk.tpm_limit {
            let current_tokens: u64 = entries.iter().map(|(_, toks)| *toks).sum();
            if current_tokens >= tpm {
                return Err((
                    StatusCode::TOO_MANY_REQUESTS,
                    "rate_limit_error",
                    format!("TPM limit ({}) exceeded for key '{}'", tpm, vk.name),
                ));
            }
        }
        entries.push_back((now, 0));
        Ok(())
    }

    pub(crate) fn check_model_acl(
        &self,
        client: &AuthenticatedClient,
        requested_model: &str,
        resolved_model_id: &str,
    ) -> Result<(), (StatusCode, &'static str, String)> {
        if let Some(vk) = client.virtual_key() {
            if !vk.allowed_models.is_empty()
                && !vk
                    .allowed_models
                    .iter()
                    .any(|m| m == "*" || m == requested_model || m == resolved_model_id)
            {
                return Err((
                    StatusCode::FORBIDDEN,
                    "permission_error",
                    format!(
                        "Virtual key '{}' is not permitted to access model '{}'",
                        vk.name, requested_model
                    ),
                ));
            }
        }
        Ok(())
    }

    pub fn check_gateway_acl(
        &self,
        client: &AuthenticatedClient,
    ) -> Result<(), (StatusCode, &'static str, String)> {
        if let Some(vk) = client.virtual_key() {
            if !vk.allowed_gateways.is_empty()
                && !vk
                    .allowed_gateways
                    .iter()
                    .any(|g| g == "*" || g == &self.gateway_id)
            {
                return Err((
                    StatusCode::FORBIDDEN,
                    "permission_error",
                    format!(
                        "Virtual key '{}' is not permitted to access gateway '{}'",
                        vk.name, self.gateway_id
                    ),
                ));
            }
        }
        Ok(())
    }
}

fn usable_virtual_key(vk: &VirtualKeyRecord) -> Result<(), (StatusCode, &'static str, String)> {
    if !vk.enabled {
        return Err((
            StatusCode::UNAUTHORIZED,
            "authentication_error",
            "Virtual API key is disabled".to_string(),
        ));
    }
    if let Some(ref exp) = vk.expires_at {
        if let Ok(dt) = chrono::DateTime::parse_from_rfc3339(exp) {
            if dt < chrono::Utc::now() {
                return Err((
                    StatusCode::UNAUTHORIZED,
                    "authentication_error",
                    "Virtual API key has expired".to_string(),
                ));
            }
        }
    }
    Ok(())
}
