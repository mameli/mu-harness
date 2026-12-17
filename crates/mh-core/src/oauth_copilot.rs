use crate::auth::{AuthEntry, AuthStore, now_unix_secs};
use crate::error::CoreError;
use crate::provider::{EndpointConfig, WireKind};
use serde::Deserialize;
use serde_json::json;
use std::time::Duration;

const COPILOT_CLIENT_ID: &str = "Iv1.b507a08c87ecfe98";
const DEFAULT_COPILOT_API_BASE: &str = "https://api.individual.githubcopilot.com";
const REFRESH_SAFETY_MARGIN_SECS: u64 = 60;

#[derive(Debug, Deserialize)]
struct DeviceCodeResponse {
    device_code: String,
    user_code: String,
    verification_uri: String,
    expires_in: u64,
    #[serde(default = "default_interval")]
    interval: u64,
}

fn default_interval() -> u64 {
    5
}

#[derive(Debug, Deserialize)]
struct DeviceTokenResponse {
    access_token: Option<String>,
    error: Option<String>,
    error_description: Option<String>,
}

#[derive(Debug, Deserialize)]
struct CopilotTokenResponse {
    token: String,
    expires_at: u64,
    #[serde(default)]
    endpoints: Option<CopilotEndpoints>,
}

#[derive(Debug, Deserialize)]
struct CopilotEndpoints {
    api: Option<String>,
}

fn github_base_url() -> String {
    std::env::var("MH_COPILOT_GITHUB_URL")
        .unwrap_or_else(|_| "https://github.com".to_string())
        .trim_end_matches('/')
        .to_string()
}

fn github_api_base_url() -> String {
    std::env::var("MH_COPILOT_GITHUB_API_URL")
        .unwrap_or_else(|_| "https://api.github.com".to_string())
        .trim_end_matches('/')
        .to_string()
}

pub fn copilot_extra_headers() -> Vec<(String, String)> {
    vec![
        (
            "Copilot-Integration-Id".to_string(),
            "vscode-chat".to_string(),
        ),
        ("Editor-Version".to_string(), "vscode/1.96.0".to_string()),
        (
            "Editor-Plugin-Version".to_string(),
            "copilot-chat/0.24.0".to_string(),
        ),
        (
            "User-Agent".to_string(),
            "GitHubCopilotChat/0.24.0".to_string(),
        ),
    ]
}

pub async fn login_copilot<F>(mut on_device_code: F) -> Result<(), CoreError>
where
    F: FnMut(&str, &str),
{
    let client = reqwest::Client::builder()
        .build()
        .map_err(|e| CoreError::Network(format!("failed to initialize HTTP client: {e}")))?;

    let device_url = format!("{}/login/device/code", github_base_url());
    let resp = client
        .post(&device_url)
        .header("Accept", "application/json")
        .header("User-Agent", "GitHubCopilotChat/0.24.0")
        .json(&json!({
            "client_id": COPILOT_CLIENT_ID,
            "scope": "read:user",
        }))
        .send()
        .await
        .map_err(|e| CoreError::Network(format!("copilot device code request failed: {e}")))?;

    if !resp.status().is_success() {
        return Err(CoreError::Auth(format!(
            "copilot device code failed with HTTP {}",
            resp.status().as_u16()
        )));
    }

    let device: DeviceCodeResponse = resp
        .json()
        .await
        .map_err(|e| CoreError::Auth(format!("invalid device code response: {e}")))?;

    on_device_code(&device.verification_uri, &device.user_code);

    let token_url = format!("{}/login/oauth/access_token", github_base_url());
    let deadline = now_unix_secs() + device.expires_in;
    let poll_override_ms = std::env::var("MH_OAUTH_POLL_MS")
        .ok()
        .and_then(|v| v.parse::<u64>().ok());
    let mut interval_ms = poll_override_ms.unwrap_or(device.interval.max(1) * 1000);

    let github_token = loop {
        if now_unix_secs() > deadline {
            return Err(CoreError::Auth(
                "copilot device login expired before authorization".to_string(),
            ));
        }

        tokio::time::sleep(Duration::from_millis(interval_ms)).await;

        let poll_resp = client
            .post(&token_url)
            .header("Accept", "application/json")
            .header("User-Agent", "GitHubCopilotChat/0.24.0")
            .json(&json!({
                "client_id": COPILOT_CLIENT_ID,
                "device_code": device.device_code,
                "grant_type": "urn:ietf:params:oauth:grant-type:device_code",
            }))
            .send()
            .await
            .map_err(|e| CoreError::Network(format!("copilot token poll failed: {e}")))?;

        let parsed: DeviceTokenResponse = poll_resp
            .json()
            .await
            .map_err(|e| CoreError::Auth(format!("invalid copilot poll response: {e}")))?;

        if let Some(tok) = parsed.access_token {
            break tok;
        }

        match parsed.error.as_deref() {
            Some("authorization_pending") => continue,
            Some("slow_down") => {
                if poll_override_ms.is_none() {
                    interval_ms += 5000;
                }
                continue;
            }
            Some(err) => {
                let desc = parsed.error_description.unwrap_or_else(|| err.to_string());
                return Err(CoreError::Auth(format!("copilot login failed: {desc}")));
            }
            None => {
                return Err(CoreError::Auth(
                    "copilot login returned neither token nor error".to_string(),
                ));
            }
        }
    };

    let exchanged = exchange_copilot_token(&client, &github_token).await?;

    AuthStore::update(|store| {
        store.providers.insert(
            "copilot".to_string(),
            AuthEntry::OauthCopilot {
                github_token,
                copilot_token: Some(exchanged.token),
                copilot_expires_at: exchanged.expires_at,
                api_base_url: exchanged
                    .endpoints
                    .and_then(|e| e.api)
                    .or_else(|| Some(DEFAULT_COPILOT_API_BASE.to_string())),
            },
        );
        Ok(())
    })?;

    Ok(())
}

