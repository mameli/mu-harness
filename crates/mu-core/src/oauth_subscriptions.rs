use crate::auth::{AuthEntry, AuthStore, now_unix_secs};
use crate::error::CoreError;
use crate::provider::{EndpointConfig, ReasoningDialect, WireKind};
use serde::Deserialize;
use std::future::Future;
use std::time::Duration;

const XAI_CLIENT_ID: &str = "b1a00492-073a-47ea-816f-4c329264a828";
const XAI_SCOPE: &str = "openid profile email offline_access grok-cli:access api:access";
const DEFAULT_XAI_AUTH_BASE: &str = "https://auth.x.ai";
const DEFAULT_XAI_API_BASE: &str = "https://api.x.ai/v1";

const META_CLIENT_ID: &str = "1031625952748946";
const DEFAULT_META_AUTH_BASE: &str = "https://auth.meta.com";
const DEFAULT_META_API_HOST: &str = "https://api.meta.ai";
const META_API_KEY_LIFETIME_SECS: u64 = 24 * 60 * 60;

const KIMI_CLIENT_ID: &str = "17e5f671-d194-4dfb-9706-5516cb48c098";
const DEFAULT_KIMI_AUTH_BASE: &str = "https://auth.kimi.com";
const DEFAULT_KIMI_API_BASE: &str = "https://api.kimi.com/coding";

const REFRESH_SAFETY_MARGIN_SECS: u64 = 60;
const DEFAULT_EXPIRES_IN_SECS: u64 = 3600;
const DEFAULT_POLL_INTERVAL_SECS: u64 = 5;
const DEFAULT_DEVICE_EXPIRES_IN_SECS: u64 = 15 * 60;

#[derive(Debug, Deserialize)]
struct DeviceCodeResponse {
    device_code: String,
    user_code: String,
    verification_uri: String,
    #[serde(default)]
    verification_uri_complete: Option<String>,
    #[serde(default = "default_expires_in")]
    expires_in: u64,
    #[serde(default = "default_interval")]
    interval: u64,
}

fn default_expires_in() -> u64 {
    DEFAULT_DEVICE_EXPIRES_IN_SECS
}

fn default_interval() -> u64 {
    DEFAULT_POLL_INTERVAL_SECS
}

#[derive(Debug, Deserialize)]
struct OAuthTokenResponse {
    #[serde(default)]
    access_token: Option<String>,
    #[serde(default)]
    refresh_token: Option<String>,
    #[serde(default)]
    expires_in: Option<u64>,
    #[serde(default)]
    error: Option<String>,
    #[serde(default)]
    error_description: Option<String>,
    #[serde(default)]
    interval: Option<u64>,
}

#[derive(Debug, Deserialize)]
struct MetaMintResponse {
    #[serde(default)]
    api_key: Option<String>,
    #[serde(default)]
    action_url: Option<String>,
    #[serde(default)]
    error: Option<String>,
    #[serde(default)]
    error_description: Option<String>,
    #[serde(default)]
    detail: Option<String>,
    #[serde(default)]
    message: Option<String>,
}

fn env_url(var: &str, default: &str) -> String {
    std::env::var(var)
        .ok()
        .filter(|s| !s.trim().is_empty())
        .map(|s| s.trim_end_matches('/').to_string())
        .unwrap_or_else(|| default.to_string())
}

pub fn xai_api_base() -> String {
    env_url("MU_XAI_BASE_URL", DEFAULT_XAI_API_BASE)
}

fn xai_auth_base() -> String {
    env_url("MU_XAI_AUTH_URL", DEFAULT_XAI_AUTH_BASE)
}

pub fn meta_api_host() -> String {
    let raw = env_url("MU_META_BASE_URL", DEFAULT_META_API_HOST);
    raw.strip_suffix("/v1")
        .unwrap_or(&raw)
        .trim_end_matches('/')
        .to_string()
}

pub fn meta_api_base() -> String {
    format!("{}/v1", meta_api_host())
}

