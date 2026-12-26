mod acp;
mod tui;

use clap::error::ErrorKind;
use clap::{Parser, Subcommand};
use mu_core::{
    AgentOptions, AuthEntry, AuthStore, Config, CoreError, DecisionQuestion, DecisionRequest,
    EndpointConfig, Event, ImageAttachment, JsonSchemaFormat, Message, ModelRef, ReasoningLevel,
    Role, SandboxMode, SandboxPolicy, SandboxSession, SessionHandle, attach_opencode_session,
    build_single_question_map, compact_conversation, generate_opencode_session_id,
    list_models_with_options, load_image_for_model, login_codex_headless, login_codex_pkce,
    login_copilot, login_kimi_oauth, login_meta, login_xai, parse_questions_json,
    resolve_builtin_coding_plan_endpoint, resolve_builtin_opencode_go_endpoint,
    resolve_builtin_openrouter_endpoint, resolve_codex_endpoint, resolve_copilot_endpoint,
    resolve_kimi_oauth_endpoint, resolve_meta_endpoint, resolve_model_fuzzy,
    resolve_xai_endpoint, run_agent_turn, run_agent_turn_with_images, run_bash,
    run_bash_with_sandbox, run_decision,
};
use std::collections::HashSet;
use std::io::{BufRead, IsTerminal, Read, Write};
use std::path::Path;
use std::process::{Command, ExitCode, Stdio};
use std::str::FromStr;
use std::sync::Arc;
use std::time::Instant;
use tokio::sync::mpsc;

#[cfg(unix)]
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};

#[derive(Debug, Parser)]
#[command(name = "mu", version, about = "Fast minimal personal agent harness")]
struct Cli {
    #[command(subcommand)]
    command: Option<Commands>,

    /// One-shot prompt text (exits after one turn)
    #[arg(short = 'p', long = "prompt")]
    prompt: Option<String>,

    /// Explicit provider/model, alias, or fuzzy query (optional :reasoning suffix)
    #[arg(short = 'm', long = "model", global = true)]
    model: Option<String>,

    /// Reasoning effort: off, low, medium, high
    #[arg(long = "reasoning", global = true)]
    reasoning: Option<String>,

    /// Replace the default system prompt (prefix with @ to read from a file)
    #[arg(long = "system-prompt", global = true)]
    system_prompt: Option<String>,

    /// Append text or @file contents to the system prompt (repeatable)
    #[arg(long = "append-system-prompt", global = true)]
    append_system_prompt: Vec<String>,

    /// Disable all tools and execute a single turn
    #[arg(long = "no-tools", global = true)]
    no_tools: bool,

    /// Keep conversation strictly in memory; write no session files
    #[arg(long = "no-session", global = true)]
    no_session: bool,

    /// Ignore config.toml and AGENTS.md; requires --model
    #[arg(long = "no-config", global = true)]
    no_config: bool,

    /// Hermetic pipe shorthand (equivalent to --no-tools --no-session --no-config)
    #[arg(long = "pipe")]
    pipe: bool,

    /// Emit structured JSONL events to stdout
    #[arg(long = "jsonl")]
    jsonl: bool,

    /// Enforce structured JSON output matching a JSON Schema (inline JSON, file path, or @file)
    #[arg(long = "json-schema", global = true)]
    json_schema: Option<String>,

    /// HTTP request and stream idle timeout in seconds (default: 120)
    #[arg(long = "timeout", global = true)]
    timeout: Option<u64>,

    /// Max retries on transient HTTP/network errors (default: 2, 0 disables)
    #[arg(long = "retries", global = true)]
    retries: Option<u32>,

    /// Maximum model turns per prompt before stopping (must be >= 1)
    #[arg(long = "max-turns", global = true)]
    max_turns: Option<u32>,

    /// Maximum output tokens per model response (must be >= 1)
    #[arg(long = "max-tokens", global = true)]
    max_tokens: Option<u32>,

    /// Sampling temperature (0.0 to 2.0; omitted when unset)
    #[arg(long = "temperature", global = true)]
    temperature: Option<f64>,

    /// Attach a local image file (PNG, JPEG, GIF, or WEBP); repeatable
    #[arg(long = "image")]
    images: Vec<String>,

    /// Override default bash tool timeout in seconds
    #[arg(long = "bash-timeout", global = true)]
    bash_timeout: Option<u64>,

    /// Sandbox mode for bash execution: unrestricted (default), workspace, read-only
    #[arg(long = "sandbox", global = true)]
    sandbox: Option<String>,

    /// Allow network access in workspace sandbox mode
    #[arg(long = "network", conflicts_with = "no_network", global = true)]
    network: bool,

    /// Deny network access in workspace sandbox mode (overrides config.toml)
    #[arg(long = "no-network", conflicts_with = "network", global = true)]
    no_network: bool,

    /// Resume the most recent session for the current working directory
    #[arg(short = 'c', long = "continue")]
    continue_session: bool,

    /// Pick a saved session for the current directory to resume
    #[arg(short = 'r', long = "resume")]
    resume_session: bool,

    /// Resume or create a specific JSONL session (ID or file path)
    #[arg(long = "session")]
    session: Option<String>,

    /// Force line-oriented REPL mode even when stdin is not a TTY
    #[arg(long = "repl", hide = true)]
    repl: bool,

    /// Initial prompt (supports @file references; stays interactive in a TTY)
    #[arg(value_name = "PROMPT")]
    initial_prompt: Vec<String>,
}

#[derive(Debug, Subcommand)]
enum Commands {
    /// Manage provider authentication in isolated auth.json
    Auth {
        #[command(subcommand)]
        action: AuthCommands,
    },
    /// List available models
    Models {
        /// Filter by provider name
        #[arg(long = "provider")]
        provider: Option<String>,
        /// Output as JSON
        #[arg(long = "json")]
        json: bool,
        /// Bypass local cache and fetch fresh model lists
        #[arg(long = "refresh")]
        refresh: bool,
    },
    /// Run an Agent Client Protocol (ACP) JSON-RPC 2.0 server over stdio
    Acp,
    /// Evaluate typed decision questions via OpenRouter Decisions API
    Decide {
        /// Binary yes/no predicate question
        #[arg(
            long = "predicate",
            conflicts_with_all = ["choice", "score", "questions", "question"]
        )]
        predicate: Option<String>,
        /// Question prompt for --choice or --score
        #[arg(short = 'q', long = "question", conflicts_with_all = ["predicate", "questions"])]
        question: Option<String>,
        /// Closed choice options (label or label=description); pass at least 2
        #[arg(
            long = "choice",
            num_args = 2..,
            conflicts_with_all = ["predicate", "score", "questions"]
        )]
        choice: Option<Vec<String>>,
        /// Ordered ordinal score levels (label or label=description); pass at least 2
        #[arg(
            long = "score",
            num_args = 2..,
            conflicts_with_all = ["predicate", "choice", "questions"]
        )]
        score: Option<Vec<String>>,
        /// Multiple questions as JSON string, file path, or @file
        #[arg(
            long = "questions",
            conflicts_with_all = ["predicate", "question", "choice", "score", "name"]
        )]
        questions: Option<String>,
        /// Answer key name in single-question mode (default: result)
        #[arg(long = "name", default_value = "result", conflicts_with = "questions")]
        name: String,
        /// Input state text or @file (mutually exclusive with piped stdin)
        #[arg(long = "state")]
        state: Option<String>,
        /// Attach a local image file (PNG, JPEG, GIF, or WEBP); repeatable
        #[arg(long = "image")]
        images: Vec<String>,
        /// Print raw upstream JSON response without normalization
        #[arg(long = "raw")]
        raw: bool,
    },
}

