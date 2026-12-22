use crate::auth::{AuthEntry, AuthStore, now_unix_secs};
use crate::error::CoreError;
use serde::Deserialize;
use serde_json::Value;
use std::future::Future;
use std::time::Duration;

pub(crate) const REFRESH_SAFETY_MARGIN_SECS: u64 = 60;

#[derive(Debug, Deserialize)]
pub(crate) struct DevicePollResponse {
    #[serde(default)]
    pub access_token: Option<String>,
    #[serde(default)]
    pub refresh_token: Option<String>,
    #[serde(default)]
    pub expires_in: Option<u64>,
    #[serde(default)]
    pub error: Option<String>,
    #[serde(default)]
    pub error_description: Option<String>,
    #[serde(default)]
    pub interval: Option<u64>,
}

pub(crate) enum DevicePollBody<'a> {
    Form(&'a [(&'a str, &'a str)]),
    Json(Value),
}

pub(crate) fn env_url(var: &str, default: &str) -> String {
    std::env::var(var)
        .ok()
        .filter(|s| !s.trim().is_empty())
        .map(|s| s.trim_end_matches('/').to_string())
        .unwrap_or_else(|| default.to_string())
}

pub(crate) fn oauth_http_client() -> Result<reqwest::Client, CoreError> {
    reqwest::Client::builder()
        .timeout(Duration::from_secs(30))
        .build()
        .map_err(|e| CoreError::Network(format!("failed to initialize HTTP client: {e}")))
}

pub(crate) async fn poll_device_token(
    client: &reqwest::Client,
    provider: &str,
    token_url: &str,
    body: DevicePollBody<'_>,
    user_agent: Option<&str>,
    expires_in_secs: u64,
    interval_secs: u64,
) -> Result<DevicePollResponse, CoreError> {
    let deadline = now_unix_secs() + expires_in_secs.max(1);
    let poll_override_ms = std::env::var("MU_OAUTH_POLL_MS")
        .ok()
        .and_then(|v| v.parse::<u64>().ok());
    let mut interval_ms = poll_override_ms.unwrap_or(interval_secs.max(1) * 1000);

    loop {
        if now_unix_secs() > deadline {
            return Err(CoreError::Auth(format!(
                "{provider} device authorization expired before completion"
            )));
        }

        tokio::time::sleep(Duration::from_millis(interval_ms)).await;

        let mut req = client.post(token_url).header("Accept", "application/json");
        if let Some(ua) = user_agent {
            req = req.header("User-Agent", ua);
        }
        req = match &body {
            DevicePollBody::Form(pairs) => req.form(pairs),
            DevicePollBody::Json(val) => req.json(val),
        };

        let resp = req
            .send()
            .await
            .map_err(|e| CoreError::Network(format!("{provider} token poll failed: {e}")))?;

        let status = resp.status();
        let parsed: DevicePollResponse = resp
            .json()
            .await
            .map_err(|e| CoreError::Auth(format!("invalid {provider} poll response: {e}")))?;

        if status.is_success() && parsed.access_token.as_deref().is_some_and(|t| !t.is_empty()) {
            return Ok(parsed);
        }

        match parsed.error.as_deref() {
            Some("authorization_pending") => continue,
            Some("slow_down") => {
                if poll_override_ms.is_none() {
                    if let Some(secs) = parsed.interval.filter(|&s| s > 0) {
                        interval_ms = secs * 1000;
                    } else {
                        interval_ms += 5000;
                    }
                }
                continue;
            }
            Some("access_denied") | Some("authorization_denied") => {
                return Err(CoreError::Auth(format!(
                    "{provider} device authorization was denied"
                )));
            }
            Some("expired_token") => {
                return Err(CoreError::Auth(format!(
                    "{provider} device authorization expired; run `mu auth login {provider}` again"
                )));
            }
            Some(err) => {
                let desc = parsed
                    .error_description
                    .filter(|s| !s.trim().is_empty())
                    .map(|s| format!(": {s}"))
                    .unwrap_or_default();
                return Err(CoreError::Auth(format!(
                    "{provider} login failed ({err}){desc}"
                )));
            }
            None => {
                return Err(CoreError::Auth(format!(
                    "{provider} token poll failed with HTTP {}",
                    status.as_u16()
                )));
            }
        }
    }
}

pub(crate) struct RefreshedOauth {
    pub access_token: String,
    pub refresh_token: String,
    pub expires_at: u64,
    pub account_id: Option<String>,
}

/// Double-checked locked lookup and refresh for any `AuthEntry::Oauth` provider.
pub(crate) async fn get_or_refresh_oauth<F, Fut>(
    provider: &str,
    refresh_fn: F,
) -> Result<(String, Option<String>), CoreError>
where
    F: FnOnce(String, Option<String>) -> Fut,
    Fut: Future<Output = Result<RefreshedOauth, CoreError>>,
{
    let store = AuthStore::load()?;
    let now = now_unix_secs();

    if let Some(AuthEntry::Oauth {
        access_token,
        expires_at,
        account_id,
        ..
    }) = store.providers.get(provider)
        && now + REFRESH_SAFETY_MARGIN_SECS < *expires_at
    {
        return Ok((access_token.clone(), account_id.clone()));
    }

    let guard = AuthStore::acquire_lock()?;
    let mut store = AuthStore::load()?;
    let now = now_unix_secs();

    let (refresh_token, prev_account_id) = match store.providers.get(provider) {
        Some(AuthEntry::Oauth {
            access_token,
            expires_at,
            account_id,
            ..
        }) if now + REFRESH_SAFETY_MARGIN_SECS < *expires_at => {
            return Ok((access_token.clone(), account_id.clone()));
        }
        Some(AuthEntry::Oauth {
            refresh_token,
            account_id,
            ..
        }) => (refresh_token.clone(), account_id.clone()),
        _ => {
            return Err(CoreError::Auth(format!(
                "not signed in to {provider} (run `mu auth login {provider}`)"
            )));
        }
    };

    let refreshed = refresh_fn(refresh_token, prev_account_id).await?;
    let out = (refreshed.access_token.clone(), refreshed.account_id.clone());
    store.providers.insert(
        provider.to_string(),
        AuthEntry::Oauth {
            access_token: refreshed.access_token,
            refresh_token: refreshed.refresh_token,
            expires_at: refreshed.expires_at,
            account_id: refreshed.account_id,
        },
    );
    store.save_locked(&guard)?;
    Ok(out)
}
