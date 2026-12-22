use crate::auth::{AuthStore, now_unix_secs};
use crate::config::Config;
use crate::error::CoreError;
use crate::oauth_codex::resolve_codex_endpoint;
use crate::oauth_copilot::resolve_copilot_endpoint;
use crate::oauth_subscriptions::{
    kimi_oauth_api_base, meta_api_base, resolve_kimi_oauth_endpoint, resolve_meta_endpoint,
    resolve_xai_endpoint, xai_api_base,
};
use crate::paths;
use crate::provider::{BUILTIN_CODING_PLANS, opencode_go_base_url};
use futures_util::future::join_all;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;
use std::future::Future;
use std::pin::Pin;

/// Default TTL for cached model discovery results (5 minutes).
pub const MODELS_CACHE_TTL_SECS: u64 = 300;

#[derive(Debug, Clone, Serialize, Deserialize)]
struct ModelsCacheEntry {
    fetched_at: u64,
    models: Vec<ModelInfo>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct ModelsCache {
    version: u32,
    #[serde(default)]
    providers: BTreeMap<String, ModelsCacheEntry>,
}

impl Default for ModelsCache {
    fn default() -> Self {
        Self {
            version: 1,
            providers: BTreeMap::new(),
        }
    }
}

impl ModelsCache {
    fn load() -> Self {
        let Ok(path) = paths::models_cache_path() else {
            return Self::default();
        };
        let Ok(raw) = std::fs::read_to_string(path) else {
            return Self::default();
        };
        serde_json::from_str(&raw).unwrap_or_default()
    }

    fn save(&self) {
        let Ok(dir) = paths::cache_dir() else {
            return;
        };
        let Ok(path) = paths::models_cache_path() else {
            return;
        };
        if std::fs::create_dir_all(&dir).is_err() {
            return;
        }
        let Ok(raw) = serde_json::to_string(self) else {
            return;
        };
        let tmp = dir.join(format!("models-cache.json.tmp.{}", std::process::id()));
        if std::fs::write(&tmp, raw).is_ok() {
            let _ = std::fs::rename(&tmp, &path);
        }
    }

    fn get_fresh(&self, key: &str, now: u64) -> Option<Vec<ModelInfo>> {
        let entry = self.providers.get(key)?;
        if now.saturating_sub(entry.fetched_at) < MODELS_CACHE_TTL_SECS {
            Some(entry.models.clone())
        } else {
            None
        }
    }
}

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
        "gpt-5.6-luna",
        "gpt-5.5",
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
        "gpt-5.6-luna",
        "gpt-5-mini",
        "gpt-4.1",
        "gpt-4o",
        "claude-sonnet-5.5",
        "claude-sonnet-4",
        "gemini-2.5-pro",
    ]
    .into_iter()
    .map(|m| ModelInfo::new("copilot", m))
    .collect()
}

pub fn static_opencode_go_models() -> Vec<ModelInfo> {
    [
        "deepseek-v4-pro",
        "deepseek-v4.1-flash",
        "glm-5.4",
        "glm-5.3",
        "glm-5.3-flash",
        "kimi-k3",
        "kimi-k3.1-pro",
        "minimax-m3",
        "minimax-m3.1-flash",
        "minimax-m4",
        "claude-haiku-5-5",
        "qwen3.7-plus",
        "qwen3.8-flash",
        "qwen3.8-max",
        "qwen4-max",
        "gpt-5.6-luna",
        "gpt-6-luna",
        "grok-4.7",
        "mimo-v2.6-pro",
        "mimo-v2.6-flash",
        "longcat-2.5",
        "hy4",
        "hy4-flash",
        "step-5",
        "beam-contributor",
        "iceman-contributor-free",
        "muse-ember-1.1-free",
        "muse-spark-1.2-contributor",
        "muse-spark-1.3-contributor",
        "subq-savant-1.4-free",
    ]
    .into_iter()
    .map(|m| ModelInfo::new("opencode-go", m))
    .collect()
}

pub fn static_xai_models() -> Vec<ModelInfo> {
    ["grok-4.7", "grok-4.6", "grok-4.5", "grok-4.3"]
        .into_iter()
        .map(|m| ModelInfo::new("xai", m))
        .collect()
}

pub fn static_meta_models() -> Vec<ModelInfo> {
    [
        "muse-spark-1.3",
        "muse-spark-1.2",
        "muse-spark-1.1",
        "muse-spark-1.3-contributor",
        "muse-spark-1.2-contributor",
        "muse-ember-1.1",
        "muse-ember-1.0",
        "muse-wonder-1.0",
    ]
    .into_iter()
    .map(|m| ModelInfo::new("meta", m))
    .collect()
}