#[derive(Debug, Subcommand)]
enum AuthCommands {
    /// Sign in or store credentials for a provider
    Login {
        /// Provider name (codex, copilot, openrouter, or custom provider)
        provider: String,
        /// Use device/headless login flow (for OAuth providers)
        #[arg(long = "device")]
        device: bool,
        /// GitHub Enterprise URL/domain for Copilot Enterprise (e.g. company.ghe.com)
        #[arg(long = "enterprise")]
        enterprise: Option<String>,
        /// Provide API key directly (for API-key providers)
        #[arg(long = "api-key")]
        api_key: Option<String>,
    },
    /// Remove stored credentials for a provider
    Logout {
        /// Provider name
        provider: String,
    },
    /// Show local authentication status (no network call)
    Status {
        /// Output as JSON
        #[arg(long = "json")]
        json: bool,
    },
    /// Print raw bearer token or API key for a provider (refreshes OAuth if expired)
    PrintToken {
        /// Provider name (codex, copilot, openrouter, or custom provider)
        provider: String,
    },
}

fn main() -> ExitCode {
    let cli = match Cli::try_parse() {
        Ok(c) => c,
        Err(err) => {
            if matches!(err.kind(), ErrorKind::DisplayHelp | ErrorKind::DisplayVersion) {
                let _ = err.print();
                return ExitCode::SUCCESS;
            }
            let reason = first_clap_reason(&err);
            eprintln!("error: {reason}");
            return ExitCode::from(2);
        }
    };

    // Handle pure synchronous auth subcommands without starting Tokio.
    if let Some(Commands::Auth {
        action: AuthCommands::Status { json },
    }) = &cli.command
    {
        let res = (|| -> Result<(), CoreError> {
            let store = AuthStore::load()?;
            let statuses = store.status_list();
            if *json {
                let rendered = serde_json::to_string_pretty(&statuses)
                    .map_err(|e| CoreError::Io(e.to_string()))?;
                println!("{rendered}");
            } else {
                for st in statuses {
                    let state = if st.signed_in {
                        "signed-in"
                    } else {
                        "signed-out"
                    };
                    println!("{}: {state} ({})", st.provider, st.auth_type);
                }
            }
            Ok(())
        })();
        return match res {
            Ok(()) => ExitCode::SUCCESS,
            Err(err) => {
                eprintln!("error: {err}");
                ExitCode::from(err.exit_code() as u8)
            }
        };
    }

    if let Some(Commands::Auth {
        action: AuthCommands::Logout { provider },
    }) = &cli.command
    {
        let res = AuthStore::update(|store| Ok(store.remove(provider)));
        return match res {
            Ok(removed) => {
                if removed {
                    eprintln!("removed credentials for {provider}");
                } else {
                    eprintln!("no credentials stored for {provider}");
                }
                ExitCode::SUCCESS
            }
            Err(err) => {
                eprintln!("error: {err}");
                ExitCode::from(err.exit_code() as u8)
            }
        };
    }

    let rt = match tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    {
        Ok(rt) => rt,
        Err(err) => {
            eprintln!("error: failed to initialize async runtime: {err}");
            return ExitCode::from(1);
        }
    };

    let jsonl = cli.jsonl;
    match rt.block_on(run(cli)) {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            if jsonl {
                let ev = Event::Error {
                    code: err.code().to_string(),
                    message: err.to_string(),
                };
                if let Ok(line) = serde_json::to_string(&ev) {
                    println!("{line}");
                }
            }
            eprintln!("error: {err}");
            ExitCode::from(err.exit_code() as u8)
        }
    }
}

async fn resolve_model_spec(
    raw: &str,
    config: &Config,
    auth: &AuthStore,
) -> Result<(ModelRef, Option<ReasoningLevel>), CoreError> {
    let expanded = config.resolve_model_alias(raw);
    let (base, suffix_reasoning) = ModelRef::split_reasoning_suffix(&expanded);

    if base.contains('/') {
        let model_ref = ModelRef::parse(base)?;
        return Ok((model_ref, suffix_reasoning));
    }

    let models = list_models_with_options(config, auth, None, false, false).await?;
    let Some(matched_id) = resolve_model_fuzzy(base, &models) else {
        return Err(CoreError::Usage(format!(
            "invalid model '{raw}' (expected <provider>/<model>, configured alias, or matching model name)"
        )));
    };
    let model_ref = ModelRef::parse(&matched_id)?;
    Ok((model_ref, suffix_reasoning))
}

async fn resolve_endpoint_for_model(
    config: &Config,
    auth: &AuthStore,
    model_ref: &ModelRef,
) -> Result<EndpointConfig, CoreError> {
    let stored_key = auth.get_api_key(&model_ref.provider);
    if let Some(custom) =
        config.resolve_custom_provider(&model_ref.provider, stored_key.clone())?
    {
        return Ok(custom);
    }

    if model_ref.provider == "kimi"
        && matches!(
            auth.providers.get("kimi"),
            Some(AuthEntry::Oauth { .. })
        )
    {
        return resolve_kimi_oauth_endpoint().await;
    }

    if let Some(plan) = resolve_builtin_coding_plan_endpoint(&model_ref.provider, stored_key.clone())?
    {
        return Ok(plan);
    }

    match model_ref.provider.as_str() {
        "openrouter" => resolve_builtin_openrouter_endpoint(stored_key),
        "opencode-go" => resolve_builtin_opencode_go_endpoint(stored_key, &model_ref.model),
        "codex" => resolve_codex_endpoint().await,
        "copilot" => resolve_copilot_endpoint(Some(&model_ref.model)).await,
        "xai" => resolve_xai_endpoint().await,
        "meta" => resolve_meta_endpoint().await,
        other => Err(CoreError::Usage(format!("unknown provider '{other}'"))),
    }
}

