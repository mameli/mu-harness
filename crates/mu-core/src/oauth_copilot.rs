use crate::auth::{AuthEntry, AuthStore, now_unix_secs};
use crate::error::CoreError;
use crate::provider::{EndpointConfig, ReasoningDialect, WireKind};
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

pub fn normalize_enterprise_domain(input: &str) -> Result<Option<String>, CoreError> {
    let trimmed = input.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }
    let without_scheme = trimmed
        .strip_prefix("https://")
        .or_else(|| trimmed.strip_prefix("http://"))
        .unwrap_or(trimmed);
    let host = without_scheme
        .split('/')
        .next()
        .unwrap_or("")
        .split(':')
        .next()
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    if host.is_empty() || !host.contains('.') {
        return Err(CoreError::Usage(format!(
            "invalid GitHub Enterprise domain '{trimmed}'"
        )));
    }
    if host == "github.com" {
        return Ok(None);
    }
    Ok(Some(host))
}

fn github_base_url(enterprise_domain: Option<&str>) -> String {
    if let Ok(override_url) = std::env::var("MU_COPILOT_GITHUB_URL")
        && !override_url.trim().is_empty()
    {
        return override_url.trim_end_matches('/').to_string();
    }
    match enterprise_domain {
        Some(domain) => format!("https://{domain}"),
        None => "https://github.com".to_string(),
    }
}

fn github_api_base_url(enterprise_domain: Option<&str>) -> String {
    if let Ok(override_url) = std::env::var("MU_COPILOT_GITHUB_API_URL")
        && !override_url.trim().is_empty()
    {
        return override_url.trim_end_matches('/').to_string();
    }
    match enterprise_domain {
        Some(domain) => format!("https://api.{domain}"),
        None => "https://api.github.com".to_string(),
    }
}

/// Extract `proxy-ep=...` from a Copilot session token and convert `proxy.*` -> `https://api.*`.
pub fn extract_base_url_from_token(token: &str) -> Option<String> {
    for part in token.split(';') {
        if let Some(proxy_host) = part.trim().strip_prefix("proxy-ep=") {
            let proxy_host = proxy_host.trim();
            if !proxy_host.is_empty() {
                let api_host = proxy_host
                    .strip_prefix("proxy.")
                    .map(|rest| format!("api.{rest}"))
                    .unwrap_or_else(|| proxy_host.to_string());
                return Some(format!("https://{api_host}"));
            }
        }
    }
    None
}

fn derive_copilot_base_url(
    token: &str,
    endpoint_api: Option<String>,
    enterprise_domain: Option<&str>,
) -> String {
    if let Some(from_tok) = extract_base_url_from_token(token) {
        return from_tok;
    }
    if let Some(api) = endpoint_api
        && !api.trim().is_empty()
    {
        return api;
    }
    if let Some(domain) = enterprise_domain {
        return format!("https://copilot-api.{domain}");
    }
    DEFAULT_COPILOT_API_BASE.to_string()
}

pub fn copilot_extra_headers() -> Vec<(String, String)> {
    vec![
        (
            "Copilot-Integration-Id".to_string(),
            "vscode-chat".to_string(),
        ),
        ("Editor-Version".to_string(), "vscode/1.107.0".to_string()),
        (
            "Editor-Plugin-Version".to_string(),
            "copilot-chat/0.35.0".to_string(),
        ),
        (
            "User-Agent".to_string(),
            "GitHubCopilotChat/0.35.0".to_string(),
        ),
    ]
}

pub async fn login_copilot<F>(
    enterprise_domain: Option<&str>,
    mut on_device_code: F,
) -> Result<(), CoreError>
where
    F: FnMut(&str, &str),
{
    let normalized_domain = match enterprise_domain {
        Some(raw) => normalize_enterprise_domain(raw)?,
        None => None,
    };

    let client = reqwest::Client::builder()
        .build()
        .map_err(|e| CoreError::Network(format!("failed to initialize HTTP client: {e}")))?;

    let gh_base = github_base_url(normalized_domain.as_deref());
    let device_url = format!("{gh_base}/login/device/code");
    let resp = client
        .post(&device_url)
        .header("Accept", "application/json")
        .header("User-Agent", "GitHubCopilotChat/0.35.0")
        .form(&[("client_id", COPILOT_CLIENT_ID), ("scope", "read:user")])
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

    let token_url = format!("{gh_base}/login/oauth/access_token");
    let deadline = now_unix_secs() + device.expires_in;
    let poll_override_ms = std::env::var("MU_OAUTH_POLL_MS")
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
            .header("User-Agent", "GitHubCopilotChat/0.35.0")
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

    let exchanged =
        exchange_copilot_token(&client, &github_token, normalized_domain.as_deref()).await?;
    let api_base = derive_copilot_base_url(
        &exchanged.token,
        exchanged.endpoints.and_then(|e| e.api),
        normalized_domain.as_deref(),
    );

    AuthStore::update(|store| {
        store.providers.insert(
            "copilot".to_string(),
            AuthEntry::OauthCopilot {
                github_token,
                copilot_token: Some(exchanged.token),
                copilot_expires_at: exchanged.expires_at,
                api_base_url: Some(api_base),
                enterprise_domain: normalized_domain,
            },
        );
        Ok(())
    })?;

    Ok(())
}

