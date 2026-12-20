pub mod anthropic_messages;
pub mod chat_completions;
pub mod responses;

use crate::error::CoreError;
use crate::events::Event;
use crate::types::{
    JsonSchemaFormat, Message, ReasoningLevel, ToolCallData, ToolDefinition, Usage,
};
use serde::{Deserialize, Serialize};
use std::time::Duration;
use tokio::sync::mpsc;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum WireKind {
    OpenaiChatCompletions,
    OpenaiResponses,
    AnthropicMessages,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ReasoningDialect {
    #[default]
    Auto,
    ReasoningEffort,
    ReasoningObject,
}

impl ReasoningDialect {
    pub fn is_default(&self) -> bool {
        matches!(self, Self::Auto)
    }
}

#[derive(Debug, Clone)]
pub struct EndpointConfig {
    pub provider_name: String,
    pub base_url: String,
    pub wire: WireKind,
    pub bearer_token: Option<String>,
    pub extra_headers: Vec<(String, String)>,
    pub is_openrouter: bool,
    pub reasoning_dialect: ReasoningDialect,
}

#[derive(Debug, Clone, Copy)]
pub struct CompletionRequest<'a> {
    pub model: &'a str,
    pub messages: &'a [Message],
    pub tools: &'a [ToolDefinition],
    pub reasoning: Option<ReasoningLevel>,
    pub json_schema: Option<&'a JsonSchemaFormat>,
    pub max_tokens: Option<u32>,
    pub temperature: Option<f64>,
    pub request_timeout: Duration,
    pub max_retries: u32,
}

#[derive(Debug, Clone)]
pub struct TurnOutput {
    pub text: String,
    pub reasoning_content: Option<String>,
    pub tool_calls: Vec<ToolCallData>,
    pub finish_reason: String,
    pub usage: Usage,
}

pub(crate) struct AttemptError {
    pub error: CoreError,
    pub retryable: bool,
    pub retry_after: Option<Duration>,
}

impl AttemptError {
    pub(crate) fn fatal(error: CoreError) -> Self {
        Self {
            error,
            retryable: false,
            retry_after: None,
        }
    }

    pub(crate) fn retryable(error: CoreError, retry_after: Option<Duration>) -> Self {
        Self {
            error,
            retryable: true,
            retry_after,
        }
    }
}

pub(crate) fn is_retryable_status(status: u16) -> bool {
    matches!(status, 408 | 429 | 500 | 502 | 503 | 504 | 529)
}

pub(crate) fn parse_retry_after(headers: &reqwest::header::HeaderMap) -> Option<Duration> {
    let raw = headers.get("retry-after")?.to_str().ok()?.trim();
    let secs = raw.parse::<u64>().ok()?;
    Some(Duration::from_secs(secs.min(60)))
}

fn retry_backoff(attempt: u32, retry_after: Option<Duration>) -> Duration {
    let base_ms: u64 = std::env::var("MU_RETRY_BASE_MS")
        .ok()
        .and_then(|s| s.parse::<u64>().ok())
        .unwrap_or(500);
    if let Some(ra) = retry_after {
        // Respect Retry-After unless test override MU_RETRY_BASE_MS is explicitly tiny
        if base_ms == 0 {
            return Duration::from_millis(0);
        }
        return ra;
    }
    let exp = base_ms.saturating_mul(1u64 << attempt.min(5)).min(16_000);
    let jitter = if exp == 0 {
        0
    } else {
        let mut buf = [0u8; 2];
        let _ = getrandom::getrandom(&mut buf);
        let rand_val = u16::from_le_bytes(buf) as u64;
        rand_val % (exp / 4 + 1)
    };
    Duration::from_millis(exp.saturating_add(jitter))
}

pub async fn stream_completion(
    client: &reqwest::Client,
    endpoint: &EndpointConfig,
    request: &CompletionRequest<'_>,
    events: &mpsc::UnboundedSender<Event>,
) -> Result<TurnOutput, CoreError> {
    let mut attempt: u32 = 0;
    loop {
        let res = match endpoint.wire {
            WireKind::OpenaiChatCompletions => {
                chat_completions::stream_chat_completions(client, endpoint, request, events).await
            }
            WireKind::OpenaiResponses => {
                responses::stream_responses(client, endpoint, request, events).await
            }
            WireKind::AnthropicMessages => {
                anthropic_messages::stream_anthropic_messages(client, endpoint, request, events)
                    .await
            }
        };

        match res {
            Ok(out) => return Ok(out),
            Err(err) if err.retryable && attempt < request.max_retries => {
                let delay = retry_backoff(attempt, err.retry_after);
                if !delay.is_zero() {
                    tokio::time::sleep(delay).await;
                }
                attempt += 1;
            }
            Err(err) => return Err(err.error),
        }
    }
}

