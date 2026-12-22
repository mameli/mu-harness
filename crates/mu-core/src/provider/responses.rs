use crate::error::CoreError;
use crate::events::Event;
use crate::provider::{
    AttemptError, CompletionRequest, EndpointConfig, TurnOutput, is_retryable_status,
    parse_retry_after,
};
use crate::types::{Role, ToolCallData, Usage};
use futures_util::StreamExt;
use serde::Serialize;
use serde_json::{Value, json};
use std::collections::BTreeMap;
use tokio::sync::mpsc;

#[derive(Serialize)]
struct ResponsesBody<'a> {
    model: &'a str,
    instructions: &'a str,
    input: Vec<ResponsesInputItem<'a>>,
    stream: bool,
    store: bool,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    tools: Vec<ResponsesTool<'a>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    reasoning: Option<ReasoningEffort<'static>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    text: Option<ResponsesTextConfig<'a>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    max_output_tokens: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    temperature: Option<f64>,
}

#[derive(Serialize)]
struct ResponsesTextConfig<'a> {
    format: ResponsesJsonSchemaFormat<'a>,
}

#[derive(Serialize)]
struct ResponsesJsonSchemaFormat<'a> {
    r#type: &'static str,
    name: &'a str,
    strict: bool,
    schema: &'a Value,
}

#[derive(Serialize)]
struct ReasoningEffort<'a> {
    effort: &'a str,
}

#[derive(Serialize)]
struct ResponsesTool<'a> {
    r#type: &'static str,
    name: &'a str,
    description: &'a str,
    parameters: &'a Value,
}

#[derive(Serialize)]
#[serde(untagged)]
enum ResponsesInputItem<'a> {
    User {
        role: &'static str,
        content: Vec<UserContentPart<'a>>,
    },
    AssistantMessage {
        r#type: &'static str,
        role: &'static str,
        content: [ContentPart<'a>; 1],
    },
    FunctionCall {
        r#type: &'static str,
        call_id: &'a str,
        name: &'a str,
        arguments: String,
    },
    FunctionCallOutput {
        r#type: &'static str,
        call_id: &'a str,
        output: &'a str,
    },
}

#[derive(Serialize)]
#[serde(untagged)]
enum UserContentPart<'a> {
    Text {
        r#type: &'static str,
        text: &'a str,
    },
    Image {
        r#type: &'static str,
        image_url: &'a str,
    },
}

#[derive(Serialize)]
struct ContentPart<'a> {
    r#type: &'static str,
    text: &'a str,
}

#[derive(Default)]
struct PendingResponsesCall {
    call_id: String,
    name: String,
    arguments_raw: String,
}

