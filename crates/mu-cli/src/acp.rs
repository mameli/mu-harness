use crate::{resolve_endpoint_for_model, resolve_model_spec};
use mu_core::{
    AgentOptions, AuthStore, Config, CoreError, Event, ImageAttachment, JsonSchemaFormat, Message,
    ModelInfo, ModelRef, ReasoningLevel, Role, SandboxMode, SandboxPolicy, SandboxSession,
    SessionHandle, attach_opencode_session, list_models_with_options, run_agent_turn_with_cancel,
};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::str::FromStr;
use std::sync::Arc;
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::sync::{Mutex, mpsc, watch};

pub struct AcpDefaults {
    pub model: Option<String>,
    pub reasoning: Option<ReasoningLevel>,
    pub system_prompt: Option<String>,
    pub append_system_prompt: Option<String>,
    pub no_tools: bool,
    pub no_session: bool,
    pub no_config: bool,
    pub bash_timeout_secs: u64,
    pub request_timeout_secs: u64,
    pub max_retries: u32,
    pub max_turns: Option<u32>,
    pub max_tokens: Option<u32>,
    pub temperature: Option<f64>,
    pub json_schema: Option<JsonSchemaFormat>,
    pub sandbox_mode: Option<SandboxMode>,
    pub network_override: Option<bool>,
}

struct AcpSession {
    model_ref: ModelRef,
    opts: AgentOptions,
    session_handle: Option<SessionHandle>,
    messages: Vec<Message>,
    busy: bool,
}

type SessionMap = Arc<Mutex<HashMap<String, AcpSession>>>;
type CancelMap = Arc<Mutex<HashMap<String, watch::Sender<bool>>>>;

fn send_json(tx: &mpsc::UnboundedSender<String>, value: &Value) {
    if let Ok(line) = serde_json::to_string(value) {
        let _ = tx.send(line);
    }
}

fn send_result(tx: &mpsc::UnboundedSender<String>, id: Value, result: Value) {
    send_json(
        tx,
        &json!({
            "jsonrpc": "2.0",
            "id": id,
            "result": result,
        }),
    );
}

fn send_error(tx: &mpsc::UnboundedSender<String>, id: Value, code: i32, message: impl Into<String>) {
    send_json(
        tx,
        &json!({
            "jsonrpc": "2.0",
            "id": id,
            "error": {
                "code": code,
                "message": message.into(),
            }
        }),
    );
}

fn send_session_update(tx: &mpsc::UnboundedSender<String>, session_id: &str, update: Value) {
    send_json(
        tx,
        &json!({
            "jsonrpc": "2.0",
            "method": "session/update",
            "params": {
                "sessionId": session_id,
                "update": update,
            }
        }),
    );
}

fn build_reasoning_config_option(current: Option<ReasoningLevel>) -> Value {
    let cur = match current {
        Some(ReasoningLevel::Off) => "off",
        Some(ReasoningLevel::Low) => "low",
        Some(ReasoningLevel::Medium) => "medium",
        Some(ReasoningLevel::High) => "high",
        None => "default",
    };
    json!({
        "id": "reasoning",
        "name": "Reasoning effort",
        "type": "select",
        "currentValue": cur,
        "options": [
            { "value": "default", "name": "Default" },
            { "value": "off", "name": "Off" },
            { "value": "low", "name": "Low" },
            { "value": "medium", "name": "Medium" },
            { "value": "high", "name": "High" }
        ]
    })
}

fn format_models_payload(current_id: &str, available: &[ModelInfo]) -> Value {
    let list: Vec<Value> = available
        .iter()
        .map(|m| {
            json!({
                "modelId": m.id,
                "name": m.id,
            })
        })
        .collect();
    json!({
        "currentModelId": current_id,
        "availableModels": list,
    })
}