pub fn resolve_builtin_openrouter_endpoint(
    stored_api_key: Option<String>,
) -> Result<EndpointConfig, CoreError> {
    let base_url = std::env::var("MU_OPENROUTER_BASE_URL")
        .unwrap_or_else(|_| "https://openrouter.ai/api/v1".to_string());
    let api_key = stored_api_key
        .or_else(|| {
            std::env::var("OPENROUTER_API_KEY")
                .ok()
                .filter(|s| !s.trim().is_empty())
        })
        .ok_or_else(|| {
            CoreError::Auth(
                "missing OpenRouter API key (set OPENROUTER_API_KEY or run `mu auth login openrouter`)"
                    .to_string(),
            )
        })?;

    Ok(EndpointConfig {
        provider_name: "openrouter".to_string(),
        base_url,
        wire: WireKind::OpenaiChatCompletions,
        bearer_token: Some(api_key),
        extra_headers: Vec::new(),
        is_openrouter: true,
        reasoning_dialect: ReasoningDialect::ReasoningObject,
    })
}

pub struct BuiltinCodingPlanProvider {
    pub name: &'static str,
    pub base_url_env: &'static str,
    pub default_base_url: &'static str,
    pub api_key_env: &'static str,
    pub wire: WireKind,
    pub display_name: &'static str,
}

pub const BUILTIN_CODING_PLANS: &[BuiltinCodingPlanProvider] = &[
    BuiltinCodingPlanProvider {
        name: "zai",
        base_url_env: "MU_ZAI_BASE_URL",
        default_base_url: "https://api.z.ai/api/coding/paas/v4",
        api_key_env: "ZAI_API_KEY",
        wire: WireKind::OpenaiChatCompletions,
        display_name: "Z.ai Coding Plan",
    },
    BuiltinCodingPlanProvider {
        name: "minimax",
        base_url_env: "MU_MINIMAX_BASE_URL",
        default_base_url: "https://api.minimax.io/anthropic",
        api_key_env: "MINIMAX_API_KEY",
        wire: WireKind::AnthropicMessages,
        display_name: "MiniMax Coding Plan",
    },
    BuiltinCodingPlanProvider {
        name: "kimi",
        base_url_env: "MU_KIMI_BASE_URL",
        default_base_url: "https://api.kimi.com/coding",
        api_key_env: "KIMI_API_KEY",
        wire: WireKind::AnthropicMessages,
        display_name: "Kimi Code",
    },
];

pub fn find_builtin_coding_plan(name: &str) -> Option<&'static BuiltinCodingPlanProvider> {
    BUILTIN_CODING_PLANS.iter().find(|p| p.name == name)
}

pub fn resolve_builtin_coding_plan_endpoint(
    name: &str,
    stored_api_key: Option<String>,
) -> Result<Option<EndpointConfig>, CoreError> {
    let Some(spec) = find_builtin_coding_plan(name) else {
        return Ok(None);
    };
    let base_url = std::env::var(spec.base_url_env)
        .ok()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| spec.default_base_url.to_string());
    let api_key = stored_api_key
        .or_else(|| {
            std::env::var(spec.api_key_env)
                .ok()
                .filter(|s| !s.trim().is_empty())
        })
        .ok_or_else(|| {
            CoreError::Auth(format!(
                "missing {} API key (set {} or run `mu auth login {}`)",
                spec.display_name, spec.api_key_env, spec.name
            ))
        })?;

    Ok(Some(EndpointConfig {
        provider_name: spec.name.to_string(),
        base_url,
        wire: spec.wire,
        bearer_token: Some(api_key),
        extra_headers: Vec::new(),
        is_openrouter: false,
        reasoning_dialect: ReasoningDialect::Auto,
    }))
}