async fn exchange_copilot_token(
    client: &reqwest::Client,
    github_token: &str,
) -> Result<CopilotTokenResponse, CoreError> {
    let url = format!("{}/copilot_internal/v2/token", github_api_base_url());
    let resp = client
        .get(&url)
        .header("Authorization", format!("token {github_token}"))
        .header("Accept", "application/json")
        .header("Editor-Version", "vscode/1.96.0")
        .header("Editor-Plugin-Version", "copilot-chat/0.24.0")
        .header("User-Agent", "GitHubCopilotChat/0.24.0")
        .send()
        .await
        .map_err(|e| CoreError::Network(format!("copilot token exchange failed: {e}")))?;

    if !resp.status().is_success() {
        return Err(CoreError::Auth(format!(
            "copilot token exchange rejected (HTTP {}); run `mh auth login copilot`",
            resp.status().as_u16()
        )));
    }

    resp.json::<CopilotTokenResponse>()
        .await
        .map_err(|e| CoreError::Auth(format!("invalid copilot token response: {e}")))
}

pub async fn resolve_copilot_endpoint() -> Result<EndpointConfig, CoreError> {
    let store = AuthStore::load()?;
    let now = now_unix_secs();

    if let Some(AuthEntry::OauthCopilot {
        copilot_token: Some(tok),
        copilot_expires_at,
        api_base_url,
        ..
    }) = store.providers.get("copilot")
        && now + REFRESH_SAFETY_MARGIN_SECS < *copilot_expires_at
    {
        return Ok(build_copilot_endpoint(
            tok.clone(),
            api_base_url.clone(),
        ));
    }

    // Acquire exclusive lock and re-read auth.json (double-checked locking)
    let guard = AuthStore::acquire_lock()?;
    let mut store = AuthStore::load()?;
    let now = now_unix_secs();

    let github_token = match store.providers.get("copilot") {
        Some(AuthEntry::OauthCopilot {
            github_token,
            copilot_token: Some(tok),
            copilot_expires_at,
            api_base_url,
        }) if now + REFRESH_SAFETY_MARGIN_SECS < *copilot_expires_at => {
            return Ok(build_copilot_endpoint(
                tok.clone(),
                api_base_url.clone(),
            ));
        }
        Some(AuthEntry::OauthCopilot { github_token, .. }) => github_token.clone(),
        _ => {
            return Err(CoreError::Auth(
                "not signed in to copilot (run `mh auth login copilot`)".to_string(),
            ));
        }
    };

    let client = reqwest::Client::builder()
        .build()
        .map_err(|e| CoreError::Network(format!("failed to initialize HTTP client: {e}")))?;
    let exchanged = exchange_copilot_token(&client, &github_token).await?;
    let api_base = exchanged
        .endpoints
        .and_then(|e| e.api)
        .or_else(|| Some(DEFAULT_COPILOT_API_BASE.to_string()));

    store.providers.insert(
        "copilot".to_string(),
        AuthEntry::OauthCopilot {
            github_token,
            copilot_token: Some(exchanged.token.clone()),
            copilot_expires_at: exchanged.expires_at,
            api_base_url: api_base.clone(),
        },
    );
    store.save_locked(&guard)?;

    Ok(build_copilot_endpoint(exchanged.token, api_base))
}

fn build_copilot_endpoint(token: String, stored_base: Option<String>) -> EndpointConfig {
    let base_url = std::env::var("MH_COPILOT_BASE_URL")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .or(stored_base)
        .unwrap_or_else(|| DEFAULT_COPILOT_API_BASE.to_string());

    EndpointConfig {
        provider_name: "copilot".to_string(),
        base_url,
        wire: WireKind::OpenaiChatCompletions,
        bearer_token: Some(token),
        extra_headers: copilot_extra_headers(),
        is_openrouter: false,
    }
}
