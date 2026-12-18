use crate::error::CoreError;
use crate::events::Event;
use crate::provider::{CompletionRequest, EndpointConfig, TurnOutput};
use crate::types::{Message, Role, ToolCallData, Usage};
use futures_util::StreamExt;
use serde_json::{Value, json};
use std::collections::BTreeMap;
use tokio::sync::mpsc;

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

    let messages_json: Vec<Value> = request.messages.iter().map(serialize_message).collect();

    let mut body = json!({
        "model": request.model,
        "messages": messages_json,
        "stream": true,
    });

    if !request.tools.is_empty() {
        let tools_json: Vec<Value> = request
            .tools
            .iter()
            .map(|t| {
                json!({
                    "type": "function",
                    "function": {
                        "name": t.name,
                        "description": t.description,
                        "parameters": t.parameters,
                    }
                })
            })
            .collect();
        body["tools"] = Value::Array(tools_json);
    }

    if let Some(level) = request.reasoning {
        let effort = level.as_wire_effort();
        if endpoint.is_openrouter || endpoint.base_url.contains("openrouter.ai") {
            body["reasoning"] = json!({ "effort": effort });
        } else {
            body["reasoning_effort"] = Value::String(effort.to_string());
        }
    }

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
        tool_calls,
        finish_reason,
        usage,
    })
}

fn serialize_message(msg: &Message) -> Value {
    match msg.role {
        Role::System => json!({
            "role": "system",
            "content": msg.content,
        }),
        Role::User => json!({
            "role": "user",
            "content": msg.content,
        }),
        Role::Assistant => {
            if msg.tool_calls.is_empty() {
                json!({
                    "role": "assistant",
                    "content": msg.content,
                })
            } else {
                let calls: Vec<Value> = msg
                    .tool_calls
                    .iter()
                    .map(|tc| {
                        json!({
                            "id": tc.id,
                            "type": "function",
                            "function": {
                                "name": tc.name,
                                "arguments": tc.arguments.to_string(),
                            }
                        })
                    })
                    .collect();
                json!({
                    "role": "assistant",
                    "content": if msg.content.is_empty() { Value::Null } else { Value::String(msg.content.clone()) },
                    "tool_calls": calls,
                })
            }
        }
        Role::Tool => json!({
            "role": "tool",
            "tool_call_id": msg.tool_call_id.clone().unwrap_or_default(),
            "content": msg.content,
        }),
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
