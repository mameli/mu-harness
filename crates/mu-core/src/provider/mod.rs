pub mod chat_completions;
pub mod responses;

use crate::error::CoreError;
use crate::events::Event;
use crate::types::{Message, ReasoningLevel, ToolCallData, ToolDefinition, Usage};
use serde::{Deserialize, Serialize};
use tokio::sync::mpsc;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum WireKind {
    OpenaiChatCompletions,
    OpenaiResponses,
}

#[derive(Debug, Clone)]
pub struct EndpointConfig {
    pub provider_name: String,
    pub base_url: String,
    pub wire: WireKind,
    pub bearer_token: Option<String>,
    pub extra_headers: Vec<(String, String)>,
    pub is_openrouter: bool,
}

#[derive(Debug, Clone, Copy)]
pub struct CompletionRequest<'a> {
    pub model: &'a str,
    pub messages: &'a [Message],
    pub tools: &'a [ToolDefinition],
    pub reasoning: Option<ReasoningLevel>,
}

#[derive(Debug, Clone)]
pub struct TurnOutput {
    pub text: String,
    pub reasoning_content: Option<String>,
    pub tool_calls: Vec<ToolCallData>,
    pub finish_reason: String,
    pub usage: Usage,
}

pub async fn stream_completion(
    client: &reqwest::Client,
    endpoint: &EndpointConfig,
    request: &CompletionRequest<'_>,
    events: &mpsc::UnboundedSender<Event>,
) -> Result<TurnOutput, CoreError> {
    match endpoint.wire {
        WireKind::OpenaiChatCompletions => {
            chat_completions::stream_chat_completions(client, endpoint, request, events).await
        }
        WireKind::OpenaiResponses => {
            responses::stream_responses(client, endpoint, request, events).await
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
    })
}
