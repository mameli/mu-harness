# v1 Core Harness (`mh`)

Status: ready-for-agent

## Problem Statement

Existing coding-agent CLIs suffer from two competing flaws for a personal developer workflow that spans both everyday terminal work and automated text-processing apps like Dimmela and Takku:

1. **Slow startup and heavy scaffolding**: Node/Bun/Python agent CLIs pay 1–6 seconds of cold start and bundle dozens of specialized tools, complex prompts, plugins, and hidden compaction heuristics. That latency is noticeable in interactive shell pipes and directly degrades dictation post-processing in Dimmela.
2. **Poor isolation for hermetic/untrusted execution**: Tools that reuse existing subscriptions (ChatGPT/Codex, GitHub Copilot) often couple authentication state with user settings, project instructions, and session databases. Calling them safely without tools, without user setup, and without persisting sessions requires fragile workarounds (`HOME` spoofing, post-run session deletion, or log-scraping for model discovery).

At the same time, direct HTTP clients cannot use already-paid coding-agent subscriptions without implementing OAuth flows.

## Solution

Build a fast, minimal personal agent harness (`mh`, working name `micro-harness`) as a single native Rust binary (~2–5 ms cold start) that runs identically on macOS and headless Linux/VPS.

It combines:
- **FreeHand's minimal agent core**: a short system prompt, a single stateless `bash` tool, append-only JSONL session logs, and a transparent per-turn context meter with no hidden compaction.
- **Pi's hermetic CLI discipline**: first-class `--no-tools`, `--no-session`, `--no-config`, `--system-prompt`, explicit `--model <provider>/<model>`, clean `stdout`/`stderr` separation, and fast JSON discovery for auth status and models.
- **Native OAuth + API-key support**: OAuth sign-in for OpenAI (ChatGPT/Codex) and GitHub Copilot, plus OpenRouter and any OpenAI-compatible remote or local endpoint, with credentials stored in an isolated auth file completely separate from user configuration and sessions.

## User Stories