fn extract_prompt_content(prompt: &Value) -> (String, Vec<ImageAttachment>) {
    let mut text_parts: Vec<String> = Vec::new();
    let mut images: Vec<ImageAttachment> = Vec::new();

    if let Some(arr) = prompt.as_array() {
        for block in arr {
            match block.get("type").and_then(Value::as_str) {
                Some("text") => {
                    if let Some(t) = block.get("text").and_then(Value::as_str)
                        && !t.is_empty()
                    {
                        text_parts.push(t.to_string());
                    }
                }
                Some("image") => {
                    if let Some(data) = block.get("data").and_then(Value::as_str) {
                        let mime = block
                            .get("mimeType")
                            .and_then(Value::as_str)
                            .unwrap_or("image/png");
                        let data_url = if data.starts_with("data:") {
                            data.to_string()
                        } else {
                            format!("data:{mime};base64,{data}")
                        };
                        images.push(ImageAttachment {
                            mime_type: mime.to_string(),
                            data_url,
                            path: None,
                        });
                    }
                }
                Some("resource_link") => {
                    if let Some(uri) = block.get("uri").and_then(Value::as_str) {
                        text_parts.push(format!("[Resource: {uri}]"));
                    }
                }
                Some("resource") => {
                    if let Some(res) = block.get("resource")
                        && let Some(t) = res.get("text").and_then(Value::as_str)
                    {
                        let uri = res.get("uri").and_then(Value::as_str).unwrap_or("resource");
                        text_parts.push(format!("<resource uri=\"{uri}\">\n{t}\n</resource>"));
                    }
                }
                _ => {}
            }
        }
    }

    (text_parts.join("\n\n"), images)
}

fn tool_kind(name: &str) -> &'static str {
    match name {
        "bash" => "execute",
        "view_image" => "read",
        _ => "other",
    }
}

fn tool_title(name: &str, args: &Value) -> String {
    if name == "bash" {
        if let Some(cmd) = args.get("command").and_then(Value::as_str) {
            let short = cmd.lines().next().unwrap_or(cmd);
            return format!("$ {short}");
        }
    } else if name == "view_image"
        && let Some(path) = args.get("path").and_then(Value::as_str)
    {
        return format!("view_image {path}");
    }
    name.to_string()
}

async fn create_session_state(
    defaults: &AcpDefaults,
    config: &Config,
    auth: &AuthStore,
    cwd: PathBuf,
    load_id: Option<&str>,
) -> Result<(String, AcpSession, Vec<ModelInfo>), CoreError> {
    let available = list_models_with_options(config, auth, None, !defaults.no_config, false)
        .await
        .unwrap_or_default();

    let model_str = defaults
        .model
        .clone()
        .or_else(|| config.default_model.clone())
        .or_else(|| available.first().map(|m| m.id.clone()))
        .ok_or_else(|| {
            CoreError::Usage(
                "no model available (pass --model <provider>/<model> or set default_model in config.toml)"
                    .to_string(),
            )
        })?;

    let (model_ref, suffix_reasoning) = resolve_model_spec(&model_str, config, auth).await?;
    let reasoning = defaults
        .reasoning
        .or(suffix_reasoning)
        .or(config.default_reasoning);
    let mut endpoint = resolve_endpoint_for_model(config, auth, &model_ref).await?;

    let sandbox = if defaults.no_tools {
        None
    } else {
        let policy = SandboxPolicy::from_config(
            &config.sandbox,
            &cwd,
            defaults.sandbox_mode,
            defaults.network_override,
        )?;
        Some(Arc::new(SandboxSession::new(policy)?))
    };

    let model_name = model_ref.model.clone();
    let (session_handle, messages) = if defaults.no_session {
        let synthetic_id = format!(
            "mem-{}-{}",
            std::process::id(),
            mu_core::now_unix_secs()
        );
        attach_opencode_session(&mut endpoint, &synthetic_id);
        return Ok((
            synthetic_id,
            AcpSession {
                model_ref,
                opts: AgentOptions {
                    endpoint,
                    model: model_name,
                    cwd,
                    custom_system_prompt: defaults.system_prompt.clone(),
                    append_system_prompt: defaults.append_system_prompt.clone(),
                    reasoning,
                    no_tools: defaults.no_tools,
                    no_config: defaults.no_config,
                    bash_timeout_secs: defaults.bash_timeout_secs,
                    request_timeout_secs: defaults.request_timeout_secs,
                    max_retries: defaults.max_retries,
                    max_turns: defaults.max_turns,
                    max_tokens: defaults.max_tokens,
                    temperature: defaults.temperature,
                    json_schema: defaults.json_schema.clone(),
                    sandbox,
                },
                session_handle: None,
                messages: Vec::new(),
                busy: false,
            },
            available,
        ));
    } else if let Some(id) = load_id {
        let (h, msgs) = SessionHandle::open_or_create(id, &cwd, &model_ref.display())?;
        (Some(h), msgs)
    } else {
        (
            Some(SessionHandle::create_new(&cwd, &model_ref.display())?),
            Vec::new(),
        )
    };

    let session_id = session_handle
        .as_ref()
        .map(|h| h.id.clone())
        .unwrap_or_default();
    attach_opencode_session(&mut endpoint, &session_id);
    Ok((
        session_id,
        AcpSession {
            model_ref,
            opts: AgentOptions {
                endpoint,
                model: model_name,
                cwd,
                custom_system_prompt: defaults.system_prompt.clone(),
                append_system_prompt: defaults.append_system_prompt.clone(),
                reasoning,
                no_tools: defaults.no_tools,
                no_config: defaults.no_config,
                bash_timeout_secs: defaults.bash_timeout_secs,
                request_timeout_secs: defaults.request_timeout_secs,
                max_retries: defaults.max_retries,
                max_turns: defaults.max_turns,
                max_tokens: defaults.max_tokens,
                temperature: defaults.temperature,
                json_schema: defaults.json_schema.clone(),
                sandbox,
            },
            session_handle,
            messages,
            busy: false,
        },
        available,
    ))
}