async fn run(mut cli: Cli) -> Result<(), CoreError> {
    if cli.pipe {
        cli.no_tools = true;
        cli.no_session = true;
        cli.no_config = true;
    }

    if let Some(cmd) = cli.command {
        return match cmd {
            Commands::Acp => {
                let cfg = if cli.no_config {
                    Config::default()
                } else {
                    Config::load()?
                };
                let max_tokens = cli.max_tokens.or(cfg.max_tokens);
                if max_tokens == Some(0) {
                    return Err(CoreError::Usage(
                        "--max-tokens must be at least 1".to_string(),
                    ));
                }
                let temperature = cli.temperature.or(cfg.temperature);
                if let Some(t) = temperature
                    && (!t.is_finite() || !(0.0..=2.0).contains(&t))
                {
                    return Err(CoreError::Usage(
                        "--temperature must be between 0.0 and 2.0".to_string(),
                    ));
                }
                let max_turns = cli.max_turns.or(cfg.max_turns);
                if max_turns == Some(0) {
                    return Err(CoreError::Usage(
                        "--max-turns must be at least 1".to_string(),
                    ));
                }
                let request_timeout_secs = cli
                    .timeout
                    .unwrap_or_else(|| cfg.request_timeout_secs());
                if request_timeout_secs == 0 {
                    return Err(CoreError::Usage(
                        "--timeout must be at least 1 second".to_string(),
                    ));
                }
                let reasoning = cli
                    .reasoning
                    .as_deref()
                    .map(ReasoningLevel::from_str)
                    .transpose()?;
                let sandbox_mode = cli
                    .sandbox
                    .as_deref()
                    .map(SandboxMode::from_str)
                    .transpose()?;
                let network_override = if cli.network {
                    Some(true)
                } else if cli.no_network {
                    Some(false)
                } else {
                    None
                };
                acp::run_acp_server(acp::AcpDefaults {
                    model: cli.model,
                    reasoning,
                    system_prompt: resolve_system_prompt(cli.system_prompt.as_deref())?,
                    append_system_prompt: resolve_append_system_prompts(&cli.append_system_prompt)?,
                    no_tools: cli.no_tools,
                    no_session: cli.no_session,
                    no_config: cli.no_config,
                    bash_timeout_secs: cli.bash_timeout.unwrap_or_else(|| cfg.bash_timeout_secs()),
                    request_timeout_secs,
                    max_retries: cli.retries.unwrap_or_else(|| cfg.max_retries()),
                    max_turns,
                    max_tokens,
                    temperature,
                    json_schema: resolve_json_schema(cli.json_schema.as_deref())?,
                    sandbox_mode,
                    network_override,
                })
                .await
            }
            Commands::Decide {
                predicate,
                question,
                choice,
                score,
                questions,
                name,
                state,
                images,
                raw,
            } => {
                run_decide_command(DecideArgs {
                    model: cli.model,
                    no_config: cli.no_config,
                    timeout: cli.timeout,
                    retries: cli.retries,
                    predicate,
                    question,
                    choice,
                    score,
                    questions,
                    name,
                    state,
                    images,
                    raw,
                })
                .await
            }
            other => run_subcommand(other, cli.no_config).await,
        };
    }

    let mut config = if cli.no_config {
        Config::default()
    } else {
        Config::load()?
    };

    let auth = AuthStore::load()?;
    let stdin_is_tty = std::io::stdin().is_terminal();
    let stdout_is_tty = std::io::stdout().is_terminal();

    let model_str = match cli.model {
        Some(m) => m,
        None if cli.no_config => {
            return Err(CoreError::Usage(
                "--model is required when --no-config is set".to_string(),
            ));
        }
        None => match config.default_model.clone() {
            Some(m) => m,
            None if stdin_is_tty && stdout_is_tty && !cli.repl && !cli.jsonl => {
                let models =
                    list_models_with_options(&config, &auth, None, !cli.no_config, false).await?;
                let chosen = tui::pick_model_interactive("Select default model", &models)?;
                config.save_default_model(&chosen)?;
                eprintln!("saved default_model = \"{chosen}\"");
                chosen
            }
            None => {
                return Err(CoreError::Usage(
                    "no model specified (pass --model <provider>/<model> or set default_model in config.toml)"
                        .to_string(),
                ));
            }
        },
    };

    let (mut model_ref, model_suffix_reasoning) =
        resolve_model_spec(&model_str, &config, &auth).await?;
    let cli_reasoning = cli
        .reasoning
        .as_deref()
        .map(ReasoningLevel::from_str)
        .transpose()?;
    let reasoning = cli_reasoning
        .or(model_suffix_reasoning)
        .or(config.default_reasoning);
    let bash_timeout_secs = cli.bash_timeout.unwrap_or_else(|| config.bash_timeout_secs());
    let request_timeout_secs = cli
        .timeout
        .unwrap_or_else(|| config.request_timeout_secs());
    if request_timeout_secs == 0 {
        return Err(CoreError::Usage(
            "--timeout must be at least 1 second".to_string(),
        ));
    }
    let max_retries = cli.retries.unwrap_or_else(|| config.max_retries());
    let max_turns = cli.max_turns.or(config.max_turns);
    if max_turns == Some(0) {
        return Err(CoreError::Usage(
            "--max-turns must be at least 1".to_string(),
        ));
    }
    let max_tokens = cli.max_tokens.or(config.max_tokens);
    if max_tokens == Some(0) {
        return Err(CoreError::Usage(
            "--max-tokens must be at least 1".to_string(),
        ));
    }
    let temperature = cli.temperature.or(config.temperature);
    if let Some(t) = temperature
        && (!t.is_finite() || !(0.0..=2.0).contains(&t))
    {
        return Err(CoreError::Usage(
            "--temperature must be between 0.0 and 2.0".to_string(),
        ));
    }
    let json_schema = resolve_json_schema(cli.json_schema.as_deref())?;
    let cwd = std::env::current_dir()?;

    let sandbox_mode_override = cli
        .sandbox
        .as_deref()
        .map(SandboxMode::from_str)
        .transpose()?;
    let network_override = if cli.network {
        Some(true)
    } else if cli.no_network {
        Some(false)
    } else {
        None
    };

    let sandbox = if cli.no_tools {
        None
    } else {
        let policy = SandboxPolicy::from_config(
            &config.sandbox,
            &cwd,
            sandbox_mode_override,
            network_override,
        )?;
        Some(Arc::new(SandboxSession::new(policy)?))
    };

    let system_prompt = resolve_system_prompt(cli.system_prompt.as_deref())?;
    let append_system_prompt = resolve_append_system_prompts(&cli.append_system_prompt)?;
    let mut endpoint = resolve_endpoint_for_model(&config, &auth, &model_ref).await?;

    let (mut session_handle, mut messages): (Option<SessionHandle>, Vec<Message>) =
        if cli.no_session {
            (None, Vec::new())
        } else if let Some(ref s) = cli.session {
            let (h, msgs) = SessionHandle::open_or_create(s, &cwd, &model_ref.display())?;
            (Some(h), msgs)
        } else if cli.resume_session {
            if !(stdin_is_tty && stdout_is_tty) {
                return Err(CoreError::Usage(
                    "--resume requires an interactive terminal (use --continue or --session <id>)"
                        .to_string(),
                ));
            }
            let sessions = SessionHandle::list_for_cwd(&cwd)?;
            let chosen = tui::pick_session_interactive("Resume session", &sessions)?;
            let (h, msgs) = SessionHandle::open_or_create(&chosen, &cwd, &model_ref.display())?;
            eprintln!("resumed session {} ({} messages)", h.id, msgs.len());
            (Some(h), msgs)
        } else if cli.continue_session {
            match SessionHandle::find_latest_for_cwd(&cwd)? {
                Some((h, msgs)) => (Some(h), msgs),
                None => (
                    Some(SessionHandle::create_new(&cwd, &model_ref.display())?),
                    Vec::new(),
                ),
            }
        } else {
            (
                Some(SessionHandle::create_new(&cwd, &model_ref.display())?),
                Vec::new(),
            )
        };

    let opencode_session_id = session_handle
        .as_ref()
        .map(|h| h.id.clone())
        .unwrap_or_else(generate_opencode_session_id);
    attach_opencode_session(&mut endpoint, &opencode_session_id);

    let mut opts = AgentOptions {
        endpoint,
        model: model_ref.model.clone(),
        cwd,
        custom_system_prompt: system_prompt,
        append_system_prompt,
        reasoning,
        no_tools: cli.no_tools,
        no_config: cli.no_config,
        bash_timeout_secs,
        request_timeout_secs,
        max_retries,
        max_turns,
        max_tokens,
        temperature,
        json_schema,
        sandbox,
    };

    let positional_prompt = if cli.initial_prompt.is_empty() {
        None
    } else {
        Some(cli.initial_prompt.join(" "))
    };

    if cli.prompt.is_none() && !cli.repl && !cli.jsonl && stdin_is_tty && stdout_is_tty {
        run_interactive_tui(
            &mut config,
            &mut model_ref,
            &mut opts,
            &mut session_handle,
            &mut messages,
            cli.no_session,
            positional_prompt,
        )
        .await
    } else if cli.prompt.is_none() && (cli.repl || (!cli.jsonl && stdin_is_tty)) {
        run_plain_repl(
            &mut config,
            &mut model_ref,
            &mut opts,
            &mut session_handle,
            &mut messages,
            cli.no_session,
            cli.jsonl,
            positional_prompt,
        )
        .await
    } else {
        let combined_prompt = match (cli.prompt, positional_prompt) {
            (Some(p), Some(pos)) => Some(format!("{p}\n\n{pos}")),
            (Some(p), None) => Some(p),
            (None, Some(pos)) => Some(pos),
            (None, None) => None,
        };
        let raw_prompt = read_user_prompt(combined_prompt)?;
        let user_prompt = if opts.no_tools {
            raw_prompt
        } else {
            expand_at_files(&raw_prompt, &opts.cwd, opts.sandbox.as_deref())
        };
        let mut attached_images = Vec::with_capacity(cli.images.len());
        for img_path in &cli.images {
            let loaded = load_image_for_model(img_path, &opts.cwd, opts.sandbox.as_deref())
                .map_err(CoreError::Usage)?;
            attached_images.push(loaded.attachment);
        }
        run_single_turn_with_images(
            &opts,
            &mut session_handle,
            &mut messages,
            user_prompt,
            attached_images,
            cli.jsonl,
            !cli.no_tools,
            None,
        )
        .await
        .map(|_| ())
    }
}

enum SlashOutcome {
    NotSlash,
    Handled,
    RunPrompt(String),
    Exit,
}