1. As a developer, I want to run a one-shot prompt from the command line and receive streamed plain text on standard output, so that I can use the harness in shell scripts and pipelines without formatting noise.
2. As a developer, I want to pipe text into standard input (optionally combined with a prompt flag), so that I can transform diffs, logs, or transcripts directly from the terminal.
3. As a developer, I want the binary to start in a few milliseconds on both macOS and Linux, so that short one-shot calls and Dimmela dictations feel instant.
4. As a Dimmela or Takku integrator, I want a `--no-tools` flag that omits all tool definitions from the provider request and executes a single turn, so that untrusted text (dictations or meeting transcripts) can never trigger shell commands.
5. As a Dimmela or Takku integrator, I want a `--no-session` flag that keeps the conversation strictly in memory and writes nothing to disk, so that sensitive transcripts or dictations are never persisted.
6. As a Dimmela or Takku integrator, I want a `--no-config` flag that ignores user configuration and project instructions (`AGENTS.md`) while still reading credentials, so that runs are unaffected by the user's personal coding setup.
7. As a Dimmela or Takku integrator, I want `--no-config` to require an explicit `--model <provider>/<model>` flag (exiting with usage error code 2 if omitted), so that callers never accidentally rely on an implicit default model.
8. As a Dimmela or Takku integrator, I want a `--system-prompt` flag accepting either inline text or a file path (`@path`), so that I can completely replace the default agent system prompt and prevent tool-call hallucinations.
9. As a Dimmela or Takku integrator, I want a `--reasoning` flag (`off`, `low`, `medium`, `high`) mapped to each provider's wire dialect, so that I can turn off reasoning for low-latency dictations or raise it for complex summaries.
10. As a Dimmela or Takku integrator, I want failures to print a single concise error line on standard error (without usage walls or `--help` hints) and exit with distinct exit codes (runtime/API, CLI usage, auth failure, interrupted), so that host apps can surface clean errors and trigger fallbacks reliably.
11. As a Dimmela or Takku integrator, I want a local-only `auth status --json` command, so that I can verify whether a provider is signed in within milliseconds without making a network request.
12. As a Dimmela or Takku integrator, I want a `models --json` command (with optional provider filter), so that I can populate model pickers cleanly without parsing debug logs.
13. As a subscriber to ChatGPT/Codex, I want to sign in with OAuth via browser PKCE localhost callback, so that I can use my existing OpenAI subscription directly from the harness.
14. As a developer on a headless Linux VPS over SSH, I want a `--device` or manual URL-paste fallback for Codex OAuth login, so that I can authenticate without a local browser.
15. As a subscriber to GitHub Copilot, I want to sign in via GitHub's OAuth Device Flow, so that I can use my Copilot subscription identically on macOS and headless Linux.
16. As a user with an OpenRouter account or local LLM server (Ollama, MLX, llama.cpp, Mistral, Groq), I want to configure and call OpenAI-compatible endpoints via API key or custom provider blocks, so that I can mix subscriptions, API gateways, and local models in one tool.
17. As a subscriber running OAuth models, I want explicit `codex/*` and `copilot/*` invocations to never fall back to ambient environment variables like `OPENAI_API_KEY` or `GITHUB_TOKEN`, so that I am never silently billed per-token when I intended to use my subscription.
18. As a user running multiple apps or terminal tabs concurrently (for example Dimmela and Takku at the same time), I want expired OAuth tokens to refresh automatically using a file lock and atomic write, so that parallel invocations never corrupt the credentials file or burn the same refresh token twice.
19. As a security-conscious user, I want credentials stored in a dedicated `0600` auth file completely separate from user configuration and session logs, so that credentials stay isolated and portable across macOS and Linux.
20. As a developer, I want to log out of a specific provider cleanly via `auth logout <provider>`, so that I can revoke local credentials without touching other providers.
21. As a developer working in a repository, I want a minimal line-oriented interactive REPL when invoking `mh` without a prompt on a TTY, so that I can have multi-turn agentic sessions in the terminal.
22. As a developer in agent mode, I want the model to have a single stateless `bash` tool that runs commands directly in my current working directory without interactive confirmation prompts, so that the agent loop stays fast and frictionless.
23. As a developer in agent mode, I want each `bash` call to enforce a configurable timeout (default 60 seconds, overridable via CLI flag or per-call by the model) and terminate the entire process group on expiry, so that hung commands or background children never stall a session.
24. As a developer in agent mode, I want command output exceeding 32 KB to be truncated to a head+tail preview while spilling the full output to a temporary file whose path is returned to the model, so that large logs never blow up the context window while remaining inspectable.
25. As a developer in agent mode, I want a compact per-turn meter (exit code, duration, token counts, context percentage, turn number, elapsed time) injected into every tool result and shown on standard error, so that both I and the model have transparent visibility into context usage without hidden compaction.
26. As a developer in agent mode, I want `./AGENTS.md` in the current working directory to be appended automatically to the default system prompt (and skipped under `--no-config`, `--no-tools`, or `--system-prompt`), so that project conventions apply only during normal interactive/agent work.
27. As a developer, I want interactive sessions saved as append-only JSONL files that I can resume with `--continue` (most recent for the current directory) or `--session <id|path>`, so that my conversation history is transparent, inspectable, and resumable.
28. As a developer or tool builder, I want a `--jsonl` flag that emits every typed core event (`TextDelta`, `ReasoningDelta`, `ToolCall`, `ToolResult`, `Meter`, `Done`, `Error`) as newline-delimited JSON on standard output, so that programmatic consumers and future frontends can consume structured output.
29. As a developer, I want a minimal TOML configuration file supporting `default_model`, `default_reasoning`, `bash_timeout_secs`, and custom OpenAI-compatible provider definitions with clear precedence (CLI flags > config > defaults), so that everyday usage requires minimal flags while remaining predictable.
30. As a developer, I want `Ctrl+C` (`SIGINT`) during streaming or tool execution to cleanly abort the in-flight request or child process group and exit with code 130, so that no orphaned processes remain.

## Implementation Decisions