fn resolve_cwd(params: &Value) -> Result<PathBuf, CoreError> {
    if let Some(raw) = params.get("cwd").and_then(Value::as_str)
        && !raw.trim().is_empty()
    {
        let p = Path::new(raw);
        if p.is_dir() {
            return Ok(p.to_path_buf());
        }
        return Err(CoreError::Usage(format!(
            "session cwd does not exist or is not a directory: {raw}"
        )));
    }
    Ok(std::env::current_dir()?)
}

pub async fn run_acp_server(defaults: AcpDefaults) -> Result<(), CoreError> {
    let config = if defaults.no_config {
        Config::default()
    } else {
        Config::load()?
    };
    let auth = AuthStore::load()?;
    let defaults = Arc::new(defaults);
    let config = Arc::new(config);
    let auth = Arc::new(auth);

    let (out_tx, mut out_rx) = mpsc::unbounded_channel::<String>();
    let writer_task = tokio::spawn(async move {
        while let Some(line) = out_rx.recv().await {
            let mut stdout = std::io::stdout().lock();
            if writeln!(stdout, "{line}").is_err() {
                break;
            }
            let _ = stdout.flush();
        }
    });

    let sessions: SessionMap = Arc::new(Mutex::new(HashMap::new()));
    let cancels: CancelMap = Arc::new(Mutex::new(HashMap::new()));

    let stdin = tokio::io::stdin();
    let mut lines = BufReader::new(stdin).lines();

    while let Ok(Some(line)) = lines.next_line().await {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let msg: Value = match serde_json::from_str(trimmed) {
            Ok(v) => v,
            Err(e) => {
                send_error(&out_tx, Value::Null, -32700, format!("parse error: {e}"));
                continue;
            }
        };

        let id = msg.get("id").cloned();
        let Some(method) = msg.get("method").and_then(Value::as_str) else {
            continue;
        };
        let params = msg.get("params").cloned().unwrap_or_else(|| json!({}));

        match method {
            "initialize" => {
                let proto = params
                    .get("protocolVersion")
                    .cloned()
                    .unwrap_or_else(|| json!(1));
                if let Some(id) = id {
                    send_result(
                        &out_tx,
                        id,
                        json!({
                            "protocolVersion": proto,
                            "agentCapabilities": {
                                "loadSession": !defaults.no_session,
                                "promptCapabilities": {
                                    "image": true,
                                    "embeddedContext": true,
                                }
                            },
                            "agentInfo": {
                                "name": "mu",
                                "title": "mu-harness",
                                "version": env!("CARGO_PKG_VERSION"),
                            },
                            "authMethods": []
                        }),
                    );
                }
            }
            "session/new" => {
                let Some(id) = id else {
                    continue;
                };
                let cwd = match resolve_cwd(&params) {
                    Ok(c) => c,
                    Err(e) => {
                        send_error(&out_tx, id, -32602, e.to_string());
                        continue;
                    }
                };
                match create_session_state(&defaults, &config, &auth, cwd, None).await {
                    Ok((session_id, state, available)) => {
                        let current_model_id = state.model_ref.display();
                        let reasoning_opt = build_reasoning_config_option(state.opts.reasoning);
                        sessions.lock().await.insert(session_id.clone(), state);
                        send_result(
                            &out_tx,
                            id,
                            json!({
                                "sessionId": session_id,
                                "models": format_models_payload(&current_model_id, &available),
                                "configOptions": [reasoning_opt],
                            }),
                        );
                    }
                    Err(e) => {
                        send_error(&out_tx, id, -32000, e.to_string());
                    }
                }
            }
            "session/load" => {
                let Some(id) = id else {
                    continue;
                };
                if defaults.no_session {
                    send_error(&out_tx, id, -32601, "sessions are disabled (--no-session)");
                    continue;
                }
                let Some(requested_id) = params.get("sessionId").and_then(Value::as_str) else {
                    send_error(&out_tx, id, -32602, "missing sessionId");
                    continue;
                };
                let cwd = match resolve_cwd(&params) {
                    Ok(c) => c,
                    Err(e) => {
                        send_error(&out_tx, id, -32602, e.to_string());
                        continue;
                    }
                };
                match create_session_state(&defaults, &config, &auth, cwd, Some(requested_id))
                    .await
                {
                    Ok((session_id, state, available)) => {
                        for m in &state.messages {
                            match m.role {
                                Role::User if !m.content.is_empty() => {
                                    send_session_update(
                                        &out_tx,
                                        &session_id,
                                        json!({
                                            "sessionUpdate": "user_message_chunk",
                                            "content": { "type": "text", "text": m.content }
                                        }),
                                    );
                                }
                                Role::Assistant if !m.content.is_empty() => {
                                    send_session_update(
                                        &out_tx,
                                        &session_id,
                                        json!({
                                            "sessionUpdate": "agent_message_chunk",
                                            "content": { "type": "text", "text": m.content }
                                        }),
                                    );
                                }
                                _ => {}
                            }
                        }
                        let current_model_id = state.model_ref.display();
                        let reasoning_opt = build_reasoning_config_option(state.opts.reasoning);
                        sessions.lock().await.insert(session_id.clone(), state);
                        send_result(
                            &out_tx,
                            id,
                            json!({
                                "sessionId": session_id,
                                "models": format_models_payload(&current_model_id, &available),
                                "configOptions": [reasoning_opt],
                            }),
                        );
                    }
                    Err(e) => {
                        send_error(&out_tx, id, -32000, e.to_string());
                    }
                }
            }
            "session/set_model" => {
                let Some(id) = id else {
                    continue;
                };
                let Some(session_id) = params.get("sessionId").and_then(Value::as_str) else {
                    send_error(&out_tx, id, -32602, "missing sessionId");
                    continue;
                };
                let Some(model_id) = params.get("modelId").and_then(Value::as_str) else {
                    send_error(&out_tx, id, -32602, "missing modelId");
                    continue;
                };
                match resolve_model_spec(model_id, &config, &auth).await {
                    Ok((new_ref, suffix_reasoning)) => {
                        match resolve_endpoint_for_model(&config, &auth, &new_ref).await {
                            Ok(mut new_ep) => {
                                attach_opencode_session(&mut new_ep, session_id);
                                let mut guard = sessions.lock().await;
                                let Some(sess) = guard.get_mut(session_id) else {
                                    send_error(&out_tx, id, -32002, "session not found");
                                    continue;
                                };
                                sess.opts.model = new_ref.model.clone();
                                sess.opts.endpoint = new_ep;
                                if let Some(r) = suffix_reasoning {
                                    sess.opts.reasoning = Some(r);
                                }
                                sess.model_ref = new_ref;
                                send_result(&out_tx, id, json!({}));
                            }
                            Err(e) => send_error(&out_tx, id, -32000, e.to_string()),
                        }
                    }
                    Err(e) => send_error(&out_tx, id, -32602, e.to_string()),
                }
            }
            "session/set_config_option" => {
                let Some(id) = id else {
                    continue;
                };
                let Some(session_id) = params.get("sessionId").and_then(Value::as_str) else {
                    send_error(&out_tx, id, -32602, "missing sessionId");
                    continue;
                };
                let config_id = params
                    .get("configId")
                    .and_then(Value::as_str)
                    .unwrap_or("");
                let value = params.get("value").and_then(Value::as_str).unwrap_or("");
                if config_id == "reasoning" {
                    let parsed = match value {
                        "default" | "" => Ok(None),
                        other => ReasoningLevel::from_str(other).map(Some),
                    };
                    match parsed {
                        Ok(level) => {
                            let mut guard = sessions.lock().await;
                            let Some(sess) = guard.get_mut(session_id) else {
                                send_error(&out_tx, id, -32002, "session not found");
                                continue;
                            };
                            sess.opts.reasoning = level;
                            send_result(
                                &out_tx,
                                id,
                                json!({
                                    "configOptions": [build_reasoning_config_option(level)]
                                }),
                            );
                        }
                        Err(e) => send_error(&out_tx, id, -32602, e.to_string()),
                    }
                } else {
                    send_error(
                        &out_tx,
                        id,
                        -32602,
                        format!("unsupported configId '{config_id}'"),
                    );
                }
            }
            "session/cancel" => {
                if let Some(session_id) = params.get("sessionId").and_then(Value::as_str)
                    && let Some(tx) = cancels.lock().await.get(session_id)
                {
                    let _ = tx.send(true);
                }
            }
            "session/prompt" => {
                let Some(id) = id else {
                    continue;
                };
                let Some(session_id) = params.get("sessionId").and_then(Value::as_str) else {
                    send_error(&out_tx, id, -32602, "missing sessionId");
                    continue;
                };
                let session_id = session_id.to_string();
                let (prompt_text, prompt_images) =
                    extract_prompt_content(params.get("prompt").unwrap_or(&Value::Null));

                let (opts_snapshot, mut messages, mut session_handle) = {
                    let mut guard = sessions.lock().await;
                    let Some(sess) = guard.get_mut(&session_id) else {
                        send_error(&out_tx, id, -32002, "session not found");
                        continue;
                    };
                    if sess.busy {
                        send_error(&out_tx, id, -32000, "session already has an active prompt");
                        continue;
                    }
                    sess.busy = true;
                    let opts_clone = AgentOptions {
                        endpoint: sess.opts.endpoint.clone(),
                        model: sess.opts.model.clone(),
                        cwd: sess.opts.cwd.clone(),
                        custom_system_prompt: sess.opts.custom_system_prompt.clone(),
                        append_system_prompt: sess.opts.append_system_prompt.clone(),
                        reasoning: sess.opts.reasoning,
                        no_tools: sess.opts.no_tools,
                        no_config: sess.opts.no_config,
                        bash_timeout_secs: sess.opts.bash_timeout_secs,
                        request_timeout_secs: sess.opts.request_timeout_secs,
                        max_retries: sess.opts.max_retries,
                        max_turns: sess.opts.max_turns,
                        max_tokens: sess.opts.max_tokens,
                        temperature: sess.opts.temperature,
                        json_schema: sess.opts.json_schema.clone(),
                        sandbox: sess.opts.sandbox.clone(),
                    };
                    let msgs = std::mem::take(&mut sess.messages);
                    let handle = sess.session_handle.take();
                    (opts_clone, msgs, handle)
                };

                let (cancel_tx, mut cancel_rx) = watch::channel(false);
                cancels
                    .lock()
                    .await
                    .insert(session_id.clone(), cancel_tx);

                let sessions_ref = Arc::clone(&sessions);
                let cancels_ref = Arc::clone(&cancels);
                let out_tx_turn = out_tx.clone();

                tokio::spawn(async move {
                    let before_len = messages.len();
                    let (ev_tx, mut ev_rx) = mpsc::unbounded_channel::<Event>();
                    let sid_ev = session_id.clone();
                    let out_ev = out_tx_turn.clone();
                    let forward_task = tokio::spawn(async move {
                        while let Some(ev) = ev_rx.recv().await {
                            match ev {
                                Event::TextDelta { text } => {
                                    send_session_update(
                                        &out_ev,
                                        &sid_ev,
                                        json!({
                                            "sessionUpdate": "agent_message_chunk",
                                            "content": { "type": "text", "text": text }
                                        }),
                                    );
                                }
                                Event::ReasoningDelta { text } => {
                                    send_session_update(
                                        &out_ev,
                                        &sid_ev,
                                        json!({
                                            "sessionUpdate": "agent_thought_chunk",
                                            "content": { "type": "text", "text": text }
                                        }),
                                    );
                                }
                                Event::ToolCall {
                                    id: tc_id,
                                    name,
                                    arguments,
                                } => {
                                    send_session_update(
                                        &out_ev,
                                        &sid_ev,
                                        json!({
                                            "sessionUpdate": "tool_call",
                                            "toolCallId": tc_id,
                                            "title": tool_title(&name, &arguments),
                                            "kind": tool_kind(&name),
                                            "status": "in_progress",
                                            "rawInput": arguments,
                                        }),
                                    );
                                }
                                Event::ToolResult {
                                    id: tc_id,
                                    exit_code,
                                    duration_ms,
                                    output_preview,
                                    spilled_path,
                                } => {
                                    let status = if exit_code == 0 {
                                        "completed"
                                    } else {
                                        "failed"
                                    };
                                    let mut raw_output = json!({
                                        "exitCode": exit_code,
                                        "durationMs": duration_ms,
                                    });
                                    if let Some(p) = spilled_path {
                                        raw_output["spilledPath"] = Value::String(p);
                                    }
                                    send_session_update(
                                        &out_ev,
                                        &sid_ev,
                                        json!({
                                            "sessionUpdate": "tool_call_update",
                                            "toolCallId": tc_id,
                                            "status": status,
                                            "content": [{
                                                "type": "content",
                                                "content": {
                                                    "type": "text",
                                                    "text": output_preview,
                                                }
                                            }],
                                            "rawOutput": raw_output,
                                        }),
                                    );
                                }
                                Event::Meter { .. } | Event::Done { .. } | Event::Error { .. } => {}
                            }
                        }
                    });

                    let res = run_agent_turn_with_cancel(
                        &opts_snapshot,
                        &mut messages,
                        prompt_text,
                        prompt_images,
                        Some(&mut cancel_rx),
                        &ev_tx,
                    )
                    .await;
                    drop(ev_tx);
                    let _ = forward_task.await;

                    if let Some(handle) = session_handle.as_mut()
                        && messages.len() > before_len
                    {
                        let _ = handle.append_messages(&messages[before_len..]);
                    }

                    cancels_ref.lock().await.remove(&session_id);
                    {
                        let mut guard = sessions_ref.lock().await;
                        if let Some(sess) = guard.get_mut(&session_id) {
                            sess.messages = messages;
                            sess.session_handle = session_handle;
                            sess.busy = false;
                        }
                    }

                    match res {
                        Ok(_) => send_result(&out_tx_turn, id, json!({ "stopReason": "end_turn" })),
                        Err(CoreError::Interrupted) => {
                            send_result(&out_tx_turn, id, json!({ "stopReason": "cancelled" }))
                        }
                        Err(CoreError::Provider(msg))
                            if msg.starts_with("reached max turns") =>
                        {
                            send_result(
                                &out_tx_turn,
                                id,
                                json!({ "stopReason": "max_turn_requests" }),
                            )
                        }
                        Err(err) => send_error(&out_tx_turn, id, -32000, err.to_string()),
                    }
                });
            }
            _ => {
                if let Some(id) = id {
                    send_error(&out_tx, id, -32601, format!("method not found: {method}"));
                }
            }
        }
    }

    drop(out_tx);
    let _ = writer_task.await;
    Ok(())
}
