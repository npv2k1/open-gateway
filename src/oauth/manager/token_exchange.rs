use crate::oauth::*;

impl OAuthManager {
    pub fn start_background_refresh(self: &Arc<Self>) {
        if self.scheduler_started.swap(true, Ordering::SeqCst) {
            return;
        }
        let mgr = self.clone();
        tokio::spawn(async move {
            info!("OAuth background token refresh scheduler started");
            loop {
                let interval_secs = mgr
                    .runtime
                    .read()
                    .map(|r| r.global.refresh_interval_seconds.max(5))
                    .unwrap_or(30);
                tokio::time::sleep(Duration::from_secs(interval_secs)).await;
                if !crate::pg::ops_b::is_leader() {
                    continue;
                }
                if let Err(e) = mgr.run_refresh_tick().await {
                    debug!("OAuth refresh tick error: {}", e);
                }
            }
        });
    }

    pub async fn run_refresh_tick(&self) -> anyhow::Result<()> {
        let rows = crate::pg::ops_a::ops_a(&self.storage)
            .list_oauth_connection_rows(None)
            .await?;
        let now = now_unix();
        for row in rows {
            if !row.enabled {
                continue;
            }
            if !matches!(
                row.state.as_str(),
                OAUTH_STATE_ACTIVE | OAUTH_STATE_EXPIRING
            ) {
                continue;
            }
            if should_proactively_refresh(&row, now) {
                let _ = self
                    .refresh_connection_inner(&row.id, None, None, false)
                    .await;
            }
        }
        Ok(())
    }

    pub(in crate::oauth) async fn exchange_client_credentials(
        &self,
        token_url: &str,
        client_id: &str,
        client_secret: Option<&str>,
        scopes: &[String],
        resource: Option<&str>,
    ) -> Result<OAuthTokenEndpointResp, RefreshFailure> {
        let mut form = vec![
            ("grant_type".to_string(), "client_credentials".to_string()),
            ("client_id".to_string(), client_id.to_string()),
        ];
        if let Some(sec) = client_secret {
            form.push(("client_secret".to_string(), sec.to_string()));
        }
        if !scopes.is_empty() {
            form.push(("scope".to_string(), scopes.join(" ")));
        }
        if let Some(res) = resource {
            form.push(("resource".to_string(), res.to_string()));
        }
        self.post_token_form(token_url, &form).await
    }

    pub(in crate::oauth) async fn exchange_jwt_assertion(
        &self,
        token_url: &str,
        assertion: &str,
    ) -> Result<OAuthTokenEndpointResp, RefreshFailure> {
        let form = vec![
            (
                "grant_type".to_string(),
                jwt::GOOGLE_JWT_GRANT_TYPE.to_string(),
            ),
            ("assertion".to_string(), assertion.to_string()),
        ];
        self.post_token_form(token_url, &form).await
    }

    pub(in crate::oauth) async fn exchange_refresh_token(
        &self,
        token_url: &str,
        refresh_token: &str,
        client_id: Option<&str>,
        client_secret: Option<&str>,
        resource: Option<&str>,
    ) -> Result<OAuthTokenEndpointResp, RefreshFailure> {
        let mut form = vec![
            ("grant_type".to_string(), "refresh_token".to_string()),
            ("refresh_token".to_string(), refresh_token.to_string()),
        ];
        if let Some(cid) = client_id {
            form.push(("client_id".to_string(), cid.to_string()));
        }
        if let Some(cs) = client_secret {
            form.push(("client_secret".to_string(), cs.to_string()));
        }
        if let Some(res) = resource {
            form.push(("resource".to_string(), res.to_string()));
        }
        self.post_token_form(token_url, &form).await
    }

    pub(in crate::oauth) async fn post_token_form(
        &self,
        token_url: &str,
        form: &[(String, String)],
    ) -> Result<OAuthTokenEndpointResp, RefreshFailure> {
        let resp = self
            .client
            .post(token_url)
            .header("Accept", "application/json")
            .form(form)
            .send()
            .await
            .map_err(|e| RefreshFailure::Transient(e.without_url().to_string()))?;

        let status = resp.status();
        let body_text = resp
            .text()
            .await
            .map_err(|e| RefreshFailure::Transient(e.to_string()))?;

        if let Ok(parsed) = serde_json::from_str::<OAuthTokenEndpointResp>(&body_text) {
            if let Some(ref err_code) = parsed.error {
                let desc = parsed
                    .error_description
                    .as_deref()
                    .unwrap_or(err_code.as_str());
                let msg = format!("{}: {}", err_code, desc);
                if matches!(
                    err_code.as_str(),
                    "invalid_grant" | "unauthorized_client" | "invalid_client"
                ) {
                    return Err(RefreshFailure::InvalidGrant(msg));
                }
                return Err(RefreshFailure::Transient(msg));
            }
            if status.is_success() {
                return Ok(parsed);
            }
        }

        let preview: String = body_text.chars().take(180).collect();
        if status.as_u16() == 400 && body_text.contains("invalid_grant") {
            return Err(RefreshFailure::InvalidGrant(format!(
                "HTTP {}: invalid_grant",
                status.as_u16()
            )));
        }
        if matches!(status.as_u16(), 401 | 403) {
            return Err(RefreshFailure::InvalidGrant(format!(
                "HTTP {}: {}",
                status.as_u16(),
                preview
            )));
        }
        Err(RefreshFailure::Transient(format!(
            "Token endpoint returned HTTP {}: {}",
            status.as_u16(),
            preview
        )))
    }
}