async fn handle_slash_command(
    input: &str,
    config: &mut Config,
    model_ref: &mut ModelRef,
    opts: &mut AgentOptions,
    session_handle: &mut Option<SessionHandle>,
    messages: &mut Vec<Message>,
    no_session: bool,
    interactive_tty: bool,
) -> Result<SlashOutcome, CoreError> {
    if !input.starts_with('/') {
        return Ok(SlashOutcome::NotSlash);
    }

    let mut parts = input.split_whitespace();
    let cmd = parts.next().unwrap_or("");
    let arg = parts.next();
    let rest = input[cmd.len()..].trim();

    match cmd {
        "/exit" | "/quit" => Ok(SlashOutcome::Exit),
        "/help" => {
            eprintln!(
                "Commands:\n  \
                 /model [provider/model|alias|query]      Switch model (opens picker if omitted)\n  \
                 /default                                 Save current model as default in config.toml\n  \
                 /reasoning <off|low|medium|high|default> Set reasoning level (Shift+Tab cycles)\n  \
                 /skill [name] [prompt]                   Load a skill from ./skills or ~/.agents/skills\n  \
                 /resume                                  Pick and resume a saved session for cwd\n  \
                 /compact [focus]                         Summarize conversation into compact context\n  \
                 /copy                                    Copy last assistant response to clipboard\n  \
                 /clear                                   Clear context & start fresh session\n  \
                 /exit                                    Exit\n\
                 Shortcuts & syntax:\n  \
                 Shift+Tab  Cycle reasoning level    Ctrl+G  Edit prompt in $EDITOR\n  \
                 !cmd       Run shell & add output   !!cmd   Run shell (not added to context)\n  \
                 @path      Attach file contents inline"
            );
            Ok(SlashOutcome::Handled)
        }
        "/skill" => {
            if opts.no_config {
                eprintln!("error: cannot load skills when --no-config is set");
                return Ok(SlashOutcome::Handled);
            }
            let skills = tui::discover_skills(&opts.cwd);
            let (skill_name, inline_prompt) = match arg {
                Some(name) => {
                    let after_name = rest
                        .strip_prefix(name)
                        .map(str::trim)
                        .unwrap_or("")
                        .to_string();
                    (name.to_string(), after_name)
                }
                None if interactive_tty => {
                    match tui::pick_skill_interactive("Load skill", &skills) {
                        Ok(chosen) => (chosen, String::new()),
                        Err(CoreError::Interrupted) => return Ok(SlashOutcome::Handled),
                        Err(e) => return Err(e),
                    }
                }
                None => {
                    if skills.is_empty() {
                        eprintln!("no skills found in ./skills or ~/.agents/skills");
                    } else {
                        for (name, _) in &skills {
                            eprintln!("  {name}");
                        }
                    }
                    return Ok(SlashOutcome::Handled);
                }
            };

            let Some((_, path)) = skills.iter().find(|(n, _)| n == &skill_name) else {
                eprintln!("error: skill '{skill_name}' not found");
                return Ok(SlashOutcome::Handled);
            };
            let content = std::fs::read_to_string(path).map_err(|e| {
                CoreError::Io(format!("failed to read skill '{skill_name}': {e}"))
            })?;
            let skill_msg = Message::user(format!(
                "[Loaded skill: {skill_name}]\n\n{}",
                content.trim()
            ));
            messages.push(skill_msg.clone());
            if let Some(handle) = session_handle.as_mut() {
                handle.append_messages(&[skill_msg])?;
            }
            eprintln!("loaded skill {skill_name} ({} bytes)", content.len());
            if !inline_prompt.is_empty() {
                return Ok(SlashOutcome::RunPrompt(inline_prompt));
            }
            Ok(SlashOutcome::Handled)
        }
        "/default" => {
            if opts.no_config {
                eprintln!("error: cannot save default model when --no-config is set");
            } else {
                let current = model_ref.display();
                config.save_default_model(&current)?;
                eprintln!("saved default_model = \"{current}\"");
            }
            Ok(SlashOutcome::Handled)
        }
        "/clear" => {
            messages.clear();
            if !no_session {
                let h = SessionHandle::create_new(&opts.cwd, &model_ref.display())?;
                attach_opencode_session(&mut opts.endpoint, &h.id);
                *session_handle = Some(h);
            } else {
                attach_opencode_session(&mut opts.endpoint, &generate_opencode_session_id());
            }
            eprintln!("context cleared");
            Ok(SlashOutcome::Handled)
        }
        "/resume" => {
            if no_session {
                eprintln!("error: cannot resume sessions when --no-session is set");
                return Ok(SlashOutcome::Handled);
            }
            if !interactive_tty {
                eprintln!("error: /resume requires an interactive terminal");
                return Ok(SlashOutcome::Handled);
            }
            let sessions = SessionHandle::list_for_cwd(&opts.cwd)?;
            let chosen = match tui::pick_session_interactive("Resume session", &sessions) {
                Ok(p) => p,
                Err(CoreError::Interrupted) => return Ok(SlashOutcome::Handled),
                Err(e) => return Err(e),
            };
            let (handle, loaded) =
                SessionHandle::open_or_create(&chosen, &opts.cwd, &model_ref.display())?;
            eprintln!("resumed session {} ({} messages)", handle.id, loaded.len());
            attach_opencode_session(&mut opts.endpoint, &handle.id);
            *session_handle = Some(handle);
            *messages = loaded;
            Ok(SlashOutcome::Handled)
        }
        "/compact" => {
            let before = messages.len();
            let focus = if rest.is_empty() { None } else { Some(rest) };
            eprintln!("compacting {before} messages...");
            let (compacted, usage) = compact_conversation(opts, messages, focus).await?;
            let after = compacted.len();
            *messages = compacted;
            if let Some(handle) = session_handle.as_mut() {
                handle.append_compaction(messages)?;
                handle.append_usage(&usage)?;
            }
            eprintln!(
                "compacted {before} -> {after} messages ({}in/{}out tok)",
                usage.input_tokens, usage.output_tokens
            );
            Ok(SlashOutcome::Handled)
        }
        "/copy" => {
            let Some(last) = messages
                .iter()
                .rev()
                .find(|m| m.role == Role::Assistant && !m.content.trim().is_empty())
            else {
                eprintln!("error: no assistant response to copy");
                return Ok(SlashOutcome::Handled);
            };
            copy_to_clipboard(&last.content)?;
            eprintln!("copied last response ({} chars)", last.content.chars().count());
            Ok(SlashOutcome::Handled)
        }
        "/reasoning" => {
            match arg {
                None => {
                    let cur = opts
                        .reasoning
                        .map(|r| format!("{r:?}").to_ascii_lowercase())
                        .unwrap_or_else(|| "default".to_string());
                    eprintln!("reasoning: {cur}");
                }
                Some("default") => {
                    opts.reasoning = None;
                    eprintln!("reasoning: default");
                }
                Some(level) => {
                    let parsed = ReasoningLevel::from_str(level)?;
                    opts.reasoning = Some(parsed);
                    eprintln!("reasoning: {}", format!("{parsed:?}").to_ascii_lowercase());
                }
            }
            Ok(SlashOutcome::Handled)
        }
        "/model" => {
            let auth = AuthStore::load()?;
            let chosen = match arg {
                Some(spec) => spec.to_string(),
                None if interactive_tty => {
                    let models =
                        list_models_with_options(config, &auth, None, !opts.no_config, false)
                            .await?;
                    match tui::pick_model_interactive("Switch model", &models) {
                        Ok(m) => m,
                        Err(CoreError::Interrupted) => return Ok(SlashOutcome::Handled),
                        Err(e) => return Err(e),
                    }
                }
                None => {
                    eprintln!("model: {}", model_ref.display());
                    return Ok(SlashOutcome::Handled);
                }
            };
            let (new_ref, suffix_reasoning) = resolve_model_spec(&chosen, config, &auth).await?;
            let mut new_ep = resolve_endpoint_for_model(config, &auth, &new_ref).await?;
            let sid = session_handle
                .as_ref()
                .map(|h| h.id.clone())
                .or_else(|| {
                    opts.endpoint
                        .extra_headers
                        .iter()
                        .find(|(k, _)| k.eq_ignore_ascii_case("x-opencode-session"))
                        .map(|(_, v)| v.clone())
                })
                .unwrap_or_else(generate_opencode_session_id);
            attach_opencode_session(&mut new_ep, &sid);
            opts.endpoint = new_ep;
            opts.model = new_ref.model.clone();
            if let Some(level) = suffix_reasoning {
                opts.reasoning = Some(level);
            }
            *model_ref = new_ref;
            eprintln!("model: {}", model_ref.display());
            Ok(SlashOutcome::Handled)
        }
        other => {
            if !opts.no_config
                && let Some(skill_name) = other.strip_prefix('/')
                && !skill_name.is_empty()
            {
                let skills = tui::discover_skills(&opts.cwd);
                if let Some((_, path)) = skills.iter().find(|(n, _)| n == skill_name) {
                    let content = std::fs::read_to_string(path).map_err(|e| {
                        CoreError::Io(format!("failed to read skill '{skill_name}': {e}"))
                    })?;
                    let skill_msg = Message::user(format!(
                        "[Loaded skill: {skill_name}]\n\n{}",
                        content.trim()
                    ));
                    messages.push(skill_msg.clone());
                    if let Some(handle) = session_handle.as_mut() {
                        handle.append_messages(&[skill_msg])?;
                    }
                    eprintln!("loaded skill {skill_name} ({} bytes)", content.len());
                    if !rest.is_empty() {
                        return Ok(SlashOutcome::RunPrompt(rest.to_string()));
                    }
                    return Ok(SlashOutcome::Handled);
                }
            }
            eprintln!("error: unknown command '{other}' (try /help)");
            Ok(SlashOutcome::Handled)
        }
    }
}