pub fn static_coding_plan_models(provider: &str) -> Vec<ModelInfo> {
    let models: &[&str] = match provider {
        "zai" => &["glm-5", "glm-4.7", "glm-4.6"],
        "minimax" => &["MiniMax-M4", "MiniMax-M3", "MiniMax-M2.5"],
        "kimi" => &[
            "kimi-for-coding",
            "kimi-for-coding-highspeed",
            "k3",
            "k3.1-pro",
            "kimi-k2.5",
        ],
        _ => &[],
    };
    models
        .iter()
        .map(|m| ModelInfo::new(provider, m))
        .collect()
}

pub async fn list_models(
    config: &Config,
    auth: &AuthStore,
    provider_filter: Option<&str>,
) -> Result<Vec<ModelInfo>, CoreError> {
    list_models_with_options(config, auth, provider_filter, false, false).await
}

pub async fn list_models_with_options(
    config: &Config,
    auth: &AuthStore,
    provider_filter: Option<&str>,
    use_cache: bool,
    force_refresh: bool,
) -> Result<Vec<ModelInfo>, CoreError> {
    let now = now_unix_secs();
    let mut cache = if use_cache {
        ModelsCache::load()
    } else {
        ModelsCache::default()
    };
    let mut cache_dirty = false;

    let cached_or_fetch = |cache: &ModelsCache, key: &str| -> Option<Vec<ModelInfo>> {
        if use_cache && !force_refresh {
            cache.get_fresh(key, now)
        } else {
            None
        }
    };

    let client = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(5))
        .build()
        .map_err(|e| CoreError::Network(format!("failed to initialize HTTP client: {e}")))?;

    let include = |name: &str| provider_filter.is_none_or(|f| f == name);
    type ModelFetchTask<'a> = Pin<Box<dyn Future<Output = (String, Vec<ModelInfo>, bool)> + 'a>>;
    let mut tasks: Vec<ModelFetchTask<'_>> = Vec::new();

    if include("codex") && auth.providers.contains_key("codex") {
        let key = "codex".to_string();
        if let Some(hit) = cached_or_fetch(&cache, &key) {
            tasks.push(Box::pin(async move { (key, hit, false) }));
        } else {
            let client_ref = &client;
            tasks.push(Box::pin(async move {
                let fetched = match resolve_codex_endpoint().await {
                    Ok(ep) => fetch_codex_models(client_ref, &ep).await.ok(),
                    Err(_) => None,
                };
                match fetched {
                    Some(models) if !models.is_empty() => (key, models, true),
                    _ => (key, static_codex_models(), false),
                }
            }));
        }
    }

    if include("copilot") && auth.providers.contains_key("copilot") {
        let key = "copilot".to_string();
        if let Some(hit) = cached_or_fetch(&cache, &key) {
            tasks.push(Box::pin(async move { (key, hit, false) }));
        } else {
            let client_ref = &client;
            tasks.push(Box::pin(async move {
                let fetched = match resolve_copilot_endpoint(None).await {
                    Ok(ep) => fetch_copilot_models(client_ref, &ep).await.ok(),
                    Err(_) => None,
                };
                match fetched {
                    Some(models) if !models.is_empty() => (key, models, true),
                    _ => (key, static_copilot_models(), false),
                }
            }));
        }
    }

    if include("xai") && auth.providers.contains_key("xai") {
        let base = xai_api_base();
        let key = format!("xai@{base}");
        if let Some(hit) = cached_or_fetch(&cache, &key) {
            tasks.push(Box::pin(async move { (key, hit, false) }));
        } else {
            let client_ref = &client;
            tasks.push(Box::pin(async move {
                let fetched = match resolve_xai_endpoint().await {
                    Ok(ep) => fetch_openai_models(
                        client_ref,
                        &ep.base_url,
                        ep.bearer_token.as_deref(),
                        "xai",
                    )
                    .await
                    .ok(),
                    Err(_) => None,
                };
                match fetched {
                    Some(models) if !models.is_empty() => (key, models, true),
                    _ => (key, static_xai_models(), false),
                }
            }));
        }
    }

    if include("meta") && auth.providers.contains_key("meta") {
        let base = meta_api_base();
        let key = format!("meta@{base}");
        if let Some(hit) = cached_or_fetch(&cache, &key) {
            tasks.push(Box::pin(async move { (key, hit, false) }));
        } else {
            let client_ref = &client;
            tasks.push(Box::pin(async move {
                let fetched = match resolve_meta_endpoint().await {
                    Ok(ep) => fetch_openai_models(
                        client_ref,
                        &ep.base_url,
                        ep.bearer_token.as_deref(),
                        "meta",
                    )
                    .await
                    .ok(),
                    Err(_) => None,
                };
                match fetched {
                    Some(models) if !models.is_empty() => (key, models, true),
                    _ => (key, static_meta_models(), false),
                }
            }));
        }
    }

    if include("openrouter") {
        let api_key = auth.get_api_key("openrouter").or_else(|| {
            std::env::var("OPENROUTER_API_KEY")
                .ok()
                .filter(|s| !s.trim().is_empty())
        });
        if let Some(api_key) = api_key {
            let base = std::env::var("MU_OPENROUTER_BASE_URL")
                .unwrap_or_else(|_| "https://openrouter.ai/api/v1".to_string());
            let cache_key = format!("openrouter@{base}");
            if let Some(hit) = cached_or_fetch(&cache, &cache_key) {
                tasks.push(Box::pin(async move { (cache_key, hit, false) }));
            } else {
                let client_ref = &client;
                tasks.push(Box::pin(async move {
                    let models = fetch_openai_models(client_ref, &base, Some(&api_key), "openrouter")
                        .await
                        .unwrap_or_default();
                    let should_cache = !models.is_empty();
                    (cache_key, models, should_cache)
                }));
            }
        }
    }

    if include("opencode-go") && !config.providers.contains_key("opencode-go") {
        let api_key = auth.get_api_key("opencode-go").or_else(|| {
            std::env::var("OPENCODE_API_KEY")
                .ok()
                .filter(|s| !s.trim().is_empty())
        });
        if let Some(api_key) = api_key {
            let base = format!("{}/v1", opencode_go_base_url());
            let cache_key = format!("opencode-go@{base}");
            if let Some(hit) = cached_or_fetch(&cache, &cache_key) {
                tasks.push(Box::pin(async move { (cache_key, hit, false) }));
            } else {
                let client_ref = &client;
                tasks.push(Box::pin(async move {
                    let fetched =
                        fetch_openai_models(client_ref, &base, Some(&api_key), "opencode-go")
                            .await
                            .ok();
                    match fetched {
                        Some(models) if !models.is_empty() => (cache_key, models, true),
                        _ => (cache_key, static_opencode_go_models(), false),
                    }
                }));
            }
        }
    }

    for spec in BUILTIN_CODING_PLANS {
        if !include(spec.name) || config.providers.contains_key(spec.name) {
            continue;
        }
        if spec.name == "kimi"
            && matches!(
                auth.providers.get("kimi"),
                Some(crate::auth::AuthEntry::Oauth { .. })
            )
        {
            let base = kimi_oauth_api_base();
            let cache_key = format!("kimi-oauth@{base}");
            if let Some(hit) = cached_or_fetch(&cache, &cache_key) {
                tasks.push(Box::pin(async move { (cache_key, hit, false) }));
            } else {
                let client_ref = &client;
                tasks.push(Box::pin(async move {
                    let fetched = match resolve_kimi_oauth_endpoint().await {
                        Ok(ep) => fetch_openai_models(
                            client_ref,
                            &ep.base_url,
                            ep.bearer_token.as_deref(),
                            "kimi",
                        )
                        .await
                        .ok(),
                        Err(_) => None,
                    };
                    match fetched {
                        Some(models) if !models.is_empty() => (cache_key, models, true),
                        _ => (cache_key, static_coding_plan_models("kimi"), false),
                    }
                }));
            }
            continue;
        }
        let has_key = auth.get_api_key(spec.name).is_some()
            || std::env::var(spec.api_key_env)
                .ok()
                .is_some_and(|s| !s.trim().is_empty());
        if !has_key {
            continue;
        }
        let base = std::env::var(spec.base_url_env)
            .ok()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| spec.default_base_url.to_string());
        let api_key = auth.get_api_key(spec.name).or_else(|| {
            std::env::var(spec.api_key_env)
                .ok()
                .filter(|s| !s.trim().is_empty())
        });
        let cache_key = format!("{}@{base}", spec.name);
        if let Some(hit) = cached_or_fetch(&cache, &cache_key) {
            tasks.push(Box::pin(async move { (cache_key, hit, false) }));
        } else {
            let client_ref = &client;
            let provider_name = spec.name;
            let wire = spec.wire;
            tasks.push(Box::pin(async move {
                let fetched = if wire == crate::provider::WireKind::OpenaiChatCompletions {
                    fetch_openai_models(client_ref, &base, api_key.as_deref(), provider_name)
                        .await
                        .ok()
                } else {
                    None
                };
                match fetched {
                    Some(models) if !models.is_empty() => (cache_key, models, true),
                    _ => (cache_key, static_coding_plan_models(provider_name), false),
                }
            }));
        }
    }

    for (name, p) in &config.providers {
        if !include(name) {
            continue;
        }
        let cache_key = format!("custom:{name}@{}", p.base_url);
        if let Some(hit) = cached_or_fetch(&cache, &cache_key) {
            tasks.push(Box::pin(async move { (cache_key, hit, false) }));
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
            let models =
                fetch_openai_models(client_ref, base_url, key.as_deref(), provider_name)
                    .await
                    .unwrap_or_default();
            let should_cache = !models.is_empty();
            (cache_key, models, should_cache)
        }));
    }

    let mut out = Vec::new();
    for (cache_key, batch, should_cache) in join_all(tasks).await {
        if use_cache && should_cache {
            cache.providers.insert(
                cache_key,
                ModelsCacheEntry {
                    fetched_at: now,
                    models: batch.clone(),
                },
            );
            cache_dirty = true;
        }
        out.extend(batch);
    }

    if cache_dirty {
        cache.save();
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
