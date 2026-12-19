use crate::error::CoreError;
use crate::events::Event;
use crate::provider::{CompletionRequest, EndpointConfig, stream_completion};
use crate::sandbox::{SandboxMode, SandboxSession};
use crate::shell::{bash_tool_definition, run_bash, run_bash_with_sandbox};
use crate::types::{Message, ReasoningLevel, Role, Usage};
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};
use std::time::Instant;
use tokio::sync::mpsc;

fn shared_http_client() -> Result<&'static reqwest::Client, CoreError> {
    static CLIENT: OnceLock<Result<reqwest::Client, String>> = OnceLock::new();
    CLIENT
        .get_or_init(|| {
            reqwest::Client::builder()
                .build()
                .map_err(|e| format!("failed to initialize HTTP client: {e}"))
        })
        .as_ref()
        .map_err(|e| CoreError::Network(e.clone()))
}

pub struct AgentOptions {
    pub endpoint: EndpointConfig,
    pub model: String,
    pub cwd: PathBuf,
    pub custom_system_prompt: Option<String>,
    pub append_system_prompt: Option<String>,
    pub reasoning: Option<ReasoningLevel>,
    pub no_tools: bool,
    pub no_config: bool,
    pub bash_timeout_secs: u64,
    pub sandbox: Option<Arc<SandboxSession>>,
}

pub fn build_system_prompt(
    cwd: &Path,
    custom_system_prompt: Option<&str>,
    append_system_prompt: Option<&str>,
    no_tools: bool,
    no_config: bool,
    sandbox: Option<&SandboxSession>,
) -> Option<String> {
    let mut base = if let Some(custom) = custom_system_prompt {
        if custom.is_empty() {
            None
        } else {
            Some(custom.to_string())
        }
    } else if no_tools {
        None
    } else {
        let mut prompt = format!(
            "You are a concise, direct engineering assistant running in a terminal.\n\
             Environment: os={}, arch={}, cwd={}.\n\
             You have one tool: `bash`, which runs `bash -c <command>` in the current working directory. \
             Each `bash` call is stateless (working directory changes and exported env vars do not persist across calls; chain commands with `&&` when needed). \
             Large outputs are truncated and spilled to a temporary file whose path is provided so you can inspect slices with `sed`, `rg`, or `tail`. \
             Be direct, verify changes by running commands, and avoid unnecessary narration.",
            std::env::consts::OS,
            std::env::consts::ARCH,
            cwd.display()
        );

        if let Some(sb) = sandbox {
            let p = sb.policy();
            match p.mode {
                SandboxMode::ReadOnly => {
                    prompt.push_str(
                        "\nSandbox: read-only (writes inside or outside the workspace are blocked; network is disabled; only private $TMPDIR is writable).",
                    );
                }
                SandboxMode::Workspace => {
                    let net = if p.network { "enabled" } else { "disabled" };
                    prompt.push_str(&format!(
                        "\nSandbox: workspace (writes are restricted to the workspace and private $TMPDIR; personal home is blocked; network is {net})."
                    ));
                }
                SandboxMode::Unrestricted => {}
            }
        }

        if !no_config {
            let agents_md = cwd.join("AGENTS.md");
            let allowed = sandbox.is_none_or(|sb| sb.is_path_readable(&agents_md));
            if allowed
                && let Ok(content) = std::fs::read_to_string(&agents_md)
                && !content.trim().is_empty()
            {
                prompt.push_str("\n\n# Project Instructions (AGENTS.md)\n\n");
                prompt.push_str(content.trim());
            }
        }

        Some(prompt)
    };

    if let Some(extra) = append_system_prompt
        && !extra.trim().is_empty()
    {
        match &mut base {
            Some(existing) => {
                existing.push_str("\n\n");
                existing.push_str(extra.trim());
            }
            None => {
                base = Some(extra.trim().to_string());
            }
        }
    }

    base
}