async fn handle_shell_escape(
    input: &str,
    opts: &AgentOptions,
    session_handle: &mut Option<SessionHandle>,
    messages: &mut Vec<Message>,
    tui_styled: bool,
) -> Result<bool, CoreError> {
    let (cmd, add_to_context) = if let Some(rest) = input.strip_prefix("!!") {
        (rest.trim(), false)
    } else if let Some(rest) = input.strip_prefix('!') {
        (rest.trim(), true)
    } else {
        return Ok(false);
    };

    if cmd.is_empty() {
        return Ok(true);
    }

    let res = match opts.sandbox.as_deref() {
        Some(sb) => run_bash_with_sandbox(cmd, &opts.cwd, opts.bash_timeout_secs, sb).await,
        None => run_bash(cmd, &opts.cwd, opts.bash_timeout_secs).await,
    };
    if tui_styled {
        tui::print_shell_escape(
            cmd,
            &res.output_for_model,
            res.exit_code,
            res.duration_ms,
            add_to_context,
        );
    } else {
        if !res.output_for_model.is_empty() {
            eprintln!("{}", res.output_for_model.trim_end());
        }
        let ctx_label = if add_to_context { "added to context" } else { "local only" };
        eprintln!(
            "[exit: {} | {}ms | {}]",
            res.exit_code, res.duration_ms, ctx_label
        );
    }

    if add_to_context {
        let mut content = format!("I ran `{cmd}` (exit {}):", res.exit_code);
        if !res.output_for_model.is_empty() {
            content.push_str("\n```\n");
            content.push_str(res.output_for_model.trim_end());
            content.push_str("\n```");
        }
        let msg = Message::user(content);
        messages.push(msg.clone());
        if let Some(handle) = session_handle.as_mut() {
            handle.append_messages(&[msg])?;
        }
    }

    Ok(true)
}

async fn run_interactive_tui(
    config: &mut Config,
    model_ref: &mut ModelRef,
    opts: &mut AgentOptions,
    session_handle: &mut Option<SessionHandle>,
    messages: &mut Vec<Message>,
    no_session: bool,
    initial_prompt: Option<String>,
) -> Result<(), CoreError> {
    let mut status = tui::StatusInfo {
        model_display: model_ref.display(),
        reasoning: opts.reasoning,
        no_tools: opts.no_tools,
        no_config: opts.no_config,
        sandbox_label: opts.sandbox.as_ref().map(|s| s.policy().label()),
        cwd: opts.cwd.clone(),
        tui: config.tui.clone(),
        input_tokens: 0,
        output_tokens: 0,
        last_elapsed_ms: None,
    };
    let persist_history = !opts.no_config && !no_session;
    let mut history = load_prompt_history(persist_history);
    let mut pending_initial = initial_prompt
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());

    if status.tui.show_header {
        tui::print_welcome_banner(&status);
    }

    loop {
        status.model_display = model_ref.display();
        status.reasoning = opts.reasoning;

        let (prompt, from_initial) = match pending_initial.take() {
            Some(first) => (first, true),
            None => match tui::read_inline_prompt(&mut status, &history)? {
                tui::PromptAction::Exit => break,
                tui::PromptAction::Submit(p) => (p, false),
            },
        };
        opts.reasoning = status.reasoning;

        if history.last().map(String::as_str) != Some(prompt.as_str()) {
            history.push(prompt.clone());
            append_prompt_history(persist_history, &prompt);
        }

        let mut active_prompt = prompt;
        if !from_initial {
            match handle_slash_command(
                &active_prompt,
                config,
                model_ref,
                opts,
                session_handle,
                messages,
                no_session,
                true,
            )
            .await
            {
                Ok(SlashOutcome::Exit) => break,
                Ok(SlashOutcome::Handled) => {
                    if active_prompt.trim() == "/clear" || active_prompt.trim() == "/resume" {
                        status.input_tokens = 0;
                        status.output_tokens = 0;
                        status.last_elapsed_ms = None;
                    }
                    continue;
                }
                Ok(SlashOutcome::RunPrompt(p)) => {
                    active_prompt = p;
                }
                Ok(SlashOutcome::NotSlash) => {
                    if handle_shell_escape(&active_prompt, opts, session_handle, messages, true)
                        .await?
                    {
                        continue;
                    }
                }
                Err(err) => {
                    eprintln!("error: {err}");
                    continue;
                }
            }
        }

        tui::print_user_echo(&active_prompt, &status.tui);
        let expanded = if opts.no_tools {
            active_prompt.clone()
        } else {
            expand_at_files(&active_prompt, &opts.cwd, opts.sandbox.as_deref())
        };
        let started = Instant::now();

        match run_single_turn(
            opts,
            session_handle,
            messages,
            expanded,
            false,
            !opts.no_tools,
            Some(status.tui.show_spinner),
        )
        .await
        {
            Ok(usage) => {
                status.input_tokens = usage.input_tokens;
                status.output_tokens = usage.output_tokens;
                status.last_elapsed_ms = Some(started.elapsed().as_millis() as u64);
            }
            Err(CoreError::Interrupted) => {
                eprintln!("\n[interrupted]");
            }
            Err(err) => {
                eprintln!("error: {err}");
            }
        }
    }

    Ok(())
}

async fn run_single_turn(
    opts: &AgentOptions,
    session_handle: &mut Option<SessionHandle>,
    messages: &mut Vec<Message>,
    user_prompt: String,
    jsonl: bool,
    show_agent_stderr: bool,
    tui_spinner: Option<bool>,
) -> Result<mu_core::Usage, CoreError> {
    run_single_turn_with_images(
        opts,
        session_handle,
        messages,
        user_prompt,
        Vec::new(),
        jsonl,
        show_agent_stderr,
        tui_spinner,
    )
    .await
}