fn meta_auth_base() -> String {
    env_url("MU_META_AUTH_URL", DEFAULT_META_AUTH_BASE)
}

pub fn kimi_oauth_api_base() -> String {
    let raw = env_url("MU_KIMI_BASE_URL", DEFAULT_KIMI_API_BASE);
    if raw.ends_with("/v1") {
        raw
    } else {
        format!("{raw}/v1")
    }
}

fn kimi_auth_base() -> String {
    env_url("MU_KIMI_AUTH_URL", DEFAULT_KIMI_AUTH_BASE)
}

fn http_client() -> Result<reqwest::Client, CoreError> {
    reqwest::Client::builder()
        .timeout(Duration::from_secs(30))
        .build()
        .map_err(|e| CoreError::Network(format!("failed to initialize HTTP client: {e}")))
}

fn validate_verification_uri(raw: &str, provider: &str) -> Result<String, CoreError> {
    let trimmed = raw.trim();
    if trimmed.starts_with("https://")
        || trimmed.starts_with("http://127.0.0.1")
        || trimmed.starts_with("http://localhost")
    {
        Ok(trimmed.to_string())
    } else {
        Err(CoreError::Auth(format!(
            "untrusted verification URI in {provider} OAuth response"
        )))
    }
}

async fn start_device_flow(
    client: &reqwest::Client,
    provider: &str,
    url: &str,
    form: &[(&str, &str)],
) -> Result<DeviceCodeResponse, CoreError> {
    let resp = client
        .post(url)
        .header("Accept", "application/json")
        .form(form)
        .send()
        .await
        .map_err(|e| CoreError::Network(format!("{provider} device code request failed: {e}")))?;

    if !resp.status().is_success() {
        let code = resp.status().as_u16();
        let body = resp.text().await.unwrap_or_default();
        let detail = if body.trim().is_empty() {
            String::new()
        } else {
            format!(": {}", body.trim())
        };
        return Err(CoreError::Auth(format!(
            "{provider} device authorization failed (HTTP {code}){detail}"
        )));
    }

    resp.json::<DeviceCodeResponse>()
        .await
        .map_err(|e| CoreError::Auth(format!("invalid {provider} device code response: {e}")))
}