pub(crate) async fn stream_responses(
    client: &reqwest::Client,
    endpoint: &EndpointConfig,
    request: &CompletionRequest<'_>,
    events: &mpsc::UnboundedSender<Event>,
) -> Result<TurnOutput, AttemptError> {
    let url = format!("{}/responses", endpoint.base_url.trim_end_matches('/'));

    let mut instructions = String::new();
    let mut input_items: Vec<ResponsesInputItem<'_>> = Vec::with_capacity(request.messages.len());

    for msg in request.messages {
        match msg.role {
            Role::System => {
                if !instructions.is_empty() {
                    instructions.push_str("\n\n");
                }
                instructions.push_str(&msg.content);
            }
            Role::User => {
                let mut content = Vec::with_capacity(msg.images.len() + 1);
                if !msg.content.is_empty() || msg.images.is_empty() {
                    content.push(UserContentPart::Text {
                        r#type: "input_text",
                        text: &msg.content,
                    });
                }
                for img in &msg.images {
                    content.push(UserContentPart::Image {
                        r#type: "input_image",
                        image_url: &img.data_url,
                    });
                }
                input_items.push(ResponsesInputItem::User {
                    role: "user",
                    content,
                });
            }
            Role::Assistant => {
                if !msg.content.is_empty() {
                    input_items.push(ResponsesInputItem::AssistantMessage {
                        r#type: "message",
                        role: "assistant",
                        content: [ContentPart {
                            r#type: "output_text",
                            text: &msg.content,
                        }],
                    });
                }
                for tc in &msg.tool_calls {
                    input_items.push(ResponsesInputItem::FunctionCall {
                        r#type: "function_call",
                        call_id: &tc.id,
                        name: &tc.name,
                        arguments: tc.arguments.to_string(),
                    });
                }
            }
            Role::Tool => {
                input_items.push(ResponsesInputItem::FunctionCallOutput {
                    r#type: "function_call_output",
                    call_id: msg.tool_call_id.as_deref().unwrap_or(""),
                    output: &msg.content,
                });
            }
        }
    }

    let tools: Vec<ResponsesTool<'_>> = request
        .tools
        .iter()
        .map(|t| ResponsesTool {
            r#type: "function",
            name: &t.name,
            description: &t.description,
            parameters: &t.parameters,
        })
        .collect();

    let text_config = request.json_schema.map(|js| ResponsesTextConfig {
        format: ResponsesJsonSchemaFormat {
            r#type: "json_schema",
            name: &js.name,
            strict: js.strict,
            schema: &js.schema,
        },
    });

    let body = ResponsesBody {
        model: request.model,
        instructions: &instructions,
        input: input_items,
        stream: true,
        store: false,
        tools,
        reasoning: request
            .reasoning
            .map(|level| ReasoningEffort {
                effort: level.as_wire_effort(),
            }),
        text: text_config,
        max_output_tokens: request.max_tokens,
        temperature: request.temperature,
    };

    let mut req_builder = client.post(&url).json(&body);
    if let Some(token) = &endpoint.bearer_token {
        req_builder = req_builder.bearer_auth(token);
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
    let mut pending_calls: BTreeMap<String, PendingResponsesCall> = BTreeMap::new();
    let mut call_order: Vec<String> = Vec::new();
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
                    "malformed Responses SSE JSON: {e}"
                )))
            })?;

            let event_type = parsed
                .get("type")
                .and_then(Value::as_str)
                .or(current_event.as_deref())
                .unwrap_or("");

            match event_type {
                "response.output_text.delta" => {
                    if let Some(delta) = parsed.get("delta").and_then(Value::as_str)
                        && !delta.is_empty()
                    {
                        text.push_str(delta);
                        emitted_any_event = true;
                        let _ = events.send(Event::TextDelta {
                            text: delta.to_string(),
                        });
                    }
                }
                "response.reasoning_summary_text.delta" | "response.reasoning_text.delta" => {
                    if let Some(delta) = parsed.get("delta").and_then(Value::as_str)
                        && !delta.is_empty()
                    {
                        emitted_any_event = true;
                        let _ = events.send(Event::ReasoningDelta {
                            text: delta.to_string(),
                        });
                    }
                }
                "response.output_item.added" => {
                    if let Some(item) = parsed.get("item")
                        && item.get("type").and_then(Value::as_str) == Some("function_call")
                    {
                        let item_id = item
                            .get("id")
                            .or_else(|| item.get("call_id"))
                            .and_then(Value::as_str)
                            .unwrap_or("call_0")
                            .to_string();
                        let call_id = item
                            .get("call_id")
                            .or_else(|| item.get("id"))
                            .and_then(Value::as_str)
                            .unwrap_or(&item_id)
                            .to_string();
                        let name = item
                            .get("name")
                            .and_then(Value::as_str)
                            .unwrap_or("")
                            .to_string();
                        if !pending_calls.contains_key(&item_id) {
                            call_order.push(item_id.clone());
                        }
                        let entry = pending_calls.entry(item_id).or_default();
                        entry.call_id = call_id;
                        if !name.is_empty() {
                            entry.name = name;
                        }
                    }
                }
                "response.function_call_arguments.delta" => {
                    let item_id = parsed
                        .get("item_id")
                        .and_then(Value::as_str)
                        .unwrap_or("call_0")
                        .to_string();
                    if let Some(delta) = parsed.get("delta").and_then(Value::as_str) {
                        if !pending_calls.contains_key(&item_id) {
                            call_order.push(item_id.clone());
                        }
                        pending_calls
                            .entry(item_id)
                            .or_default()
                            .arguments_raw
                            .push_str(delta);
                    }
                }
                "response.function_call_arguments.done" => {
                    let item_id = parsed
                        .get("item_id")
                        .and_then(Value::as_str)
                        .unwrap_or("call_0")
                        .to_string();
                    if let Some(args) = parsed.get("arguments").and_then(Value::as_str) {
                        if !pending_calls.contains_key(&item_id) {
                            call_order.push(item_id.clone());
                        }
                        pending_calls.entry(item_id).or_default().arguments_raw = args.to_string();
                    }
                }
                "response.output_item.done" => {
                    if let Some(item) = parsed.get("item")
                        && item.get("type").and_then(Value::as_str) == Some("function_call")
                    {
                        let item_id = item
                            .get("id")
                            .or_else(|| item.get("call_id"))
                            .and_then(Value::as_str)
                            .unwrap_or("call_0")
                            .to_string();
                        if !pending_calls.contains_key(&item_id) {
                            call_order.push(item_id.clone());
                        }
                        let entry = pending_calls.entry(item_id).or_default();
                        if let Some(cid) = item.get("call_id").and_then(Value::as_str) {
                            entry.call_id = cid.to_string();
                        }
                        if let Some(name) = item.get("name").and_then(Value::as_str) {
                            entry.name = name.to_string();
                        }
                        if let Some(args) = item.get("arguments").and_then(Value::as_str)
                            && !args.is_empty()
                        {
                            entry.arguments_raw = args.to_string();
                        }
                    }
                }
                "response.completed" | "response.done" => {
                    if let Some(resp_obj) = parsed.get("response") {
                        if let Some(m) = resp_obj.get("model").and_then(Value::as_str)
                            && !m.is_empty()
                        {
                            response_model = Some(m.to_string());
                        }
                        if let Some(u) = resp_obj.get("usage") {
                            if let Some(it) = u.get("input_tokens").and_then(Value::as_u64) {
                                usage.input_tokens = it;
                            }
                            if let Some(ot) = u.get("output_tokens").and_then(Value::as_u64) {
                                usage.output_tokens = ot;
                            }
                            if let Some(cached) = u
                                .get("input_tokens_details")
                                .and_then(|d| d.get("cached_tokens"))
                                .and_then(Value::as_u64)
                            {
                                usage.cached_tokens = cached;
                            }
                        }
                        if let Some(st) = resp_obj.get("status").and_then(Value::as_str) {
                            finish_reason = if st == "completed" {
                                "stop".to_string()
                            } else {
                                st.to_string()
                            };
                        }
                    }
                }
                "response.failed" | "error" => {
                    let msg = parsed
                        .get("error")
                        .and_then(|e| e.get("message").or(Some(e)))
                        .and_then(Value::as_str)
                        .or_else(|| {
                            parsed
                                .get("response")
                                .and_then(|r| r.get("error"))
                                .and_then(|e| e.get("message"))
                                .and_then(Value::as_str)
                        })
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

    let mut tool_calls = Vec::with_capacity(call_order.len());
    for (idx, key) in call_order.into_iter().enumerate() {
        if let Some(pending) = pending_calls.remove(&key) {
            let id = if pending.call_id.is_empty() {
                format!("call_{idx}")
            } else {
                pending.call_id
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
    }

    if !tool_calls.is_empty() {
        finish_reason = "tool_calls".to_string();
    }

    Ok(TurnOutput {
        text,
        reasoning_content: None,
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
            .or_else(|| val.get("detail").and_then(Value::as_str))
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
