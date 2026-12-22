use crate::error::CoreError;
use crate::events::Event;
use crate::provider::{
    AttemptError, CompletionRequest, EndpointConfig, TurnOutput, is_retryable_status,
    parse_retry_after,
};
use crate::types::{ReasoningLevel, Role, ToolCallData, Usage};
use futures_util::StreamExt;
use serde::Serialize;
use serde_json::{Value, json};
use std::collections::BTreeMap;
use tokio::sync::mpsc;

const DEFAULT_ANTHROPIC_MAX_TOKENS: u32 = 8192;
const ANTHROPIC_VERSION: &str = "2023-06-01";

#[derive(Serialize)]
struct AnthropicBody<'a> {
    model: &'a str,
    max_tokens: u32,
    stream: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    system: Option<&'a str>,
    messages: Vec<AnthropicMessage<'a>>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    tools: Vec<AnthropicTool<'a>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    thinking: Option<AnthropicThinking>,
    #[serde(skip_serializing_if = "Option::is_none")]
    temperature: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    output_config: Option<AnthropicOutputConfig<'a>>,
}

#[derive(Serialize)]
struct AnthropicThinking {
    r#type: &'static str,
    budget_tokens: u32,
}

#[derive(Serialize)]
struct AnthropicOutputConfig<'a> {
    format: AnthropicJsonSchemaFormat<'a>,
}

#[derive(Serialize)]
struct AnthropicJsonSchemaFormat<'a> {
    r#type: &'static str,
    schema: &'a Value,
}

#[derive(Serialize)]
struct AnthropicTool<'a> {
    name: &'a str,
    description: &'a str,
    input_schema: &'a Value,
}

#[derive(Serialize)]
struct AnthropicMessage<'a> {
    role: &'static str,
    content: Vec<AnthropicBlock<'a>>,
}

#[derive(Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum AnthropicBlock<'a> {
    Text {
        text: &'a str,
    },
    Image {
        source: AnthropicImageSource<'a>,
    },
    ToolUse {
        id: &'a str,
        name: &'a str,
        input: &'a Value,
    },
    ToolResult {
        tool_use_id: &'a str,
        content: &'a str,
    },
}

#[derive(Serialize)]
struct AnthropicImageSource<'a> {
    r#type: &'static str,
    media_type: &'a str,
    data: &'a str,
}

#[derive(Default)]
struct PendingToolUse {
    id: String,
    name: String,
    arguments_raw: String,
}

fn messages_url(base_url: &str) -> String {
    let trimmed = base_url.trim_end_matches('/');
    if trimmed.ends_with("/v1") {
        format!("{trimmed}/messages")
    } else {
        format!("{trimmed}/v1/messages")
    }
}

fn parse_data_url<'a>(data_url: &'a str, fallback_mime: &'a str) -> (&'a str, &'a str) {
    if let Some(rest) = data_url.strip_prefix("data:")
        && let Some((meta, payload)) = rest.split_once(',')
    {
        let mime = meta.strip_suffix(";base64").unwrap_or(meta);
        if !mime.is_empty() {
            return (mime, payload);
        }
        return (fallback_mime, payload);
    }
    (fallback_mime, data_url)
}

fn thinking_budget(level: ReasoningLevel) -> Option<u32> {
    match level {
        ReasoningLevel::Off => None,
        ReasoningLevel::Low => Some(2048),
        ReasoningLevel::Medium => Some(8192),
        ReasoningLevel::High => Some(16384),
    }
}

fn has_header_ci(headers: &[(String, String)], name: &str) -> bool {
    headers.iter().any(|(k, _)| k.eq_ignore_ascii_case(name))
}

fn push_message<'a>(
    out: &mut Vec<AnthropicMessage<'a>>,
    role: &'static str,
    mut blocks: Vec<AnthropicBlock<'a>>,
) {
    if blocks.is_empty() {
        return;
    }
    if let Some(last) = out.last_mut()
        && last.role == role
    {
        last.content.append(&mut blocks);
    } else {
        out.push(AnthropicMessage {
            role,
            content: blocks,
        });
    }
}