async fn exchange_copilot_token(
    client: &reqwest::Client,
    github_token: &str,
    enterprise_domain: Option<&str>,
) -> Result<CopilotTokenResponse, CoreError> {
    let url = format!(
        "{}/copilot_internal/v2/token",
        github_api_base_url(enterprise_domain)
    );
    let resp = client
        .get(&url)
        .header("Authorization", format!("Bearer {github_token}"))
        .header("Accept", "application/json")
        .header("Editor-Version", "vscode/1.107.0")
        .header("Editor-Plugin-Version", "copilot-chat/0.35.0")
        .header("User-Agent", "GitHubCopilotChat/0.35.0")
        .header("Copilot-Integration-Id", "vscode-chat")
        .send()
        .await
        .map_err(|e| CoreError::Network(format!("copilot token exchange failed: {e}")))?;

    if !resp.status().is_success() {
        return Err(CoreError::Auth(format!(
            "copilot token exchange rejected (HTTP {}); run `mu auth login copilot`",
            resp.status().as_u16()
        )));
    }

    resp.json::<CopilotTokenResponse>()
        .await
        .map_err(|e| CoreError::Auth(format!("invalid copilot token response: {e}")))
}

pub async fn resolve_copilot_endpoint(model: Option<&str>) -> Result<EndpointConfig, CoreError> {
    let store = AuthStore::load()?;
    let now = now_unix_secs();

    if let Some(AuthEntry::OauthCopilot {
        copilot_token: Some(tok),
        copilot_expires_at,
        api_base_url,
        enterprise_domain,
        ..
    }) = store.providers.get("copilot")
        && now + REFRESH_SAFETY_MARGIN_SECS < *copilot_expires_at
    {
        return Ok(build_copilot_endpoint(
            tok.clone(),
            api_base_url.clone(),
            enterprise_domain.as_deref(),
            model,
        ));
    }

    // Acquire exclusive lock and re-read auth.json (double-checked locking)
    let guard = AuthStore::acquire_lock()?;
    let mut store = AuthStore::load()?;
    let now = now_unix_secs();

    let (github_token, enterprise_domain) = match store.providers.get("copilot") {
        Some(AuthEntry::OauthCopilot {
            copilot_token: Some(tok),
            copilot_expires_at,
            api_base_url,
            enterprise_domain,
            ..
        }) if now + REFRESH_SAFETY_MARGIN_SECS < *copilot_expires_at => {
            return Ok(build_copilot_endpoint(
                tok.clone(),
                api_base_url.clone(),
                enterprise_domain.as_deref(),
                model,
            ));
        }
        Some(AuthEntry::OauthCopilot {
            github_token,
            enterprise_domain,
            ..
        }) => (github_token.clone(), enterprise_domain.clone()),
        _ => {
            return Err(CoreError::Auth(
                "not signed in to copilot (run `mu auth login copilot`)".to_string(),
            ));
        }
    };

    let client = reqwest::Client::builder()
        .build()
        .map_err(|e| CoreError::Network(format!("failed to initialize HTTP client: {e}")))?;
    let exchanged =
        exchange_copilot_token(&client, &github_token, enterprise_domain.as_deref()).await?;
    let api_base = derive_copilot_base_url(
        &exchanged.token,
        exchanged.endpoints.and_then(|e| e.api),
        enterprise_domain.as_deref(),
    );

    store.providers.insert(
        "copilot".to_string(),
        AuthEntry::OauthCopilot {
            github_token,
            copilot_token: Some(exchanged.token.clone()),
            copilot_expires_at: exchanged.expires_at,
            api_base_url: Some(api_base.clone()),
            enterprise_domain: enterprise_domain.clone(),
        },
    );
    store.save_locked(&guard)?;

    Ok(build_copilot_endpoint(
        exchanged.token,
        Some(api_base),
        enterprise_domain.as_deref(),
        model,
    ))
}

fn copilot_wire_for_model(model: Option<&str>) -> WireKind {
    match model {
        Some(m) if m.starts_with("gpt-5") || m.starts_with("gpt-6") => WireKind::OpenaiResponses,
        _ => WireKind::OpenaiChatCompletions,
    }
}

fn build_copilot_endpoint(
    token: String,
    stored_base: Option<String>,
    enterprise_domain: Option<&str>,
    model: Option<&str>,
) -> EndpointConfig {
    let base_url = std::env::var("MU_COPILOT_BASE_URL")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .or_else(|| extract_base_url_from_token(&token))
        .or(stored_base)
        .or_else(|| enterprise_domain.map(|d| format!("https://copilot-api.{d}")))
        .unwrap_or_else(|| DEFAULT_COPILOT_API_BASE.to_string());

    EndpointConfig {
        provider_name: "copilot".to_string(),
        base_url,
        wire: copilot_wire_for_model(model),
        bearer_token: Some(token),
        extra_headers: copilot_extra_headers(),
        is_openrouter: false,
        reasoning_dialect: ReasoningDialect::Auto,
    }
}
