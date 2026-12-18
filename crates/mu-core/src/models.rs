use crate::auth::AuthStore;
use crate::config::Config;
use crate::error::CoreError;
use crate::oauth_codex::resolve_codex_endpoint;
use crate::oauth_copilot::resolve_copilot_endpoint;
use futures_util::future::join_all;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::future::Future;
use std::pin::Pin;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ModelInfo {
    pub id: String,
    pub provider: String,
    pub model: String,
}

impl ModelInfo {
    pub fn new(provider: &str, model: &str) -> Self {
        Self {
            id: format!("{provider}/{model}"),
            provider: provider.to_string(),
            model: model.to_string(),
        }
    }
}

pub fn static_codex_models() -> Vec<ModelInfo> {
    [
        "gpt-5.4",
        "gpt-5.4-mini",
        "gpt-5.3-codex",
        "gpt-5.2-codex",
        "gpt-5.1-codex-mini",
    ]
    .into_iter()
    .map(|m| ModelInfo::new("codex", m))
    .collect()
}

pub fn static_copilot_models() -> Vec<ModelInfo> {
    [
        "gpt-4.1",
        "gpt-4o",
        "gpt-5-mini",
        "claude-sonnet-4",
        "gemini-2.5-pro",
    ]
    .into_iter()
    .map(|m| ModelInfo::new("copilot", m))
    .collect()
}

pub async fn list_models(
    config: &Config,
    auth: &AuthStore,
    provider_filter: Option<&str>,
) -> Result<Vec<ModelInfo>, CoreError> {
    let client = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(5))
        .build()
        .map_err(|e| CoreError::Network(format!("failed to initialize HTTP client: {e}")))?;

    let include = |name: &str| provider_filter.is_none_or(|f| f == name);
    let mut tasks: Vec<Pin<Box<dyn Future<Output = Vec<ModelInfo>> + '_>>> = Vec::new();

    if include("codex") && auth.providers.contains_key("codex") {
        let client_ref = &client;
        tasks.push(Box::pin(async move {
            let fetched = match resolve_codex_endpoint().await {
                Ok(ep) => fetch_codex_models(client_ref, &ep).await.ok(),
                Err(_) => None,
            };
            match fetched {
                Some(models) if !models.is_empty() => models,
                _ => static_codex_models(),
            }
        }));
    }

    if include("copilot") && auth.providers.contains_key("copilot") {
        let client_ref = &client;
        tasks.push(Box::pin(async move {
            let fetched = match resolve_copilot_endpoint(None).await {
                Ok(ep) => fetch_copilot_models(client_ref, &ep).await.ok(),
                Err(_) => None,
            };
            match fetched {
                Some(models) if !models.is_empty() => models,
                _ => static_copilot_models(),
            }
        }));
    }

    if include("openrouter") {
        let key = auth.get_api_key("openrouter").or_else(|| {
            std::env::var("OPENROUTER_API_KEY")
                .ok()
                .filter(|s| !s.trim().is_empty())
        });
        if let Some(api_key) = key {
            let base = std::env::var("MU_OPENROUTER_BASE_URL")
                .unwrap_or_else(|_| "https://openrouter.ai/api/v1".to_string());
            let client_ref = &client;
            tasks.push(Box::pin(async move {
                fetch_openai_models(client_ref, &base, Some(&api_key), "openrouter")
                    .await
                    .unwrap_or_default()
            }));
        }
    }

    for (name, p) in &config.providers {
        if !include(name) {
            continue;
        }
        let key = auth.get_api_key(name).or_else(|| {
            p.api_key_env
                .as_deref()
                .and_then(|e| std::env::var(e).ok())
                .filter(|s| !s.trim().is_empty())
        });
        let base_url = p.base_url.as_str();
        let provider_name = name.as_str();
        let client_ref = &client;
        tasks.push(Box::pin(async move {
            fetch_openai_models(client_ref, base_url, key.as_deref(), provider_name)
                .await
                .unwrap_or_default()
        }));
    }

    let mut out = Vec::new();
    for batch in join_all(tasks).await {
        out.extend(batch);
    }

    Ok(out)
}