pub(crate) async fn stream_anthropic_messages(
    client: &reqwest::Client,
    endpoint: &EndpointConfig,
    request: &CompletionRequest<'_>,
    events: &mpsc::UnboundedSender<Event>,
) -> Result<TurnOutput, AttemptError> {
    let url = messages_url(&endpoint.base_url);

    let mut system_parts: Vec<&str> = Vec::new();
    let mut messages: Vec<AnthropicMessage<'_>> = Vec::with_capacity(request.messages.len());

    for msg in request.messages {
        match msg.role {
            Role::System => {
                if !msg.content.is_empty() {
                    system_parts.push(&msg.content);
                }
            }
            Role::User => {
                let mut blocks = Vec::with_capacity(msg.images.len() + 1);
                if !msg.content.is_empty() || msg.images.is_empty() {
                    blocks.push(AnthropicBlock::Text { text: &msg.content });
                }
                for img in &msg.images {
                    let (media_type, data) = parse_data_url(&img.data_url, &img.mime_type);
                    blocks.push(AnthropicBlock::Image {
                        source: AnthropicImageSource {
                            r#type: "base64",
                            media_type,
                            data,
                        },
                    });
                }
                push_message(&mut messages, "user", blocks);
            }
            Role::Assistant => {
                let mut blocks = Vec::with_capacity(msg.tool_calls.len() + 1);
                if !msg.content.is_empty() {
                    blocks.push(AnthropicBlock::Text { text: &msg.content });
                }
                for tc in &msg.tool_calls {
                    blocks.push(AnthropicBlock::ToolUse {
                        id: &tc.id,
                        name: &tc.name,
                        input: &tc.arguments,
                    });
                }
                push_message(&mut messages, "assistant", blocks);
            }
            Role::Tool => {
                let block = AnthropicBlock::ToolResult {
                    tool_use_id: msg.tool_call_id.as_deref().unwrap_or(""),
                    content: &msg.content,
                };
                push_message(&mut messages, "user", vec![block]);
            }
        }
    }

    let system_owned = if system_parts.is_empty() {
        None
    } else {
        Some(system_parts.join("\n\n"))
    };

    let tools: Vec<AnthropicTool<'_>> = request
        .tools
        .iter()
        .map(|t| AnthropicTool {
            name: &t.name,
            description: &t.description,
            input_schema: &t.parameters,
        })
        .collect();

    let requested_budget = request.reasoning.and_then(thinking_budget);
    let (max_tokens, thinking) = match (request.max_tokens, requested_budget) {
        (Some(mt), Some(budget)) if mt > 1024 => {
            let safe_budget = budget.min(mt - 1);
            (
                mt,
                Some(AnthropicThinking {
                    r#type: "enabled",
                    budget_tokens: safe_budget,
                }),
            )
        }
        (Some(mt), _) => (mt, None),
        (None, Some(budget)) => (
            DEFAULT_ANTHROPIC_MAX_TOKENS.max(budget + 1024),
            Some(AnthropicThinking {
                r#type: "enabled",
                budget_tokens: budget,
            }),
        ),
        (None, None) => (DEFAULT_ANTHROPIC_MAX_TOKENS, None),
    };

    // Anthropic rejects non-1.0 temperature when extended thinking is enabled.
    let temperature = if thinking.is_some() {
        None
    } else {
        request.temperature
    };

    let output_config = request.json_schema.map(|js| AnthropicOutputConfig {
        format: AnthropicJsonSchemaFormat {
            r#type: "json_schema",
            schema: &js.schema,
        },
    });

    let body = AnthropicBody {
        model: request.model,
        max_tokens,
        stream: true,
        system: system_owned.as_deref(),
        messages,
        tools,
        thinking,
        temperature,
        output_config,
    };

    let mut req_builder = client.post(&url).json(&body);
    if !has_header_ci(&endpoint.extra_headers, "anthropic-version") {
        req_builder = req_builder.header("anthropic-version", ANTHROPIC_VERSION);
    }
    if let Some(token) = &endpoint.bearer_token
        && !has_header_ci(&endpoint.extra_headers, "authorization")
        && !has_header_ci(&endpoint.extra_headers, "x-api-key")
    {
        if endpoint.provider_name == "anthropic"
            || endpoint.base_url.contains("api.anthropic.com")
        {
            req_builder = req_builder.header("x-api-key", token);
        } else {
            req_builder = req_builder.bearer_auth(token);
        }
    }
    for (k, v) in &endpoint.extra_headers {
        req_builder = req_builder.header(k, v);
    }

    let response = match tokio::time::timeout(request.request_timeout, req_builder.send()).await {
        Ok(Ok(resp)) => resp,
        Ok(Err(e)) => {
            return Err(AttemptError::retryable(
                CoreError::Network(format!("request failed: {e}")),
                None,
            ));
        }
        Err(_) => {
            return Err(AttemptError::retryable(
                CoreError::Network(format!(
                    "request timed out after {}s",
                    request.request_timeout.as_secs()
                )),
                None,
            ));
        }
    };

    let status = response.status();
    if !status.is_success() {
        let code = status.as_u16();
        let retry_after = parse_retry_after(response.headers());
        let raw = tokio::time::timeout(request.request_timeout, response.text())
            .await
            .ok()
            .and_then(Result::ok)
            .unwrap_or_default();
        let reason = extract_error_message(&raw)
            .unwrap_or_else(|| format!("HTTP {} from {}", code, endpoint.provider_name));
        let err = if code == 401 || code == 403 {
            CoreError::Auth(reason)
        } else {
            CoreError::Provider(reason)
        };
        return if is_retryable_status(code) {
            Err(AttemptError::retryable(err, retry_after))
        } else {
            Err(AttemptError::fatal(err))
        };
    }

    let mut text = String::new();
    let mut reasoning_content = String::new();
    let mut pending_tools: BTreeMap<usize, PendingToolUse> = BTreeMap::new();
    let mut finish_reason = "stop".to_string();
    let mut response_model: Option<String> = None;
    let mut usage = Usage::default();
    let mut emitted_any_event = false;

    let mut stream = response.bytes_stream();
    let mut buffer: Vec<u8> = Vec::new();
    let mut current_event: Option<String> = None;

    loop {
        let next_chunk = match tokio::time::timeout(request.request_timeout, stream.next()).await {
            Ok(Some(chunk)) => chunk,
            Ok(None) => break,
            Err(_) => {
                let err = CoreError::Network(format!(
                    "stream timed out after {}s of inactivity",
                    request.request_timeout.as_secs()
                ));
                return if emitted_any_event {
                    Err(AttemptError::fatal(err))
                } else {
                    Err(AttemptError::retryable(err, None))
                };
            }
        };

        let bytes = match next_chunk {
            Ok(b) => b,
            Err(e) => {
                let err = CoreError::Network(format!("stream read error: {e}"));
                return if emitted_any_event {
                    Err(AttemptError::fatal(err))
                } else {
                    Err(AttemptError::retryable(err, None))
                };
            }
        };
        buffer.extend_from_slice(&bytes);

        let mut start = 0;
        while let Some(rel_nl) = buffer[start..].iter().position(|&b| b == b'\n') {
            let nl = start + rel_nl;
            let raw_line = &buffer[start..nl];
            start = nl + 1;

            let line = std::str::from_utf8(raw_line)
                .map_err(|e| {
                    AttemptError::fatal(CoreError::Provider(format!(
                        "invalid UTF-8 in SSE stream: {e}"
                    )))
                })?
                .trim_end_matches('\r');

            if line.is_empty() {
                current_event = None;
                continue;
            }
            if line.starts_with(':') {
                continue;
            }
            if let Some(ev_name) = line.strip_prefix("event:") {
                current_event = Some(ev_name.trim().to_string());
                continue;
            }
            let Some(data) = line.strip_prefix("data:") else {
                continue;
            };
            let data = data.trim();
            if data == "[DONE]" {
                continue;
            }

            let parsed: Value = serde_json::from_str(data).map_err(|e| {
                AttemptError::fatal(CoreError::Provider(format!(
                    "malformed Anthropic SSE JSON: {e}"
                )))
            })?;

            let event_type = parsed
                .get("type")
                .and_then(Value::as_str)
                .or(current_event.as_deref())
                .unwrap_or("");

            match event_type {
                "message_start" => {
                    if let Some(msg) = parsed.get("message") {
                        if let Some(m) = msg.get("model").and_then(Value::as_str)
                            && !m.is_empty()
                        {
                            response_model = Some(m.to_string());
                        }
                        if let Some(u) = msg.get("usage") {
                            if let Some(it) = u.get("input_tokens").and_then(Value::as_u64) {
                                usage.input_tokens = it;
                            }
                            if let Some(cached) =
                                u.get("cache_read_input_tokens").and_then(Value::as_u64)
                            {
                                usage.cached_tokens = cached;
                                usage.input_tokens = usage.input_tokens.saturating_add(cached);
                            }
                            if let Some(ot) = u.get("output_tokens").and_then(Value::as_u64) {
                                usage.output_tokens = ot;
                            }
                        }
                    }
                }
                "content_block_start" => {
                    let index = parsed.get("index").and_then(Value::as_u64).unwrap_or(0) as usize;
                    if let Some(block) = parsed.get("content_block") {
                        match block.get("type").and_then(Value::as_str) {
                            Some("tool_use") => {
                                let id = block
                                    .get("id")
                                    .and_then(Value::as_str)
                                    .unwrap_or("")
                                    .to_string();
                                let name = block
                                    .get("name")
                                    .and_then(Value::as_str)
                                    .unwrap_or("")
                                    .to_string();
                                let entry = pending_tools.entry(index).or_default();
                                if !id.is_empty() {
                                    entry.id = id;
                                }
                                if !name.is_empty() {
                                    entry.name = name;
                                }
                            }
                            Some("text") => {
                                if let Some(t) = block.get("text").and_then(Value::as_str)
                                    && !t.is_empty()
                                {
                                    text.push_str(t);
                                    emitted_any_event = true;
                                    let _ = events.send(Event::TextDelta {
                                        text: t.to_string(),
                                    });
                                }
                            }
                            Some("thinking") => {
                                if let Some(t) = block.get("thinking").and_then(Value::as_str)
                                    && !t.is_empty()
                                {
                                    reasoning_content.push_str(t);
                                    emitted_any_event = true;
                                    let _ = events.send(Event::ReasoningDelta {
                                        text: t.to_string(),
                                    });
                                }
                            }
                            _ => {}
                        }
                    }
                }
                "content_block_delta" => {
                    let index = parsed.get("index").and_then(Value::as_u64).unwrap_or(0) as usize;
                    if let Some(delta) = parsed.get("delta") {
                        match delta.get("type").and_then(Value::as_str) {
                            Some("text_delta") => {
                                if let Some(t) = delta.get("text").and_then(Value::as_str)
                                    && !t.is_empty()
                                {
                                    text.push_str(t);
                                    emitted_any_event = true;
                                    let _ = events.send(Event::TextDelta {
                                        text: t.to_string(),
                                    });
                                }
                            }
                            Some("thinking_delta") => {
                                if let Some(t) = delta.get("thinking").and_then(Value::as_str)
                                    && !t.is_empty()
                                {
                                    reasoning_content.push_str(t);
                                    emitted_any_event = true;
                                    let _ = events.send(Event::ReasoningDelta {
                                        text: t.to_string(),
                                    });
                                }
                            }
                            Some("input_json_delta") => {
                                if let Some(part) =
                                    delta.get("partial_json").and_then(Value::as_str)
                                {
                                    pending_tools
                                        .entry(index)
                                        .or_default()
                                        .arguments_raw
                                        .push_str(part);
                                }
                            }
                            _ => {}
                        }
                    }
                }
                "message_delta" => {
                    if let Some(sr) = parsed
                        .get("delta")
                        .and_then(|d| d.get("stop_reason"))
                        .and_then(Value::as_str)
                    {
                        finish_reason = match sr {
                            "end_turn" => "stop".to_string(),
                            "tool_use" => "tool_calls".to_string(),
                            "max_tokens" => "length".to_string(),
                            other => other.to_string(),
                        };
                    }
                    if let Some(u) = parsed.get("usage")
                        && let Some(ot) = u.get("output_tokens").and_then(Value::as_u64)
                    {
                        usage.output_tokens = ot;
                    }
                }
                "error" => {
                    let msg = parsed
                        .get("error")
                        .and_then(|e| e.get("message").or(Some(e)))
                        .and_then(Value::as_str)
                        .unwrap_or("provider stream error");
                    return Err(AttemptError::fatal(CoreError::Provider(msg.to_string())));
                }
                _ => {}
            }
        }
        if start > 0 {
            buffer.drain(..start);
        }
    }

    let mut tool_calls = Vec::with_capacity(pending_tools.len());
    for (idx, pending) in pending_tools {
        let id = if pending.id.is_empty() {
            format!("toolu_{idx}")
        } else {
            pending.id
        };
        let arguments = if pending.arguments_raw.trim().is_empty() {
            json!({})
        } else {
            serde_json::from_str(&pending.arguments_raw)
                .unwrap_or_else(|_| json!({ "_raw": pending.arguments_raw }))
        };
        tool_calls.push(ToolCallData {
            id,
            name: pending.name,
            arguments,
        });
    }

    if !tool_calls.is_empty() {
        finish_reason = "tool_calls".to_string();
    }

    Ok(TurnOutput {
        text,
        reasoning_content: if reasoning_content.is_empty() {
            None
        } else {
            Some(reasoning_content)
        },
        tool_calls,
        finish_reason,
        response_model,
        usage,
    })
}

fn extract_error_message(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    if let Ok(val) = serde_json::from_str::<Value>(trimmed)
        && let Some(msg) = val
            .get("error")
            .and_then(|e| e.get("message").or(Some(e)))
            .and_then(Value::as_str)
            .or_else(|| val.get("message").and_then(Value::as_str))
    {
        return Some(single_line(msg));
    }
    Some(single_line(trimmed))
}

fn single_line(s: &str) -> String {
    let collapsed: String = s.split_whitespace().collect::<Vec<_>>().join(" ");
    if collapsed.len() > 300 {
        format!("{}...", &collapsed[..300])
    } else {
        collapsed
    }
}
