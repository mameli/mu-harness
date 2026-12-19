use crate::error::CoreError;
use crate::events::Event;
use crate::provider::{CompletionRequest, EndpointConfig, TurnOutput};
use crate::types::{Message, Role, ToolCallData, Usage};
use futures_util::StreamExt;
use serde::Serialize;
use serde_json::{Value, json};
use std::collections::BTreeMap;
use tokio::sync::mpsc;

#[derive(Serialize)]
struct ChatCompletionsBody<'a> {
    model: &'a str,
    messages: Vec<WireMessage<'a>>,
    stream: bool,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    tools: Vec<WireTool<'a>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    reasoning: Option<OpenRouterReasoning>,
    #[serde(skip_serializing_if = "Option::is_none")]
    reasoning_effort: Option<&'static str>,
}

#[derive(Serialize)]
struct OpenRouterReasoning {
    effort: &'static str,
}

#[derive(Serialize)]
struct WireTool<'a> {
    r#type: &'static str,
    function: WireToolFunction<'a>,
}

#[derive(Serialize)]
struct WireToolFunction<'a> {
    name: &'a str,
    description: &'a str,
    parameters: &'a Value,
}

#[derive(Serialize)]
#[serde(untagged)]
enum WireMessage<'a> {
    Simple {
        role: &'static str,
        content: &'a str,
    },
    MultimodalUser {
        role: &'static str,
        content: Vec<WireUserPart<'a>>,
    },
    AssistantWithTools {
        role: &'static str,
        content: Option<&'a str>,
        #[serde(skip_serializing_if = "Option::is_none")]
        reasoning_content: Option<&'a str>,
        tool_calls: Vec<WireToolCall<'a>>,
    },
    Tool {
        role: &'static str,
        tool_call_id: &'a str,
        content: &'a str,
    },
}

#[derive(Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum WireUserPart<'a> {
    Text { text: &'a str },
    ImageUrl { image_url: WireImageUrl<'a> },
}

#[derive(Serialize)]
struct WireImageUrl<'a> {
    url: &'a str,
}

#[derive(Serialize)]
struct WireToolCall<'a> {
    id: &'a str,
    r#type: &'static str,
    function: WireToolCallFunction<'a>,
}

#[derive(Serialize)]
struct WireToolCallFunction<'a> {
    name: &'a str,
    arguments: String,
}

#[derive(Default)]
struct PendingToolCall {
    id: String,
    name: String,
    arguments_raw: String,
}