/// Fuzzy-match a short model query (e.g. `haiku`, `gpt-5.4-mini`) against available models.
/// Preference order:
/// 1. Exact match on full `id` or `model` (case-insensitive)
/// 2. Substring match on `model` or `id` (shortest matching `model` wins)
/// 3. Ordered subsequence match on `id` (shortest matching `id` wins)
pub fn resolve_model_fuzzy(query: &str, models: &[ModelInfo]) -> Option<String> {
    let q = query.trim().to_ascii_lowercase();
    if q.is_empty() {
        return None;
    }

    if let Some(exact) = models
        .iter()
        .find(|m| m.id.eq_ignore_ascii_case(&q) || m.model.eq_ignore_ascii_case(&q))
    {
        return Some(exact.id.clone());
    }

    let mut substr_matches: Vec<&ModelInfo> = models
        .iter()
        .filter(|m| {
            m.model.to_ascii_lowercase().contains(&q) || m.id.to_ascii_lowercase().contains(&q)
        })
        .collect();
    if !substr_matches.is_empty() {
        substr_matches.sort_by_key(|m| {
            let in_model = m.model.to_ascii_lowercase().contains(&q);
            (!in_model, m.model.len(), m.id.len())
        });
        return Some(substr_matches[0].id.clone());
    }

    let mut subseq_matches: Vec<&ModelInfo> = models
        .iter()
        .filter(|m| is_subsequence(&q, &m.id.to_ascii_lowercase()))
        .collect();
    if !subseq_matches.is_empty() {
        subseq_matches.sort_by_key(|m| (m.model.len(), m.id.len()));
        return Some(subseq_matches[0].id.clone());
    }

    None
}

fn is_subsequence(needle: &str, haystack: &str) -> bool {
    let mut chars = needle.chars();
    let Some(mut cur) = chars.next() else {
        return true;
    };
    for h in haystack.chars() {
        if h == cur {
            match chars.next() {
                Some(next) => cur = next,
                None => return true,
            }
        }
    }
    false
}

async fn fetch_openai_models(
    client: &reqwest::Client,
    base_url: &str,
    bearer: Option<&str>,
    provider: &str,
) -> Result<Vec<ModelInfo>, CoreError> {
    let url = format!("{}/models", base_url.trim_end_matches('/'));
    let mut req = client.get(&url);
    if let Some(token) = bearer {
        req = req.bearer_auth(token);
    }
    let resp = req
        .send()
        .await
        .map_err(|e| CoreError::Network(e.to_string()))?;
    if !resp.status().is_success() {
        return Err(CoreError::Provider(format!("HTTP {}", resp.status())));
    }
    let val: Value = resp
        .json()
        .await
        .map_err(|e| CoreError::Provider(e.to_string()))?;
    let mut models = Vec::new();
    if let Some(arr) = val.get("data").and_then(Value::as_array) {
        for item in arr {
            if let Some(id) = item.get("id").and_then(Value::as_str) {
                models.push(ModelInfo::new(provider, id));
            }
        }
    }
    Ok(models)
}

async fn fetch_codex_models(
    client: &reqwest::Client,
    ep: &crate::provider::EndpointConfig,
) -> Result<Vec<ModelInfo>, CoreError> {
    let url = format!(
        "{}/models?client_version=0.177.4",
        ep.base_url.trim_end_matches('/')
    );
    let mut req = client.get(&url);
    if let Some(token) = &ep.bearer_token {
        req = req.bearer_auth(token);
    }
    for (k, v) in &ep.extra_headers {
        req = req.header(k, v);
    }
    let resp = req
        .send()
        .await
        .map_err(|e| CoreError::Network(e.to_string()))?;
    if !resp.status().is_success() {
        return Err(CoreError::Provider(format!("HTTP {}", resp.status())));
    }
    let val: Value = resp
        .json()
        .await
        .map_err(|e| CoreError::Provider(e.to_string()))?;
    let mut models = Vec::new();
    if let Some(arr) = val.get("models").and_then(Value::as_array) {
        for item in arr {
            if let Some(slug) = item.get("slug").and_then(Value::as_str) {
                models.push(ModelInfo::new("codex", slug));
            }
        }
    }
    Ok(models)
}

async fn fetch_copilot_models(
    client: &reqwest::Client,
    ep: &crate::provider::EndpointConfig,
) -> Result<Vec<ModelInfo>, CoreError> {
    let url = format!("{}/models", ep.base_url.trim_end_matches('/'));
    let mut req = client.get(&url);
    if let Some(token) = &ep.bearer_token {
        req = req.bearer_auth(token);
    }
    for (k, v) in &ep.extra_headers {
        req = req.header(k, v);
    }
    let resp = req
        .send()
        .await
        .map_err(|e| CoreError::Network(e.to_string()))?;
    if !resp.status().is_success() {
        return Err(CoreError::Provider(format!("HTTP {}", resp.status())));
    }
    let val: Value = resp
        .json()
        .await
        .map_err(|e| CoreError::Provider(e.to_string()))?;
    let mut models = Vec::new();
    if let Some(arr) = val.get("data").and_then(Value::as_array) {
        for item in arr {
            let is_chat = item
                .get("capabilities")
                .and_then(|c| c.get("type"))
                .and_then(Value::as_str)
                .is_none_or(|t| t == "chat");
            if is_chat
                && let Some(id) = item.get("id").and_then(Value::as_str)
            {
                models.push(ModelInfo::new("copilot", id));
            }
        }
    }
    Ok(models)
}