- **Workspace split (`core` + `cli`)**: Organize the Rust project as a two-crate workspace separating the pure agent library (`core`) from the thin binary (`cli`). `core` emits an async stream of typed events (`TextDelta`, `ReasoningDelta`, `ToolCall`, `ToolResult`, `Meter`, `Done`, `Error`) and contains zero terminal rendering, ANSI formatting, or CLI argument parsing, keeping a clean seam for a future TUI or JSONL RPC daemon (ADR 0001).
- **Runtime and HTTP stack**: Use `tokio` with `current_thread` flavor for minimal startup latency and memory overhead while supporting SSE streaming, subprocess timeouts, and `SIGINT` cancellation. Use `reqwest` with `rustls` (no OpenSSL dependency) for portable macOS and Linux builds (ADR 0001).
- **Minimal FreeHand-inspired agent core**: Keep the built-in system prompt under ~180 words describing the environment and the single `bash` tool. Register no other tools, no MCP client, no plugins, and no hidden context compaction. Inject a one-line meter footer into every tool result (ADR 0002).
- **Isolated credentials and OAuth**: Store all OAuth tokens and API keys in a dedicated `0600` JSON auth file under XDG config, completely decoupled from user configuration and session logs. Implement OpenAI Codex OAuth (PKCE localhost callback + headless `--device`/paste fallback) and GitHub Copilot OAuth (Device Flow + short-lived Copilot session token exchange). Coordinate automatic pre-expiry token refresh across concurrent processes via an advisory file lock and atomic write-then-rename. Never fall back from an OAuth provider to ambient API-key environment variables (ADR 0003).
- **Hermetic CLI contract**: Treat `--no-tools`, `--no-session`, `--no-config`, `--system-prompt`, `--model`, and `--reasoning` as first-class invariants. Route final model text exclusively to `stdout` (or structured events under `--jsonl`) and diagnostics, tool traces, meter lines, and single-line `error: <reason>` messages to `stderr`. Use stable exit codes: `0` success, `1` runtime/API error, `2` CLI usage error, `3` auth error, `130` interrupted. Provide local-only `auth status --json` and `models --json` discovery subcommands (ADR 0004).
- **Two wire adapters**: Implement `openai-responses` (for OpenAI Codex OAuth) and `openai-chat-completions` (for GitHub Copilot, OpenRouter, and custom OpenAI-compatible remote/local endpoints). Both adapters normalize SSE streaming frames, reasoning deltas, tool calls, and token usage into the same internal event stream and map `--reasoning` levels to their respective wire dialects (ADR 0005).
- **Stateless `bash` tool with spill-to-file**: Execute each `bash` tool call as a fresh `bash -c <command>` subprocess in the current working directory (no persistent shell/PTY). Enforce a configurable timeout (default 60s, overridable via CLI flag or per-call `timeout_secs`) that kills the entire subprocess group on expiry. When output exceeds 32 KB, return a ~16 KB head+tail preview alongside the path to a temporary spill file containing the full output (ADR 0006).
- **Configuration precedence**: Support a minimal TOML config file with `default_model`, `default_reasoning`, `bash_timeout_secs`, and `[providers.<name>]` blocks (`base_url`, `wire`, optional `api_key_env`). Resolve settings strictly as CLI flags > config file > built-in defaults, and ignore the config file completely under `--no-config`.
- **Sessions**: Store interactive sessions as append-only JSONL files under XDG data, starting with a metadata header line followed by message and usage entries. Skip all filesystem reads/writes under `--no-session`.

## Testing Decisions

- **What makes a good test**: Tests verify external observable behavior only — CLI outputs (`stdout`/`stderr`), exit codes, HTTP wire requests sent to providers, filesystem side effects (sessions written or not written, `auth.json` permissions and atomic refresh), and real `bash` subprocess behavior. Tests must not assert on private struct fields, internal helper calls, or implementation details.
- **Primary seam (CLI black-box + local mock HTTP/SSE server + isolated temp XDG dirs)**: Almost all v1 behavior is tested end-to-end by spawning the compiled `mh` binary in isolated temporary `XDG_CONFIG_HOME`, `XDG_DATA_HOME`, and working directories, with provider base URLs pointed at a local in-process mock HTTP/SSE server. This single seam covers:
  - Hermetic contract (`--no-tools`, `--no-session`, `--no-config`, `--system-prompt`, `AGENTS.md` loading vs skipping, `stdout`/`stderr` separation, `--jsonl`, exit codes `0/1/2/3`).
  - Both wire adapters (`openai-responses` and `openai-chat-completions`) for SSE streaming, reasoning deltas, tool calls, usage accounting, and error handling.
  - Agent loop with real `bash -c` execution, process-group timeout termination, > 32 KB output truncation with spill-to-file, and per-turn meter injection.
  - Session JSONL persistence, `--continue`, `--session`, and zero-write verification under `--no-session`.
  - Concurrent OAuth refresh safety by spawning parallel `mh` processes against a mock OAuth token endpoint that rejects duplicate use of the same refresh token.
  - `auth status --json`, `models --json`, and environment-variable isolation (ensuring `OPENAI_API_KEY` cannot hijack `codex/*`).
- **Secondary seam (OAuth login browser/polling injection)**: Only for testing `auth login codex` (PKCE callback) and `auth login copilot` (Device Flow polling) without launching a real browser or waiting on real wall-clock poll intervals, while still exercising the same local mock HTTP server for authorize/token endpoints.
- **Prior art**: Greenfield repository — no existing tests yet. Integration tests will live as Cargo integration tests exercising the compiled CLI binary and `core` public API.

## Out of Scope

- Interactive TUI (e.g. `ratatui`) — deferred to v2.
- Persistent daemon or JSONL RPC server mode — deferred to a later phase.
- Anthropic OAuth (excluded due to vendor ToS and third-party client blocks).
- Google / Antigravity OAuth (deferred until needed).
- Specialized file tools (`read`, `write`, `edit`, `grep`, `glob`), MCP client, plugins, skills, or automatic context compaction.
- Interactive `[y/N]` confirmation prompts before `bash` execution.
- Permanent repository/binary naming (currently using placeholder `micro-harness` / `mh`).

## Further Notes

- Once v1 is implemented and validated with a real run, Dimmela (ADR 0005) and Takku (ADR 0017) can add `mh` as an `AgentCLI` profile invoking `mh --no-tools --no-session --no-config --model <provider>/<model> --reasoning off --system-prompt @<file>` with input piped to `stdin`.
- All placeholder names (`micro-harness`, `mh`) are kept consistent so they can be renamed in one pass when the permanent name is decided.