async fn poll_device_token(
    client: &reqwest::Client,
    provider: &str,
    token_url: &str,
    client_id: &str,
    device: &DeviceCodeResponse,
) -> Result<OAuthTokenResponse, CoreError> {
    let deadline = now_unix_secs() + device.expires_in.max(1);
    let poll_override_ms = std::env::var("MU_OAUTH_POLL_MS")
        .ok()
        .and_then(|v| v.parse::<u64>().ok());
    let mut interval_ms = poll_override_ms.unwrap_or(device.interval.max(1) * 1000);

    loop {
        if now_unix_secs() > deadline {
            return Err(CoreError::Auth(format!(
                "{provider} device authorization expired before completion"
            )));
        }

        tokio::time::sleep(Duration::from_millis(interval_ms)).await;

        let resp = client
            .post(token_url)
            .header("Accept", "application/json")
            .form(&[
                ("grant_type", "urn:ietf:params:oauth:grant-type:device_code"),
                ("client_id", client_id),
                ("device_code", device.device_code.as_str()),
            ])
            .send()
            .await
            .map_err(|e| CoreError::Network(format!("{provider} token poll failed: {e}")))?;

        let status = resp.status();
        let parsed: OAuthTokenResponse = resp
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

async fn refresh_form_token(
    client: &reqwest::Client,
    provider: &str,
    token_url: &str,
    client_id: &str,
    previous_refresh: &str,
) -> Result<(String, String, u64), CoreError> {
    let resp = client
        .post(token_url)
        .header("Accept", "application/json")
        .form(&[
            ("grant_type", "refresh_token"),
            ("client_id", client_id),
            ("refresh_token", previous_refresh),
        ])
        .send()
        .await
        .map_err(|e| CoreError::Network(format!("{provider} token refresh failed: {e}")))?;

    let status = resp.status();
    if !status.is_success() {
        let body = resp.text().await.unwrap_or_default();
        let detail = if body.trim().is_empty() {
            String::new()
        } else {
            format!(": {}", body.trim())
        };
        return Err(CoreError::Auth(format!(
            "{provider} token refresh failed (HTTP {}){detail}; run `mu auth login {provider}`",
            status.as_u16()
        )));
    }

    let parsed: OAuthTokenResponse = resp
        .json()
        .await
        .map_err(|e| CoreError::Auth(format!("invalid {provider} refresh response: {e}")))?;
    let access = parsed
        .access_token
        .filter(|s| !s.is_empty())
        .ok_or_else(|| CoreError::Auth(format!("{provider} refresh response missing access_token")))?;
    let refresh = parsed
        .refresh_token
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| previous_refresh.to_string());
    let expires_at =
        now_unix_secs() + parsed.expires_in.filter(|&s| s > 0).unwrap_or(DEFAULT_EXPIRES_IN_SECS);
    Ok((access, refresh, expires_at))
}

/// Double-checked locked lookup and refresh for any `AuthEntry::Oauth` provider.
async fn get_or_refresh_oauth_token<F, Fut>(
    provider: &str,
    refresh_fn: F,
) -> Result<String, CoreError>
where
    F: FnOnce(String) -> Fut,
    Fut: Future<Output = Result<(String, String, u64), CoreError>>,
{
    let store = AuthStore::load()?;
    let now = now_unix_secs();

    if let Some(AuthEntry::Oauth {
        access_token,
        expires_at,
        ..
    }) = store.providers.get(provider)
        && now + REFRESH_SAFETY_MARGIN_SECS < *expires_at
    {
        return Ok(access_token.clone());
    }

    let guard = AuthStore::acquire_lock()?;
    let mut store = AuthStore::load()?;
    let now = now_unix_secs();

    let refresh_token = match store.providers.get(provider) {
        Some(AuthEntry::Oauth {
            access_token,
            expires_at,
            ..
        }) if now + REFRESH_SAFETY_MARGIN_SECS < *expires_at => {
            return Ok(access_token.clone());
        }
        Some(AuthEntry::Oauth { refresh_token, .. }) => refresh_token.clone(),
        _ => {
            return Err(CoreError::Auth(format!(
                "not signed in to {provider} (run `mu auth login {provider}`)"
            )));
        }
    };

    let (new_access, new_refresh, new_expires_at) = refresh_fn(refresh_token).await?;
    store.providers.insert(
        provider.to_string(),
        AuthEntry::Oauth {
            access_token: new_access.clone(),
            refresh_token: new_refresh,
            expires_at: new_expires_at,
            account_id: None,
        },
    );
    store.save_locked(&guard)?;
    Ok(new_access)
}

// ---------------------------------------------------------------------------
// xAI (SuperGrok / X Premium)
// ---------------------------------------------------------------------------

pub async fn login_xai<F>(mut on_device_code: F) -> Result<(), CoreError>
where
    F: FnMut(&str, &str),
{
    let client = http_client()?;
    let auth_base = xai_auth_base();
    let device_url = format!("{auth_base}/oauth2/device/code");
    let token_url = format!("{auth_base}/oauth2/token");

    let device = start_device_flow(
        &client,
        "xai",
        &device_url,
        &[
            ("client_id", XAI_CLIENT_ID),
            ("scope", XAI_SCOPE),
            ("referrer", "mu"),
        ],
    )
    .await?;

    let raw_uri = device
        .verification_uri_complete
        .as_deref()
        .unwrap_or(&device.verification_uri);
    let uri = validate_verification_uri(raw_uri, "xai")?;
    on_device_code(&uri, &device.user_code);

    let tok = poll_device_token(&client, "xai", &token_url, XAI_CLIENT_ID, &device).await?;
    let access_token = tok
        .access_token
        .filter(|s| !s.is_empty())
        .ok_or_else(|| CoreError::Auth("xai token response missing access_token".to_string()))?;
    let refresh_token = tok
        .refresh_token
        .filter(|s| !s.is_empty())
        .ok_or_else(|| CoreError::Auth("xai token response missing refresh_token".to_string()))?;
    let expires_at =
        now_unix_secs() + tok.expires_in.filter(|&s| s > 0).unwrap_or(DEFAULT_EXPIRES_IN_SECS);

    AuthStore::update(|store| {
        store.providers.insert(
            "xai".to_string(),
            AuthEntry::Oauth {
                access_token,
                refresh_token,
                expires_at,
                account_id: None,
            },
        );
        Ok(())
    })
}

pub async fn resolve_xai_endpoint() -> Result<EndpointConfig, CoreError> {
    let token = get_or_refresh_oauth_token("xai", |refresh_token| async move {
        let client = http_client()?;
        let token_url = format!("{}/oauth2/token", xai_auth_base());
        refresh_form_token(&client, "xai", &token_url, XAI_CLIENT_ID, &refresh_token).await
    })
    .await?;

    Ok(EndpointConfig {
        provider_name: "xai".to_string(),
        base_url: xai_api_base(),
        wire: WireKind::OpenaiResponses,
        bearer_token: Some(token),
        extra_headers: Vec::new(),
        is_openrouter: false,
        reasoning_dialect: ReasoningDialect::Auto,
    })
}

// ---------------------------------------------------------------------------
// Meta (Muse subscription)
// ---------------------------------------------------------------------------

async fn mint_meta_api_key(
    client: &reqwest::Client,
    identity_token: &str,
) -> Result<(String, u64), CoreError> {
    let mint_url = format!("{}/muse-code/key", meta_api_host());
    let resp = client
        .post(&mint_url)
        .header("Accept", "application/json")
        .header("Content-Type", "application/json")
        .header("x-api-version", "1.0.0")
        .bearer_auth(identity_token)
        .body("{}")
        .send()
        .await
        .map_err(|e| CoreError::Network(format!("meta API key mint failed: {e}")))?;

    let status = resp.status();
    let parsed: MetaMintResponse = resp.json().await.unwrap_or(MetaMintResponse {
        api_key: None,
        action_url: None,
        error: None,
        error_description: None,
        detail: None,
        message: None,
    });

    let detail = parsed
        .error_description
        .or(parsed.detail)
        .or(parsed.message)
        .or(parsed.error)
        .filter(|s| !s.trim().is_empty())
        .map(|s| format!(": {}", s.trim()))
        .unwrap_or_default();

    if status.as_u16() == 401 || status.as_u16() == 403 {
        return Err(CoreError::Auth(format!(
            "meta session expired (HTTP {}){detail}; run `mu auth login meta` to sign in again",
            status.as_u16()
        )));
    }
    if !status.is_success() {
        return Err(CoreError::Auth(format!(
            "meta API key mint failed (HTTP {}){detail}",
            status.as_u16()
        )));
    }
    let api_key = parsed.api_key.filter(|s| !s.is_empty()).ok_or_else(|| {
        let action = parsed
            .action_url
            .filter(|s| !s.trim().is_empty())
            .map(|u| format!(" Complete setup at {u}"))
            .unwrap_or_default();
        CoreError::Auth(format!("meta did not issue an API key.{action}"))
    })?;

    Ok((api_key, now_unix_secs() + META_API_KEY_LIFETIME_SECS))
}

pub async fn login_meta<F>(mut on_device_code: F) -> Result<(), CoreError>
where
    F: FnMut(&str, &str),
{
    let client = http_client()?;
    let auth_base = meta_auth_base();
    let device_url = format!("{auth_base}/oidc/device/authorization/");
    let token_url = format!("{auth_base}/oidc/device/token/");

    let device = start_device_flow(&client, "meta", &device_url, &[("client_id", META_CLIENT_ID)])
        .await?;

    let raw_uri = device
        .verification_uri_complete
        .as_deref()
        .unwrap_or(&device.verification_uri);
    let uri = validate_verification_uri(raw_uri, "meta")?;
    on_device_code(&uri, &device.user_code);

    let tok = poll_device_token(&client, "meta", &token_url, META_CLIENT_ID, &device).await?;
    let identity_token = tok
        .access_token
        .filter(|s| !s.is_empty())
        .ok_or_else(|| CoreError::Auth("meta token response missing access_token".to_string()))?;

    let (api_key, expires_at) = mint_meta_api_key(&client, &identity_token).await?;

    AuthStore::update(|store| {
        store.providers.insert(
            "meta".to_string(),
            AuthEntry::Oauth {
                access_token: api_key,
                refresh_token: identity_token,
                expires_at,
                account_id: None,
            },
        );
        Ok(())
    })
}

pub async fn resolve_meta_endpoint() -> Result<EndpointConfig, CoreError> {
    let token = get_or_refresh_oauth_token("meta", |identity_token| async move {
        let client = http_client()?;
        let (api_key, expires_at) = mint_meta_api_key(&client, &identity_token).await?;
        Ok((api_key, identity_token, expires_at))
    })
    .await?;

    Ok(EndpointConfig {
        provider_name: "meta".to_string(),
        base_url: meta_api_base(),
        wire: WireKind::OpenaiResponses,
        bearer_token: Some(token),
        extra_headers: Vec::new(),
        is_openrouter: false,
        reasoning_dialect: ReasoningDialect::Auto,
    })
}

// ---------------------------------------------------------------------------
// Kimi Code (OAuth subscription alongside existing KIMI_API_KEY)
// ---------------------------------------------------------------------------

pub async fn login_kimi_oauth<F>(mut on_device_code: F) -> Result<(), CoreError>
where
    F: FnMut(&str, &str),
{
    let client = http_client()?;
    let auth_base = kimi_auth_base();
    let device_url = format!("{auth_base}/api/oauth/device_authorization");
    let token_url = format!("{auth_base}/api/oauth/token");

    let device =
        start_device_flow(&client, "kimi", &device_url, &[("client_id", KIMI_CLIENT_ID)]).await?;

    let raw_uri = device
        .verification_uri_complete
        .as_deref()
        .unwrap_or(&device.verification_uri);
    let uri = validate_verification_uri(raw_uri, "kimi")?;
    on_device_code(&uri, &device.user_code);

    let tok = poll_device_token(&client, "kimi", &token_url, KIMI_CLIENT_ID, &device).await?;
    let access_token = tok
        .access_token
        .filter(|s| !s.is_empty())
        .ok_or_else(|| CoreError::Auth("kimi token response missing access_token".to_string()))?;
    let refresh_token = tok
        .refresh_token
        .filter(|s| !s.is_empty())
        .ok_or_else(|| CoreError::Auth("kimi token response missing refresh_token".to_string()))?;
    let expires_at =
        now_unix_secs() + tok.expires_in.filter(|&s| s > 0).unwrap_or(DEFAULT_EXPIRES_IN_SECS);

    AuthStore::update(|store| {
        store.providers.insert(
            "kimi".to_string(),
            AuthEntry::Oauth {
                access_token,
                refresh_token,
                expires_at,
                account_id: None,
            },
        );
        Ok(())
    })
}

pub async fn resolve_kimi_oauth_endpoint() -> Result<EndpointConfig, CoreError> {
    let token = get_or_refresh_oauth_token("kimi", |refresh_token| async move {
        let client = http_client()?;
        let token_url = format!("{}/api/oauth/token", kimi_auth_base());
        refresh_form_token(&client, "kimi", &token_url, KIMI_CLIENT_ID, &refresh_token).await
    })
    .await?;

    Ok(EndpointConfig {
        provider_name: "kimi".to_string(),
        base_url: kimi_oauth_api_base(),
        wire: WireKind::OpenaiChatCompletions,
        bearer_token: Some(token),
        extra_headers: Vec::new(),
        is_openrouter: false,
        reasoning_dialect: ReasoningDialect::Auto,
    })
}