pub async fn run_agent_turn(
    opts: &AgentOptions,
    messages: &mut Vec<Message>,
    user_prompt: String,
    events: &mpsc::UnboundedSender<Event>,
) -> Result<Usage, CoreError> {
    let client = shared_http_client()?;

    if messages.is_empty()
        && let Some(sys) = build_system_prompt(
            &opts.cwd,
            opts.custom_system_prompt.as_deref(),
            opts.append_system_prompt.as_deref(),
            opts.no_tools,
            opts.no_config,
            opts.sandbox.as_deref(),
        )
    {
        messages.push(Message::system(sys));
    }

    messages.push(Message::user(user_prompt));

    let started = Instant::now();
    let tools = if opts.no_tools {
        Vec::new()
    } else {
        vec![bash_tool_definition()]
    };

    let mut turn: u32 = 0;
    let mut total_usage = Usage::default();

    loop {
        turn += 1;
        let request = CompletionRequest {
            model: &opts.model,
            messages,
            tools: &tools,
            reasoning: opts.reasoning,
        };

        let output = stream_completion(client, &opts.endpoint, &request, events).await?;
        total_usage.input_tokens = output.usage.input_tokens;
        total_usage.output_tokens += output.usage.output_tokens;

        let elapsed_ms = started.elapsed().as_millis() as u64;
        let _ = events.send(Event::Meter {
            input_tokens: output.usage.input_tokens,
            output_tokens: output.usage.output_tokens,
            turn,
            elapsed_ms,
        });

        messages.push(Message::assistant(
            output.text.clone(),
            output.tool_calls.clone(),
        ));

        if opts.no_tools || output.tool_calls.is_empty() {
            let _ = events.send(Event::Done {
                finish_reason: output.finish_reason,
            });
            return Ok(total_usage);
        }

        for tc in &output.tool_calls {
            let _ = events.send(Event::ToolCall {
                id: tc.id.clone(),
                name: tc.name.clone(),
                arguments: tc.arguments.clone(),
            });

            let tool_msg = if tc.name == "bash" {
                let cmd_str = tc
                    .arguments
                    .get("command")
                    .and_then(|v| v.as_str())
                    .unwrap_or("");
                let timeout = tc
                    .arguments
                    .get("timeout_secs")
                    .and_then(|v| v.as_u64())
                    .unwrap_or(opts.bash_timeout_secs);

                let res = match opts.sandbox.as_deref() {
                    Some(sb) => run_bash_with_sandbox(cmd_str, &opts.cwd, timeout, sb).await,
                    None => run_bash(cmd_str, &opts.cwd, timeout).await,
                };
                let _ = events.send(Event::ToolResult {
                    id: tc.id.clone(),
                    exit_code: res.exit_code,
                    duration_ms: res.duration_ms,
                    output_preview: res.output_preview.clone(),
                    spilled_path: res.spilled_path.clone(),
                });

                let meter_footer = format_meter_footer(
                    res.exit_code,
                    res.duration_ms,
                    output.usage.input_tokens,
                    output.usage.output_tokens,
                    turn,
                    started.elapsed().as_millis() as u64,
                );

                if res.output_for_model.is_empty() {
                    meter_footer
                } else {
                    format!("{}\n{}", res.output_for_model.trim_end(), meter_footer)
                }
            } else {
                let err_text = format!("unknown tool '{}'", tc.name);
                let _ = events.send(Event::ToolResult {
                    id: tc.id.clone(),
                    exit_code: 1,
                    duration_ms: 0,
                    output_preview: err_text.clone(),
                    spilled_path: None,
                });
                err_text
            };

            messages.push(Message::tool_result(tc.id.clone(), tool_msg));
        }
    }
}

fn format_meter_footer(
    exit_code: i32,
    duration_ms: u64,
    input_tokens: u64,
    output_tokens: u64,
    turn: u32,
    elapsed_ms: u64,
) -> String {
    let elapsed_s = elapsed_ms as f64 / 1000.0;
    format!(
        "[exit: {exit_code} | {duration_ms}ms | tokens: {input_tokens}in/{output_tokens}out | turn: {turn} | elapsed: {elapsed_s:.1}s]"
    )
}

/// Summarize a conversation into a compact context message using the active model.
pub async fn compact_conversation(
    opts: &AgentOptions,
    messages: &[Message],
    instruction: Option<&str>,
) -> Result<(Vec<Message>, Usage), CoreError> {
    let non_system: Vec<&Message> = messages.iter().filter(|m| m.role != Role::System).collect();
    if non_system.is_empty() {
        return Err(CoreError::Usage("nothing to compact".to_string()));
    }

    let client = shared_http_client()?;

    let mut transcript = String::new();
    for msg in &non_system {
        let label = match msg.role {
            Role::User => "USER",
            Role::Assistant => "ASSISTANT",
            Role::Tool => "TOOL",
            Role::System => "SYSTEM",
        };
        if !msg.content.trim().is_empty() {
            transcript.push_str(&format!("[{label}]\n{}\n\n", msg.content.trim()));
        }
        for tc in &msg.tool_calls {
            transcript.push_str(&format!("[TOOL_CALL:{}]\n{}\n\n", tc.name, tc.arguments));
        }
    }

    let mut prompt = String::from(
        "Summarize the following conversation into a concise, high-signal working context so we can continue seamlessly. \
         Preserve key decisions, exact file paths, commands/errors, current state, and open tasks. Omit fluff.",
    );
    if let Some(extra) = instruction
        && !extra.trim().is_empty()
    {
        prompt.push_str("\n\nAdditional focus: ");
        prompt.push_str(extra.trim());
    }
    prompt.push_str("\n\n---\n\n");
    prompt.push_str(&transcript);

    let req_messages = [Message::user(prompt)];
    let req = CompletionRequest {
        model: &opts.model,
        messages: &req_messages,
        tools: &[],
        reasoning: opts.reasoning,
    };

    let (tx, _rx) = mpsc::unbounded_channel();
    let output = stream_completion(client, &opts.endpoint, &req, &tx).await?;
    let summary = output.text.trim().to_string();
    if summary.is_empty() {
        return Err(CoreError::Provider("empty compaction summary".to_string()));
    }

    let mut compacted = Vec::new();
    if let Some(sys) = messages.iter().find(|m| m.role == Role::System) {
        compacted.push(sys.clone());
    }
    compacted.push(Message::user(format!(
        "[Compacted conversation summary]\n\n{summary}"
    )));
    compacted.push(Message::assistant(
        "Understood. I have the compacted context and am ready to continue.",
        Vec::new(),
    ));

    Ok((compacted, output.usage))
}