async fn run_single_turn_with_images(
    opts: &AgentOptions,
    session_handle: &mut Option<SessionHandle>,
    messages: &mut Vec<Message>,
    user_prompt: String,
    images: Vec<ImageAttachment>,
    jsonl: bool,
    show_agent_stderr: bool,
    tui_spinner: Option<bool>,
) -> Result<mu_core::Usage, CoreError> {
    let before_len = messages.len();
    let (tx, rx) = mpsc::unbounded_channel::<Event>();

    let render_task = if let Some(show_spinner) = tui_spinner {
        tokio::spawn(tui::render_tui_stream(rx, show_spinner))
    } else {
        tokio::spawn(async move {
            let mut rx = rx;
            while let Some(ev) = rx.recv().await {
                if jsonl {
                    let mut stdout = std::io::stdout().lock();
                    if let Ok(line) = serde_json::to_string(&ev) {
                        let _ = writeln!(stdout, "{line}");
                        let _ = stdout.flush();
                    }
                    continue;
                }
                match ev {
                    Event::TextDelta { text } => {
                        let mut stdout = std::io::stdout().lock();
                        let _ = write!(stdout, "{text}");
                        let _ = stdout.flush();
                    }
                    Event::ToolCall {
                        name, arguments, ..
                    } if show_agent_stderr => {
                        let summary = arguments
                            .get("command")
                            .or_else(|| arguments.get("path"))
                            .and_then(|v| v.as_str())
                            .unwrap_or("");
                        if name == "bash" {
                            eprintln!("[tool:{name}] $ {summary}");
                        } else {
                            eprintln!("[tool:{name}] {summary}");
                        }
                    }
                    Event::ToolResult {
                        exit_code,
                        duration_ms,
                        spilled_path,
                        ..
                    } if show_agent_stderr => {
                        if let Some(p) = spilled_path {
                            eprintln!("[exit: {exit_code} | {duration_ms}ms | spilled: {p}]");
                        } else {
                            eprintln!("[exit: {exit_code} | {duration_ms}ms]");
                        }
                    }
                    Event::Meter {
                        input_tokens,
                        output_tokens,
                        cached_tokens,
                        turn,
                        elapsed_ms,
                    } if show_agent_stderr => {
                        let s = elapsed_ms as f64 / 1000.0;
                        if cached_tokens > 0 {
                            eprintln!(
                                "[tokens: {input_tokens}in ({cached_tokens} cached)/{output_tokens}out | turn: {turn} | elapsed: {s:.1}s]"
                            );
                        } else {
                            eprintln!(
                                "[tokens: {input_tokens}in/{output_tokens}out | turn: {turn} | elapsed: {s:.1}s]"
                            );
                        }
                    }
                    _ => {}
                }
            }
        })
    };

    let result = tokio::select! {
        res = async {
            if images.is_empty() {
                run_agent_turn(opts, messages, user_prompt, &tx).await
            } else {
                run_agent_turn_with_images(opts, messages, user_prompt, images, &tx).await
            }
        } => res,
        _ = tokio::signal::ctrl_c() => Err(CoreError::Interrupted),
    };

    drop(tx);
    let _ = render_task.await;

    let usage = result?;
    if let Some(handle) = session_handle.as_mut() {
        if messages.len() > before_len {
            handle.append_messages(&messages[before_len..])?;
        }
        handle.append_usage(&usage)?;
    }

    Ok(usage)
}

async fn run_plain_repl(
    config: &mut Config,
    model_ref: &mut ModelRef,
    opts: &mut AgentOptions,
    session_handle: &mut Option<SessionHandle>,
    messages: &mut Vec<Message>,
    no_session: bool,
    jsonl: bool,
    initial_prompt: Option<String>,
) -> Result<(), CoreError> {
    if let Some(first) = initial_prompt
        && !first.trim().is_empty()
    {
        let expanded = if opts.no_tools {
            first.trim().to_string()
        } else {
            expand_at_files(first.trim(), &opts.cwd, opts.sandbox.as_deref())
        };
        match run_single_turn(opts, session_handle, messages, expanded, jsonl, !opts.no_tools, None)
            .await
        {
            Ok(_) => {
                if !jsonl {
                    println!();
                }
            }
            Err(CoreError::Interrupted) => eprintln!("\n[interrupted]"),
            Err(err) => eprintln!("error: {err}"),
        }
    }

    let is_tty = std::io::stdin().is_terminal();
    let stdin = std::io::stdin();
    let mut reader = stdin.lock();
    let mut line = String::new();

    loop {
        if is_tty {
            eprint!("> ");
            let _ = std::io::stderr().flush();
        }
        line.clear();
        let n = reader.read_line(&mut line)?;
        if n == 0 {
            break;
        }
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }

        let active_line = match handle_slash_command(
            trimmed,
            config,
            model_ref,
            opts,
            session_handle,
            messages,
            no_session,
            false,
        )
        .await
        {
            Ok(SlashOutcome::Exit) => break,
            Ok(SlashOutcome::Handled) => continue,
            Ok(SlashOutcome::RunPrompt(p)) => p,
            Ok(SlashOutcome::NotSlash) => {
                if handle_shell_escape(trimmed, opts, session_handle, messages, false).await? {
                    continue;
                }
                trimmed.to_string()
            }
            Err(err) => {
                eprintln!("error: {err}");
                continue;
            }
        };

        let expanded = if opts.no_tools {
            active_line
        } else {
            expand_at_files(&active_line, &opts.cwd, opts.sandbox.as_deref())
        };
        match run_single_turn(
            opts,
            session_handle,
            messages,
            expanded,
            jsonl,
            !opts.no_tools,
            None,
        )
        .await
        {
            Ok(_) => {
                if !jsonl {
                    println!();
                }
            }
            Err(CoreError::Interrupted) => {
                eprintln!("\n[interrupted]");
            }
            Err(err) => {
                eprintln!("error: {err}");
            }
        }
    }

    Ok(())
}

struct DecideArgs {
    model: Option<String>,
    no_config: bool,
    timeout: Option<u64>,
    retries: Option<u32>,
    predicate: Option<String>,
    question: Option<String>,
    choice: Option<Vec<String>>,
    score: Option<Vec<String>>,
    questions: Option<String>,
    name: String,
    state: Option<String>,
    images: Vec<String>,
    raw: bool,
}

async fn run_decide_command(args: DecideArgs) -> Result<(), CoreError> {
    let config = if args.no_config {
        Config::default()
    } else {
        Config::load()?
    };
    let auth = AuthStore::load()?;

    let raw_model = match args.model {
        Some(m) => m,
        None if args.no_config => {
            return Err(CoreError::Usage(
                "--model is required when --no-config is set".to_string(),
            ));
        }
        None => config.default_decision_model.clone().ok_or_else(|| {
            CoreError::Usage(
                "no decision model specified (pass --model openrouter/<model> or set default_decision_model in config.toml)"
                    .to_string(),
            )
        })?,
    };

    let expanded_model = if args.no_config {
        raw_model
    } else {
        config.resolve_model_alias(&raw_model)
    };
    let (base_model, suffix_reasoning) = ModelRef::split_reasoning_suffix(&expanded_model);
    if suffix_reasoning.is_some() {
        return Err(CoreError::Usage(format!(
            "reasoning suffix is not supported by `mu decide` (got '{expanded_model}')"
        )));
    }
    let model_ref = ModelRef::parse(base_model)?;
    if model_ref.provider != "openrouter" {
        return Err(CoreError::Usage(format!(
            "mu decide currently supports only openrouter/* models (got '{}/{}')",
            model_ref.provider, model_ref.model
        )));
    }

    let request_timeout_secs = args
        .timeout
        .unwrap_or_else(|| config.request_timeout_secs());
    if request_timeout_secs == 0 {
        return Err(CoreError::Usage(
            "--timeout must be at least 1 second".to_string(),
        ));
    }
    let max_retries = args.retries.unwrap_or_else(|| config.max_retries());

    let questions_map = if let Some(q_raw) = args.questions.as_deref() {
        let json_text = read_json_arg(q_raw, "--questions")?;
        parse_questions_json(&json_text)?
    } else if let Some(pred) = args.predicate {
        let q = DecisionQuestion::predicate(pred)?;
        build_single_question_map(&args.name, &q)?
    } else if let Some(options) = args.choice {
        let q_text = args.question.ok_or_else(|| {
            CoreError::Usage("--choice requires -q/--question <TEXT>".to_string())
        })?;
        let q = DecisionQuestion::choice(q_text, &options)?;
        build_single_question_map(&args.name, &q)?
    } else if let Some(levels) = args.score {
        let q_text = args.question.ok_or_else(|| {
            CoreError::Usage("--score requires -q/--question <TEXT>".to_string())
        })?;
        let q = DecisionQuestion::score(q_text, &levels)?;
        build_single_question_map(&args.name, &q)?
    } else if args.question.is_some() {
        return Err(CoreError::Usage(
            "--question requires --choice or --score (or use --predicate)".to_string(),
        ));
    } else {
        return Err(CoreError::Usage(
            "no question provided (use --predicate, --question with --choice/--score, or --questions)"
                .to_string(),
        ));
    };

    let state_text = read_decide_state(args.state.as_deref())?;
    let cwd = std::env::current_dir()?;
    let mut loaded_images = Vec::with_capacity(args.images.len());
    for img_path in &args.images {
        let loaded = load_image_for_model(img_path, &cwd, None).map_err(CoreError::Usage)?;
        loaded_images.push(loaded.attachment);
    }

    if state_text.as_deref().is_none_or(|s| s.trim().is_empty()) && loaded_images.is_empty() {
        return Err(CoreError::Usage(
            "no input provided (pipe text to stdin, pass --state, or attach --image)".to_string(),
        ));
    }

    let endpoint = resolve_builtin_openrouter_endpoint(auth.get_api_key("openrouter"))?;
    let request = DecisionRequest {
        model: &model_ref.model,
        state_text: state_text.as_deref(),
        images: &loaded_images,
        questions: &questions_map,
        request_timeout: std::time::Duration::from_secs(request_timeout_secs),
        max_retries,
    };
    let result = run_decision(&endpoint, &request).await?;
    let rendered = if args.raw {
        serde_json::to_string_pretty(&result.raw)
    } else {
        serde_json::to_string_pretty(&result.output)
    }
    .map_err(|e| CoreError::Io(e.to_string()))?;
    println!("{rendered}");
    Ok(())
}

