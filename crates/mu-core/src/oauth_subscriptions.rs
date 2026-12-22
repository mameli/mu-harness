use crate::auth::{AuthEntry, AuthStore, now_unix_secs};
use crate::error::CoreError;
use crate::oauth_common::{
    DevicePollBody, DevicePollResponse, RefreshedOauth, env_url, get_or_refresh_oauth,
    oauth_http_client, poll_device_token,
};
use crate::provider::{EndpointConfig, ReasoningDialect, WireKind};
use serde::Deserialize;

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

const DEFAULT_EXPIRES_IN_SECS: u64 = 3600;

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
    15 * 60
}

fn default_interval() -> u64 {
    5
}

#[derive(Debug, Default, Deserialize)]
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

async fn run_device_code_flow<F>(
    client: &reqwest::Client,
    provider: &str,
    device_url: &str,
    token_url: &str,
    client_id: &str,
    start_form: &[(&str, &str)],
    mut on_device_code: F,
) -> Result<DevicePollResponse, CoreError>
where
    F: FnMut(&str, &str),
{
    let resp = client
        .post(device_url)
        .header("Accept", "application/json")
        .form(start_form)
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

    let device: DeviceCodeResponse = resp
        .json()
        .await
        .map_err(|e| CoreError::Auth(format!("invalid {provider} device code response: {e}")))?;

    let raw_uri = device
        .verification_uri_complete
        .as_deref()
        .unwrap_or(&device.verification_uri);
    let uri = validate_verification_uri(raw_uri, provider)?;
    on_device_code(&uri, &device.user_code);

    poll_device_token(
        client,
        provider,
        token_url,
        DevicePollBody::Form(&[
            ("grant_type", "urn:ietf:params:oauth:grant-type:device_code"),
            ("client_id", client_id),
            ("device_code", device.device_code.as_str()),
        ]),
        None,
        device.expires_in,
        device.interval,
    )
    .await
}