pub async fn stream_chat_completions(
    client: &reqwest::Client,
    endpoint: &EndpointConfig,
    request: &CompletionRequest<'_>,
    events: &mpsc::UnboundedSender<Event>,
) -> Result<TurnOutput, CoreError> {
    let url = format!(
        "{}/chat/completions",
        endpoint.base_url.trim_end_matches('/')
    );

    let messages: Vec<WireMessage<'_>> = request.messages.iter().map(borrow_message).collect();
    let tools: Vec<WireTool<'_>> = request
        .tools
        .iter()
        .map(|t| WireTool {
            r#type: "function",
            function: WireToolFunction {
                name: &t.name,
                description: &t.description,
                parameters: &t.parameters,
            },
        })
        .collect();

    let (reasoning, reasoning_effort) = match request.reasoning {
        Some(level) => {
            let effort = level.as_wire_effort();
            if endpoint.is_openrouter || endpoint.base_url.contains("openrouter.ai") {
                (Some(OpenRouterReasoning { effort }), None)
            } else {
                (None, Some(effort))
            }
        }
        None => (None, None),
    };

    let body = ChatCompletionsBody {
        model: request.model,
        messages,
        stream: true,
        tools,
        reasoning,
        reasoning_effort,
    };

    let mut req_builder = client.post(&url).json(&body);
    if let Some(token) = &endpoint.bearer_token {
        req_builder = req_builder.bearer_auth(token);
    }
    for (k, v) in &endpoint.extra_headers {
        req_builder = req_builder.header(k, v);
    }

    let response = req_builder
        .send()
        .await
        .map_err(|e| CoreError::Network(format!("request failed: {e}")))?;

    let status = response.status();
    if !status.is_success() {
        let raw = response.text().await.unwrap_or_default();
        let reason = extract_error_message(&raw)
            .unwrap_or_else(|| format!("HTTP {} from {}", status.as_u16(), endpoint.provider_name));
        return if status.as_u16() == 401 || status.as_u16() == 403 {
            Err(CoreError::Auth(reason))
        } else {
            Err(CoreError::Provider(reason))
        };
    }

    let mut text = String::new();
    let mut reasoning_content = String::new();
    let mut pending_tools: BTreeMap<usize, PendingToolCall> = BTreeMap::new();
    let mut finish_reason = "stop".to_string();
    let mut usage = Usage::default();

    let mut stream = response.bytes_stream();
    let mut buffer: Vec<u8> = Vec::new();

    while let Some(chunk) = stream.next().await {
        let bytes = chunk.map_err(|e| CoreError::Network(format!("stream read error: {e}")))?;
        buffer.extend_from_slice(&bytes);

        let mut start = 0;
        while let Some(rel_nl) = buffer[start..].iter().position(|&b| b == b'\n') {
            let nl = start + rel_nl;
            let raw_line = &buffer[start..nl];
            start = nl + 1;

            let line = std::str::from_utf8(raw_line)
                .map_err(|e| CoreError::Provider(format!("invalid UTF-8 in SSE stream: {e}")))?
                .trim_end_matches('\r');

            if line.is_empty() || line.starts_with(':') {
                continue;
            }
            let Some(data) = line.strip_prefix("data:") else {
                continue;
            };
            let data = data.trim();
            if data == "[DONE]" {
                continue;
            }

            let parsed: Value = serde_json::from_str(data)
                .map_err(|e| CoreError::Provider(format!("malformed SSE JSON: {e}")))?;

            if let Some(err_obj) = parsed.get("error") {
                let msg = err_obj
                    .get("message")
                    .and_then(Value::as_str)
                    .unwrap_or("provider stream error");
                return Err(CoreError::Provider(msg.to_string()));
            }

            if let Some(u) = parsed.get("usage") {
                if let Some(pt) = u.get("prompt_tokens").and_then(Value::as_u64) {
                    usage.input_tokens = pt;
                }
                if let Some(ct) = u.get("completion_tokens").and_then(Value::as_u64) {
                    usage.output_tokens = ct;
                }
            }

            let Some(choice) = parsed
                .get("choices")
                .and_then(Value::as_array)
                .and_then(|arr| arr.first())
            else {
                continue;
            };

            if let Some(fr) = choice.get("finish_reason").and_then(Value::as_str)
                && !fr.is_empty()
            {
                finish_reason = fr.to_string();
            }

            let Some(delta) = choice.get("delta") else {
                continue;
            };

            if let Some(reasoning) = delta
                .get("reasoning_content")
                .or_else(|| delta.get("reasoning"))
                .and_then(Value::as_str)
                && !reasoning.is_empty()
            {
                reasoning_content.push_str(reasoning);
                let _ = events.send(Event::ReasoningDelta {
                    text: reasoning.to_string(),
                });
            }

            if let Some(content) = delta.get("content").and_then(Value::as_str)
                && !content.is_empty()
            {
                text.push_str(content);
                let _ = events.send(Event::TextDelta {
                    text: content.to_string(),
                });
            }

            if let Some(tc_deltas) = delta.get("tool_calls").and_then(Value::as_array) {
                for tc in tc_deltas {
                    let index = tc.get("index").and_then(Value::as_u64).unwrap_or(0) as usize;
                    let entry = pending_tools.entry(index).or_default();
                    if let Some(id) = tc.get("id").and_then(Value::as_str)
                        && !id.is_empty()
                    {
                        entry.id = id.to_string();
                    }
                    if let Some(func) = tc.get("function") {
                        if let Some(name) = func.get("name").and_then(Value::as_str) {
                            entry.name.push_str(name);
                        }
                        if let Some(args) = func.get("arguments").and_then(Value::as_str) {
                            entry.arguments_raw.push_str(args);
                        }
                    }
                }
            }
        }
        if start > 0 {
            buffer.drain(..start);
        }
    }

    let mut tool_calls = Vec::with_capacity(pending_tools.len());
    for (idx, pending) in pending_tools {
        let id = if pending.id.is_empty() {
            format!("call_{idx}")
        } else {
            pending.id
        };
        let arguments = if pending.arguments_raw.trim().is_empty() {
            json!({})
        } else {
            serde_json::from_str(&pending.arguments_raw).unwrap_or_else(|_| {
                json!({ "_raw": pending.arguments_raw })
            })
        };
        tool_calls.push(ToolCallData {
            id,
            name: pending.name,
            arguments,
        });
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
        usage,
    })
}

fn borrow_message(msg: &Message) -> WireMessage<'_> {
    match msg.role {
        Role::System => WireMessage::Simple {
            role: "system",
            content: &msg.content,
        },
        Role::User => {
            if msg.images.is_empty() {
                WireMessage::Simple {
                    role: "user",
                    content: &msg.content,
                }
            } else {
                let mut parts = Vec::with_capacity(msg.images.len() + 1);
                if !msg.content.is_empty() {
                    parts.push(WireUserPart::Text { text: &msg.content });
                }
                for img in &msg.images {
                    parts.push(WireUserPart::ImageUrl {
                        image_url: WireImageUrl { url: &img.data_url },
                    });
                }
                WireMessage::MultimodalUser {
                    role: "user",
                    content: parts,
                }
            }
        }
        Role::Assistant => {
            if msg.tool_calls.is_empty() {
                WireMessage::Simple {
                    role: "assistant",
                    content: &msg.content,
                }
            } else {
                let calls = msg
                    .tool_calls
                    .iter()
                    .map(|tc| WireToolCall {
                        id: &tc.id,
                        r#type: "function",
                        function: WireToolCallFunction {
                            name: &tc.name,
                            arguments: tc.arguments.to_string(),
                        },
                    })
                    .collect();
                WireMessage::AssistantWithTools {
                    role: "assistant",
                    content: if msg.content.is_empty() {
                        None
                    } else {
                        Some(&msg.content)
                    },
                    reasoning_content: msg.reasoning_content.as_deref(),
                    tool_calls: calls,
                }
            }
        }
        Role::Tool => WireMessage::Tool {
            role: "tool",
            tool_call_id: msg.tool_call_id.as_deref().unwrap_or(""),
            content: &msg.content,
        },
    }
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