fn read_decide_state(state_arg: Option<&str>) -> Result<Option<String>, CoreError> {
    let stdin_text = if !std::io::stdin().is_terminal() {
        let mut buf = String::new();
        std::io::stdin()
            .read_to_string(&mut buf)
            .map_err(|e| CoreError::Io(format!("failed to read stdin: {e}")))?;
        if buf.is_empty() { None } else { Some(buf) }
    } else {
        None
    };

    match (state_arg, stdin_text) {
        (Some(_), Some(_)) => Err(CoreError::Usage(
            "cannot specify both --state and piped stdin".to_string(),
        )),
        (Some(raw), None) => {
            if let Some(path) = raw.strip_prefix('@') {
                let content = std::fs::read_to_string(path).map_err(|e| {
                    CoreError::Usage(format!("failed to read --state file '{path}': {e}"))
                })?;
                Ok(Some(content))
            } else {
                Ok(Some(raw.to_string()))
            }
        }
        (None, Some(s)) => Ok(Some(s)),
        (None, None) => Ok(None),
    }
}

fn read_json_arg(raw: &str, flag_name: &str) -> Result<String, CoreError> {
    let trimmed = raw.trim();
    if let Some(path) = trimmed.strip_prefix('@') {
        std::fs::read_to_string(path)
            .map_err(|e| CoreError::Usage(format!("failed to read {flag_name} file '{path}': {e}")))
    } else if !trimmed.starts_with('{') && Path::new(trimmed).is_file() {
        std::fs::read_to_string(trimmed).map_err(|e| {
            CoreError::Usage(format!("failed to read {flag_name} file '{trimmed}': {e}"))
        })
    } else {
        Ok(trimmed.to_string())
    }
}

async fn run_subcommand(cmd: Commands, no_config: bool) -> Result<(), CoreError> {
    match cmd {
        Commands::Auth { action } => match action {
            AuthCommands::Login {
                provider,
                device,
                enterprise,
                api_key,
            } => {
                if provider == "copilot" {
                    let enterprise_domain = match enterprise {
                        Some(d) => Some(d),
                        None if std::io::stdin().is_terminal() => {
                            eprint!("GitHub Enterprise URL/domain (blank for github.com): ");
                            let _ = std::io::stderr().flush();
                            let mut line = String::new();
                            std::io::stdin().read_line(&mut line)?;
                            let trimmed = line.trim().to_string();
                            if trimmed.is_empty() {
                                None
                            } else {
                                Some(trimmed)
                            }
                        }
                        None => None,
                    };
                    login_copilot(enterprise_domain.as_deref(), |uri, code| {
                        eprintln!("Open {uri} and enter code: {code}");
                    })
                    .await?;
                    eprintln!("signed in to copilot");
                    return Ok(());
                }
                if provider == "codex" {
                    if device {
                        login_codex_headless(
                            |url| {
                                eprintln!("Open this URL to sign in:\n{url}");
                                eprint!("Paste callback URL or authorization code: ");
                                let _ = std::io::stderr().flush();
                            },
                            || {
                                let mut line = String::new();
                                std::io::stdin().read_line(&mut line)?;
                                Ok(line)
                            },
                        )
                        .await?;
                    } else {
                        login_codex_pkce(|url| {
                            eprintln!("Open this URL to sign in:\n{url}");
                        })
                        .await?;
                    }
                    eprintln!("signed in to codex");
                    return Ok(());
                }
                if provider == "xai" {
                    login_xai(|uri, code| {
                        eprintln!("Open {uri} and enter code: {code}");
                    })
                    .await?;
                    eprintln!("signed in to xai");
                    return Ok(());
                }
                if provider == "meta" {
                    login_meta(|uri, code| {
                        eprintln!("Open {uri} and enter code: {code}");
                    })
                    .await?;
                    eprintln!("signed in to meta");
                    return Ok(());
                }
                if provider == "kimi" && api_key.is_none() {
                    login_kimi_oauth(|uri, code| {
                        eprintln!("Open {uri} and enter code: {code}");
                    })
                    .await?;
                    eprintln!("signed in to kimi");
                    return Ok(());
                }
                let key = match api_key {
                    Some(k) if !k.trim().is_empty() => k.trim().to_string(),
                    _ => {
                        if std::io::stdin().is_terminal() {
                            eprint!("API key for {provider}: ");
                            let _ = std::io::stderr().flush();
                        }
                        let mut line = String::new();
                        std::io::stdin().read_line(&mut line)?;
                        let trimmed = line.trim().to_string();
                        if trimmed.is_empty() {
                            return Err(CoreError::Usage("empty API key".to_string()));
                        }
                        trimmed
                    }
                };
                AuthStore::update(|store| {
                    store.set_api_key(&provider, key);
                    Ok(())
                })?;
                eprintln!("saved credentials for {provider}");
                Ok(())
            }
            AuthCommands::Logout { provider } => {
                let removed = AuthStore::update(|store| Ok(store.remove(&provider)))?;
                if removed {
                    eprintln!("removed credentials for {provider}");
                } else {
                    eprintln!("no credentials stored for {provider}");
                }
                Ok(())
            }
            AuthCommands::Status { json } => {
                let store = AuthStore::load()?;
                let statuses = store.status_list();
                if json {
                    let rendered = serde_json::to_string_pretty(&statuses)
                        .map_err(|e| CoreError::Io(e.to_string()))?;
                    println!("{rendered}");
                } else {
                    for st in statuses {
                        let state = if st.signed_in {
                            "signed-in"
                        } else {
                            "signed-out"
                        };
                        println!("{:<14} {:<12} ({})", st.provider, state, st.auth_type);
                    }
                }
                Ok(())
            }
            AuthCommands::PrintToken { provider } => {
                let config = if no_config {
                    Config::default()
                } else {
                    Config::load()?
                };
                let auth = AuthStore::load()?;
                let dummy = ModelRef {
                    provider: provider.clone(),
                    model: String::new(),
                };
                let ep = resolve_endpoint_for_model(&config, &auth, &dummy).await?;
                let token = ep.bearer_token.ok_or_else(|| {
                    CoreError::Auth(format!("provider '{provider}' has no token configured"))
                })?;
                println!("{token}");
                Ok(())
            }
        },
        Commands::Models {
            provider,
            json,
            refresh,
        } => {
            let config = if no_config {
                Config::default()
            } else {
                Config::load()?
            };
            let auth = AuthStore::load()?;
            let models = list_models_with_options(
                &config,
                &auth,
                provider.as_deref(),
                !no_config,
                refresh,
            )
            .await?;
            if json {
                let rendered = serde_json::to_string_pretty(&models)
                    .map_err(|e| CoreError::Io(e.to_string()))?;
                println!("{rendered}");
            } else {
                for m in models {
                    println!("{}", m.id);
                }
            }
            Ok(())
        }
        Commands::Acp | Commands::Decide { .. } => {
            unreachable!("handled before run_subcommand")
        }
    }
}