async fn refresh_form_token(
    provider: &str,
    token_url: &str,
    client_id: &str,
    previous_refresh: String,
) -> Result<RefreshedOauth, CoreError> {
    let client = oauth_http_client()?;
    let resp = client
        .post(token_url)
        .header("Accept", "application/json")
        .form(&[
            ("grant_type", "refresh_token"),
            ("client_id", client_id),
            ("refresh_token", previous_refresh.as_str()),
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

    let parsed: DevicePollResponse = resp
        .json()
        .await
        .map_err(|e| CoreError::Auth(format!("invalid {provider} refresh response: {e}")))?;
    let access_token = parsed
        .access_token
        .filter(|s| !s.is_empty())
        .ok_or_else(|| {
            CoreError::Auth(format!("{provider} refresh response missing access_token"))
        })?;
    let refresh_token = parsed
        .refresh_token
        .filter(|s| !s.is_empty())
        .unwrap_or(previous_refresh);
    let expires_at = now_unix_secs()
        + parsed
            .expires_in
            .filter(|&s| s > 0)
            .unwrap_or(DEFAULT_EXPIRES_IN_SECS);
    Ok(RefreshedOauth {
        access_token,
        refresh_token,
        expires_at,
        account_id: None,
    })
}

fn save_oauth_entry(
    provider: &str,
    access_token: String,
    refresh_token: String,
    expires_at: u64,
) -> Result<(), CoreError> {
    AuthStore::update(|store| {
        store.providers.insert(
            provider.to_string(),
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

fn oauth_endpoint(provider: &str, base_url: String, wire: WireKind, token: String) -> EndpointConfig {
    EndpointConfig {
        provider_name: provider.to_string(),
        base_url,
        wire,
        bearer_token: Some(token),
        extra_headers: Vec::new(),
        is_openrouter: false,
        reasoning_dialect: ReasoningDialect::Auto,
    }
}

async fn login_standard_oauth<F>(
    provider: &str,
    device_url: String,
    token_url: String,
    client_id: &str,
    start_form: &[(&str, &str)],
    on_device_code: F,
) -> Result<(), CoreError>
where
    F: FnMut(&str, &str),
{
    let client = oauth_http_client()?;
    let tok = run_device_code_flow(
        &client,
        provider,
        &device_url,
        &token_url,
        client_id,
        start_form,
        on_device_code,
    )
    .await?;
    let access_token = tok
        .access_token
        .filter(|s| !s.is_empty())
        .ok_or_else(|| CoreError::Auth(format!("{provider} token response missing access_token")))?;
    let refresh_token = tok
        .refresh_token
        .filter(|s| !s.is_empty())
        .ok_or_else(|| CoreError::Auth(format!("{provider} token response missing refresh_token")))?;
    let expires_at = now_unix_secs()
        + tok
            .expires_in
            .filter(|&s| s > 0)
            .unwrap_or(DEFAULT_EXPIRES_IN_SECS);
    save_oauth_entry(provider, access_token, refresh_token, expires_at)
}

// ---------------------------------------------------------------------------
// xAI (SuperGrok / X Premium)
// ---------------------------------------------------------------------------

pub async fn login_xai<F>(on_device_code: F) -> Result<(), CoreError>
where
    F: FnMut(&str, &str),
{
    let base = xai_auth_base();
    login_standard_oauth(
        "xai",
        format!("{base}/oauth2/device/code"),
        format!("{base}/oauth2/token"),
        XAI_CLIENT_ID,
        &[
            ("client_id", XAI_CLIENT_ID),
            ("scope", XAI_SCOPE),
            ("referrer", "mu"),
        ],
        on_device_code,
    )
    .await
}

pub async fn resolve_xai_endpoint() -> Result<EndpointConfig, CoreError> {
    let (token, _) = get_or_refresh_oauth("xai", |refresh_token, _| async move {
        let token_url = format!("{}/oauth2/token", xai_auth_base());
        refresh_form_token("xai", &token_url, XAI_CLIENT_ID, refresh_token).await
    })
    .await?;
    Ok(oauth_endpoint("xai", xai_api_base(), WireKind::OpenaiResponses, token))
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
    let parsed: MetaMintResponse = resp.json().await.unwrap_or_default();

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

pub async fn login_meta<F>(on_device_code: F) -> Result<(), CoreError>
where
    F: FnMut(&str, &str),
{
    let client = oauth_http_client()?;
    let base = meta_auth_base();
    let tok = run_device_code_flow(
        &client,
        "meta",
        &format!("{base}/oidc/device/authorization/"),
        &format!("{base}/oidc/device/token/"),
        META_CLIENT_ID,
        &[("client_id", META_CLIENT_ID)],
        on_device_code,
    )
    .await?;
    let identity_token = tok
        .access_token
        .filter(|s| !s.is_empty())
        .ok_or_else(|| CoreError::Auth("meta token response missing access_token".to_string()))?;
    let (api_key, expires_at) = mint_meta_api_key(&client, &identity_token).await?;
    save_oauth_entry("meta", api_key, identity_token, expires_at)
}

pub async fn resolve_meta_endpoint() -> Result<EndpointConfig, CoreError> {
    let (token, _) = get_or_refresh_oauth("meta", |identity_token, _| async move {
        let client = oauth_http_client()?;
        let (api_key, expires_at) = mint_meta_api_key(&client, &identity_token).await?;
        Ok(RefreshedOauth {
            access_token: api_key,
            refresh_token: identity_token,
            expires_at,
            account_id: None,
        })
    })
    .await?;
    Ok(oauth_endpoint("meta", meta_api_base(), WireKind::OpenaiResponses, token))
}

// ---------------------------------------------------------------------------
// Kimi Code (OAuth subscription alongside existing KIMI_API_KEY)
// ---------------------------------------------------------------------------

pub async fn login_kimi_oauth<F>(on_device_code: F) -> Result<(), CoreError>
where
    F: FnMut(&str, &str),
{
    let base = kimi_auth_base();
    login_standard_oauth(
        "kimi",
        format!("{base}/api/oauth/device_authorization"),
        format!("{base}/api/oauth/token"),
        KIMI_CLIENT_ID,
        &[("client_id", KIMI_CLIENT_ID)],
        on_device_code,
    )
    .await
}

pub async fn resolve_kimi_oauth_endpoint() -> Result<EndpointConfig, CoreError> {
    let (token, _) = get_or_refresh_oauth("kimi", |refresh_token, _| async move {
        let token_url = format!("{}/api/oauth/token", kimi_auth_base());
        refresh_form_token("kimi", &token_url, KIMI_CLIENT_ID, refresh_token).await
    })
    .await?;
    Ok(oauth_endpoint(
        "kimi",
        kimi_oauth_api_base(),
        WireKind::OpenaiChatCompletions,
        token,
    ))
}
