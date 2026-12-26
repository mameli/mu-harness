pub mod anthropic_messages;
pub mod chat_completions;
pub mod responses;

use crate::error::CoreError;
use crate::events::Event;
use crate::types::{
    JsonSchemaFormat, Message, ReasoningLevel, ToolCallData, ToolDefinition, Usage,
};
use serde::{Deserialize, Serialize};
use std::sync::OnceLock;
use std::time::Duration;
use tokio::sync::mpsc;

const CONNECT_TIMEOUT_SECS: u64 = 15;

/// Process-wide HTTP client sharing TLS root store and HTTP/1.1+2 connection pool.
pub(crate) fn shared_http_client() -> Result<&'static reqwest::Client, CoreError> {
    static CLIENT: OnceLock<Result<reqwest::Client, String>> = OnceLock::new();
    CLIENT
        .get_or_init(|| {
            reqwest::Client::builder()
                .connect_timeout(Duration::from_secs(CONNECT_TIMEOUT_SECS))
                .build()
                .map_err(|e| format!("failed to initialize HTTP client: {e}"))
        })
        .as_ref()
        .map_err(|e| CoreError::Network(e.clone()))
}

/// Shared SSE line extractor with a zero-copy fast path when `buffer` is empty.
pub(crate) fn feed_sse_lines<F>(
    buffer: &mut Vec<u8>,
    chunk: &[u8],
    mut on_line: F,
) -> Result<(), AttemptError>
where
    F: FnMut(&str) -> Result<(), AttemptError>,
{
    fn emit_line<F>(raw: &[u8], on_line: &mut F) -> Result<(), AttemptError>
    where
        F: FnMut(&str) -> Result<(), AttemptError>,
    {
        let trimmed = raw.strip_suffix(b"\r").unwrap_or(raw);
        let line = std::str::from_utf8(trimmed).map_err(|e| {
            AttemptError::fatal(CoreError::Provider(format!(
                "invalid UTF-8 in SSE stream: {e}"
            )))
        })?;
        on_line(line)
    }

    if buffer.is_empty() {
        let mut start = 0;
        while let Some(rel_nl) = chunk[start..].iter().position(|&b| b == b'\n') {
            let nl = start + rel_nl;
            emit_line(&chunk[start..nl], &mut on_line)?;
            start = nl + 1;
        }
        if start < chunk.len() {
            buffer.extend_from_slice(&chunk[start..]);
        }
        return Ok(());
    }

    buffer.extend_from_slice(chunk);
    let mut start = 0;
    while let Some(rel_nl) = buffer[start..].iter().position(|&b| b == b'\n') {
        let nl = start + rel_nl;
        emit_line(&buffer[start..nl], &mut on_line)?;
        start = nl + 1;
    }
    if start > 0 {
        buffer.drain(..start);
    }
    Ok(())
}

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
    pub response_model: Option<String>,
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

pub(crate) fn retry_backoff(attempt: u32, retry_after: Option<Duration>) -> Duration {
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

pub const OPENCODE_GO_DEFAULT_BASE: &str = "https://opencode.ai/inference/go";

pub fn opencode_go_base_url() -> String {
    std::env::var("MU_OPENCODE_GO_BASE_URL")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .map(|s| s.trim_end_matches('/').to_string())
        .unwrap_or_else(|| OPENCODE_GO_DEFAULT_BASE.to_string())
}

pub fn opencode_go_wire_for_model(model: &str) -> (WireKind, &'static str) {
    let m = model.trim().to_ascii_lowercase();
    if m.starts_with("claude-")
        || matches!(
            m.as_str(),
            "minimax-m3"
                | "minimax-m4"
                | "qwen3.7-plus"
                | "qwen3.8-flash"
                | "qwen3.8-max"
                | "qwen4-max"
        )
    {
        (WireKind::AnthropicMessages, "/anthropic")
    } else if m.starts_with("gpt-5")
        || m.starts_with("gpt-6")
        || m.starts_with("grok-")
        || m.starts_with("muse-")
        || m.starts_with("subq-")
    {
        (WireKind::OpenaiResponses, "/openai/v1")
    } else {
        (WireKind::OpenaiChatCompletions, "/openai/v1")
    }
}

pub fn generate_opencode_session_id() -> String {
    let mut buf = [0u8; 16];
    let _ = getrandom::getrandom(&mut buf);
    let mut hex = String::with_capacity(buf.len() * 2);
    for b in buf {
        hex.push_str(&format!("{b:02x}"));
    }
    format!("ses_{hex}")
}

pub fn attach_opencode_session(endpoint: &mut EndpointConfig, session_id: &str) {
    if endpoint.provider_name != "opencode-go" {
        return;
    }
    let trimmed = session_id.trim();
    if trimmed.is_empty() {
        return;
    }
    endpoint
        .extra_headers
        .retain(|(k, _)| !k.eq_ignore_ascii_case("x-opencode-session"));
    endpoint
        .extra_headers
        .push(("x-opencode-session".to_string(), trimmed.to_string()));
}

pub fn resolve_builtin_opencode_go_endpoint(
    stored_api_key: Option<String>,
    model: &str,
) -> Result<EndpointConfig, CoreError> {
    let api_key = stored_api_key
        .or_else(|| {
            std::env::var("OPENCODE_API_KEY")
                .ok()
                .filter(|s| !s.trim().is_empty())
        })
        .ok_or_else(|| {
            CoreError::Auth(
                "missing OpenCode Go API key (set OPENCODE_API_KEY or run `mu auth login opencode-go`)"
                    .to_string(),
            )
        })?;

    let (wire, suffix) = opencode_go_wire_for_model(model);
    let base_url = format!("{}{suffix}", opencode_go_base_url());

    Ok(EndpointConfig {
        provider_name: "opencode-go".to_string(),
        base_url,
        wire,
        bearer_token: Some(api_key),
        extra_headers: Vec::new(),
        is_openrouter: false,
        reasoning_dialect: ReasoningDialect::Auto,
    })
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