fn resolve_json_schema(raw: Option<&str>) -> Result<Option<JsonSchemaFormat>, CoreError> {
    let Some(s) = raw else {
        return Ok(None);
    };
    let trimmed = s.trim();
    let content = if let Some(path) = trimmed.strip_prefix('@') {
        std::fs::read_to_string(path)
            .map_err(|e| CoreError::Usage(format!("failed to read json schema '{path}': {e}")))?
    } else if !trimmed.starts_with('{') && Path::new(trimmed).is_file() {
        std::fs::read_to_string(trimmed).map_err(|e| {
            CoreError::Usage(format!("failed to read json schema '{trimmed}': {e}"))
        })?
    } else {
        trimmed.to_string()
    };
    let value: serde_json::Value = serde_json::from_str(&content)
        .map_err(|e| CoreError::Usage(format!("invalid --json-schema JSON: {e}")))?;
    Ok(Some(JsonSchemaFormat::from_json_value(value)?))
}

fn resolve_system_prompt(raw: Option<&str>) -> Result<Option<String>, CoreError> {
    let Some(s) = raw else {
        return Ok(None);
    };
    if let Some(path) = s.strip_prefix('@') {
        let content = std::fs::read_to_string(path)
            .map_err(|e| CoreError::Usage(format!("failed to read system prompt '{path}': {e}")))?;
        Ok(Some(content))
    } else {
        Ok(Some(s.to_string()))
    }
}

fn resolve_append_system_prompts(items: &[String]) -> Result<Option<String>, CoreError> {
    if items.is_empty() {
        return Ok(None);
    }
    let mut parts = Vec::with_capacity(items.len());
    for item in items {
        if let Some(path) = item.strip_prefix('@') {
            let content = std::fs::read_to_string(path).map_err(|e| {
                CoreError::Usage(format!("failed to read append system prompt '{path}': {e}"))
            })?;
            if !content.trim().is_empty() {
                parts.push(content.trim().to_string());
            }
        } else if !item.trim().is_empty() {
            parts.push(item.trim().to_string());
        }
    }
    if parts.is_empty() {
        Ok(None)
    } else {
        Ok(Some(parts.join("\n\n")))
    }
}

/// Expand `@path` tokens pointing to existing regular files by appending `<file path="...">` blocks.
/// Leaves non-existent `@tokens` (like `@username` or decorators) untouched.
/// Enforces the active sandbox read policy so `@file` cannot read outside allowed paths.
fn expand_at_files(prompt: &str, cwd: &Path, sandbox: Option<&SandboxSession>) -> String {
    let mut attached: Vec<(String, String)> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();

    for token in prompt.split_whitespace() {
        let Some(raw) = token.strip_prefix('@') else {
            continue;
        };
        if raw.is_empty() {
            continue;
        }
        let candidates = [raw, raw.trim_end_matches([',', '.', ';', ':', '?', '!', ')', ']'])];
        for cand in candidates {
            if cand.is_empty() || seen.contains(cand) {
                continue;
            }
            let path = if let Some(rest) = cand.strip_prefix("~/")
                && let Ok(home) = std::env::var("HOME")
            {
                Path::new(&home).join(rest)
            } else if Path::new(cand).is_absolute() {
                Path::new(cand).to_path_buf()
            } else {
                cwd.join(cand)
            };
            if path.is_file() {
                if let Some(sb) = sandbox
                    && !sb.is_path_readable(&path)
                {
                    seen.insert(cand.to_string());
                    eprintln!("warning: @{cand} blocked by sandbox policy");
                    break;
                }
                if let Ok(content) = std::fs::read_to_string(&path) {
                    seen.insert(cand.to_string());
                    attached.push((cand.to_string(), content));
                    break;
                }
            }
        }
    }

    if attached.is_empty() {
        return prompt.to_string();
    }

    let mut out = prompt.to_string();
    for (label, content) in attached {
        out.push_str(&format!("\n\n<file path=\"{label}\">\n{content}\n</file>"));
    }
    out
}

fn copy_to_clipboard(text: &str) -> Result<(), CoreError> {
    #[cfg(target_os = "macos")]
    let candidates: &[(&str, &[&str])] = &[("pbcopy", &[])];
    #[cfg(not(target_os = "macos"))]
    let candidates: &[(&str, &[&str])] = &[
        ("wl-copy", &[]),
        ("xclip", &["-selection", "clipboard"]),
        ("xsel", &["--clipboard", "--input"]),
    ];

    let mut last_err = String::new();
    for (bin, args) in candidates {
        match Command::new(bin)
            .args(*args)
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
        {
            Ok(mut child) => {
                if let Some(mut stdin) = child.stdin.take() {
                    stdin.write_all(text.as_bytes())?;
                }
                let status = child.wait()?;
                if status.success() {
                    return Ok(());
                }
                last_err = format!("{bin} exited with {status}");
            }
            Err(e) => {
                last_err = format!("{bin}: {e}");
            }
        }
    }
    Err(CoreError::Io(format!(
        "failed to copy to clipboard ({last_err})"
    )))
}

const MAX_HISTORY_ENTRIES: usize = 200;

fn load_prompt_history(enabled: bool) -> Vec<String> {
    if !enabled {
        return Vec::new();
    }
    let Ok(path) = mu_core::paths::history_file_path() else {
        return Vec::new();
    };
    let Ok(raw) = std::fs::read_to_string(&path) else {
        return Vec::new();
    };
    let mut items: Vec<String> = raw
        .lines()
        .filter_map(|line| serde_json::from_str::<String>(line).ok())
        .collect();
    if items.len() > MAX_HISTORY_ENTRIES {
        items.drain(..items.len() - MAX_HISTORY_ENTRIES);
    }
    items
}

fn append_prompt_history(enabled: bool, entry: &str) {
    if !enabled || entry.trim().is_empty() {
        return;
    }
    let Ok(path) = mu_core::paths::history_file_path() else {
        return;
    };
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    if let Ok(line) = serde_json::to_string(entry) {
        let mut opts = std::fs::OpenOptions::new();
        opts.create(true).append(true);
        #[cfg(unix)]
        opts.mode(0o600);
        if let Ok(mut f) = opts.open(&path) {
            #[cfg(unix)]
            let _ = std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600));
            let _ = writeln!(f, "{line}");
        }
    }
    // Trim history file if it grew significantly past MAX_HISTORY_ENTRIES
    if let Ok(raw) = std::fs::read_to_string(&path) {
        let lines: Vec<&str> = raw.lines().collect();
        if lines.len() > MAX_HISTORY_ENTRIES + 50 {
            let trimmed = lines[lines.len() - MAX_HISTORY_ENTRIES..].join("\n") + "\n";
            let mut opts = std::fs::OpenOptions::new();
            opts.create(true).write(true).truncate(true);
            #[cfg(unix)]
            opts.mode(0o600);
            if let Ok(mut f) = opts.open(&path) {
                #[cfg(unix)]
                let _ = std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600));
                let _ = f.write_all(trimmed.as_bytes());
            }
        }
    }
}

fn read_user_prompt(prompt_arg: Option<String>) -> Result<String, CoreError> {
    let stdin_text = if !std::io::stdin().is_terminal() {
        let mut buf = String::new();
        std::io::stdin()
            .read_to_string(&mut buf)
            .map_err(|e| CoreError::Io(format!("failed to read stdin: {e}")))?;
        if buf.is_empty() { None } else { Some(buf) }
    } else {
        None
    };

    match (prompt_arg, stdin_text) {
        (Some(p), Some(s)) => Ok(format!("{p}\n\n{s}")),
        (Some(p), None) => Ok(p),
        (None, Some(s)) => Ok(s),
        (None, None) => Err(CoreError::Usage(
            "no prompt provided (use -p <TEXT> or pipe input to stdin)".to_string(),
        )),
    }
}

fn first_clap_reason(err: &clap::Error) -> String {
    let rendered = err.to_string();
    for line in rendered.lines() {
        let trimmed = line.trim();
        if let Some(rest) = trimmed.strip_prefix("error:") {
            return rest.trim().to_string();
        }
        if !trimmed.is_empty() {
            return trimmed.to_string();
        }
    }
    "invalid arguments".to_string()
}
