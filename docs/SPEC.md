# mu-harness (`mu`) — v1 Specification

## 1. Goals and Non-Goals

### Goals
- **Fast cold start**: single native Rust binary (~2–5 ms process startup) that runs identically on macOS and headless Linux/VPS.
- **Minimal agent core (FreeHand-inspired)**: tiny system prompt, a single `bash` tool, append-only JSONL session log, and a compact per-turn meter.
- **Hermetic by design (Pi-inspired)**: a first-class stateless, tool-free, config-free execution mode suitable for untrusted text processing in Dimmela and Takku (satisfying Dimmela ADR 0005 and Takku ADR 0017 without `HOME` hacks or post-run cleanup).
- **Use existing subscriptions and APIs**: native OAuth for OpenAI (ChatGPT/Codex) and GitHub Copilot, plus OpenRouter and any OpenAI-compatible remote or local endpoint.
- **Clean boundary for future frontends**: `core` emits typed events and knows nothing about terminal rendering, so a future TUI or JSONL RPC daemon attaches without rewriting the loop.

### Non-Goals (v1)
- No TUI (deferred to v2).
- No daemon or persistent RPC server (deferred; `--jsonl` establishes the event schema first).
- No Anthropic OAuth (excluded due to vendor ToS and third-party client blocks).
- No Google/Antigravity OAuth in v1 (can be added later as an additional auth + wire adapter).
- No specialized file tools (`read`, `write`, `edit`), MCP client, plugins, skills, or hidden context compaction.
- No interactive confirmation prompt before `bash` calls (direct execution by default; `--no-tools` is the safety boundary).

---

## 2. Workspace Architecture

Single Cargo workspace with two crates:

```text
mu-harness/
├── Cargo.toml
├── crates/
│   ├── mu-core/          # Pure library: providers, wire adapters, OAuth, loop, bash tool, session, config
│   │   └── src/
│   │       ├── lib.rs
│   │       ├── auth.rs       # auth.json storage, file locking, OAuth flows, atomic token refresh
│   │       ├── config.rs     # config.toml loading & precedence
│   │       ├── events.rs     # Typed Event enum emitted by the agent loop
│   │       ├── loop.rs       # Agent loop + per-turn meter
│   │       ├── provider/
│   │       │   ├── mod.rs
│   │       │   ├── chat_completions.rs   # OpenAI Chat Completions SSE adapter
│   │       │   └── responses.rs          # OpenAI Responses API SSE adapter
│   │       ├── session.rs    # Append-only JSONL session log (or in-memory)
│   │       └── shell.rs      # Stateless `bash -c` tool + timeout + spill-to-file
│   └── mu-cli/           # Thin binary: clap parsing, stdin/stdout/stderr, REPL, auth/models subcommands
│       └── src/
│           └── main.rs
└── docs/
    ├── SPEC.md
    └── adr/
```

### Runtime & Dependencies
- Async runtime: `tokio` with `flavor = "current_thread"` (minimal startup overhead and memory footprint, still supporting SSE streaming, subprocess timeouts, and `Ctrl+C` cancellation).
- HTTP/TLS: `reqwest` with `rustls` (no system OpenSSL dependency; static/portable builds on macOS and Linux).
- Serialization & CLI: `serde`, `serde_json`, `toml`, `clap`.

---

## 3. CLI Contract

### 3.1 Invocation Modes

```text
# Interactive minimal REPL (default when stdin is a TTY and no prompt is given)
mu [OPTIONS]

# One-shot with prompt argument
mu -p "Summarize this diff" [OPTIONS]

# One-shot with stdin (and optional prompt prepended)
cat transcript.md | mu --no-tools --no-session --no-config --model codex/gpt-5.4-mini
cat transcript.md | mu -p "Extract action items" --no-tools --no-session --no-config --model copilot/gpt-4.1

# Auth management
mu auth login <codex|copilot|openrouter|<provider>> [--device]
mu auth logout <provider>
mu auth status [--json]

# Model discovery
mu models [--provider <name>] [--json]

# Decision queries (OpenRouter /api/v1/decisions; hermetic, non-streaming)
cat ticket.txt | mu decide -m openrouter/typesafe/jev-1.16 \
  -q "Classify the ticket" \
  --choice "billing=Invoices, payments" "technical=Bugs, crashes" "spam"
cat issue.md | mu decide -m openrouter/liquid/d1.2 --questions @triage.json
```

`mu decide` supports `--predicate <TEXT>`, `-q/--question <TEXT>` with variadic `--choice <ITEM>...` or `--score <LEVEL>...` (optional `label=description` items, at least 2), `--questions <JSON|@PATH>`, `--name <KEY>` (default `result`), `--state <TEXT|@PATH>` (mutually exclusive with piped `stdin`), repeatable `--image <PATH>`, and `--raw`. It resolves the model from `--model` (with `[aliases]` when config is loaded), then `default_decision_model` in `config.toml` (never falling back to `default_model`), and fails with exit code `2` otherwise. Only `openrouter/*` models are currently supported.

### 3.2 Flags

| Flag | Description |
| :--- | :--- |
| `-p, --prompt <TEXT>` | One-shot prompt. If `stdin` is not a TTY, `stdin` is appended after `-p` separated by a blank line. |
| `-m, --model <PROVIDER/MODEL>` | Explicit provider and model (e.g. `codex/gpt-5.4-mini`, `copilot/gpt-4.1`, `openrouter/anthropic/claude-sonnet-4`). Required when `--no-config` is set. |
| `--reasoning <LEVEL>` | Reasoning effort: `off`, `low`, `medium`, `high`. Mapped per wire adapter; omitted if unset unless configured. |
| `--system-prompt <TEXT\|@PATH>` | Completely replaces the built-in system prompt. Prefix with `@` to read from a file path. |
| `--no-tools` | Disables all tools. The `bash` tool is not registered in the API request, and the loop executes a single turn. |
| `--no-session` | Keeps conversation strictly in memory. Reads no session file and writes nothing to disk. |
| `--no-config` | Ignores `config.toml` and `AGENTS.md`. Only `auth.json` is consulted for credentials. Requires `--model`. |
| `--continue` | Resumes the most recent session for the current working directory (ignored with `--no-session`). |
| `--session <ID\|PATH>` | Resumes or creates a specific JSONL session file (ignored with `--no-session`). |
| `--jsonl` | Emits one JSON-serialized `Event` per line to `stdout` instead of rendered text. |
| `--max-tokens <N>` | Caps output tokens per model response (`>= 1`; omitted when unset). |
| `--temperature <F>` | Sampling temperature (`0.0` to `2.0`; omitted when unset or when Anthropic extended thinking is active). |
| `--image <PATH>` | Repeatable local image attachment (`PNG`, `JPEG`, `GIF`, `WEBP`) for one-shot and `--pipe` calls. |
| `--bash-timeout <SECS>` | Overrides the default `bash` tool timeout (default: `60`). |
| `--sandbox <MODE>` | Sandbox mode for `bash` execution: `unrestricted` (default), `workspace`, or `read-only`. |
| `--network` / `--no-network` | Enables or disables network access inside `workspace` sandbox mode (overrides `config.toml`). |

### 3.3 Streams and Exit Codes

- **`stdout`**:
  - In default one-shot mode: **only** the model's final text response, streamed as deltas arrive. Never contains logs, prompts, meter lines, or tool traces.
  - With `--jsonl`: newline-delimited JSON events (`Event`).
- **`stderr`**:
  - Tool call summaries, meter lines (in interactive/agent mode), warnings, and errors.
  - On failure, prints a **single clear reason line** prefixed with `error: ` (no usage dump, no `--help` hint), matching the error parsing contract expected by Takku and Dimmela.
- **Exit codes**:
  - `0`: success.
  - `1`: runtime, network, or provider API error.
  - `2`: CLI usage / invalid flags / missing `--model` under `--no-config`.
  - `3`: authentication missing, expired and unrefreshable, or rejected (`401`/`403`).
  - `130`: interrupted (`SIGINT` / `Ctrl+C`).

### 3.4 Environment Variable Isolation

An explicit `--model <provider>/<model>` routes strictly to that provider's credential source:
- `codex/*`, `copilot/*`, `xai/*`, and `meta/*` **always** use their OAuth tokens from `auth.json` and **never** fall back to `OPENAI_API_KEY`, `GITHUB_TOKEN`, `XAI_API_KEY`, or `META_API_KEY`.
- API-key providers (`openrouter/*` or custom `[providers.<name>]`) read their key from `auth.json` first, then their configured env var (e.g. `OPENROUTER_API_KEY`).

This guarantees that an ambient API key in the environment can never silently bill per-token when an OAuth subscription was requested.

---

## 4. Core Event Stream

`mu-core` communicates exclusively through an async stream of typed events:

```rust
pub enum Event {
    TextDelta { text: String },
    ReasoningDelta { text: String },
    ToolCall { id: String, name: String, arguments: serde_json::Value },
    ToolResult { id: String, exit_code: i32, duration_ms: u64, output_preview: String, spilled_path: Option<String> },
    Meter { input_tokens: u64, output_tokens: u64, context_window: Option<u64>, turn: u32, elapsed_ms: u64 },
    Done { finish_reason: String },
    Error { code: String, message: String },
}
```

- The one-shot renderer writes `TextDelta` to `stdout`, and (when tools are enabled) `ToolCall`/`ToolResult`/`Meter` summaries to `stderr`.
- The `--jsonl` renderer serializes every `Event` as one JSON line to `stdout`.
- The REPL renderer prints `TextDelta` to `stdout` and compact tool/meter indicators to `stderr`.
- Future TUI or RPC frontends consume the exact same stream.

---

## 5. Providers, Auth, and Wire Adapters

### 5.1 Built-in Providers (v1)

| Provider ID | Auth Method | Wire Adapter | Notes |
| :--- | :--- | :--- | :--- |
| `codex` | OpenAI OAuth (PKCE localhost + `--device` / paste fallback) | `openai-responses` | Uses ChatGPT/Codex backend subscription |
| `copilot` | GitHub OAuth Device Flow | `openai-chat-completions` | Exchanges GitHub OAuth token for short-lived Copilot session token |
| `xai` | xAI OAuth Device Flow (RFC 8628) | `openai-responses` | Uses SuperGrok / X Premium subscription (`MU_XAI_BASE_URL` / `MU_XAI_AUTH_URL` overrides) |
| `meta` | Meta OAuth Device Flow + key mint | `openai-responses` | Uses Muse subscription (`MU_META_BASE_URL` / `MU_META_AUTH_URL` overrides); re-mints 24h key from identity token |
| `openrouter` | API key (`auth.json` or `OPENROUTER_API_KEY`) | `openai-chat-completions` | Multi-model API gateway |
| `opencode-go` | API key (`auth.json` or `OPENCODE_API_KEY`) | per-model (`openai-chat-completions` / `openai-responses` / `anthropic-messages`) | OpenCode Go subscription (`MU_OPENCODE_GO_BASE_URL` override, sends `x-opencode-session`, discovers models via `/v1/models`) |
| `zai` | API key (`auth.json` or `ZAI_API_KEY`) | `openai-chat-completions` | Z.ai Coding Plan (`MU_ZAI_BASE_URL` override) |
| `minimax` | API key (`auth.json` or `MINIMAX_API_KEY`) | `anthropic-messages` | MiniMax Coding Plan (`MU_MINIMAX_BASE_URL` override) |
| `kimi` | OAuth Device Flow (default) or API key (`--api-key` / `KIMI_API_KEY`) | `openai-chat-completions` (OAuth) / `anthropic-messages` (API key) | Kimi Code (`MU_KIMI_BASE_URL` / `MU_KIMI_AUTH_URL` overrides) |
| `<custom>` | Optional API key (`auth.json` or configured `api_key_env`) | `openai-chat-completions` / `openai-responses` / `anthropic-messages` | Ollama, MLX, llama.cpp, Mistral, Groq, etc. via `config.toml` (supports `headers` and `reasoning_dialect`) |

### 5.2 Isolated `auth.json`

Location: `$XDG_CONFIG_HOME/mu-harness/auth.json` (fallback: `~/.config/mu-harness/auth.json`), created with permissions `0600`.

- Completely separate from `config.toml` and `sessions/`.
- Token refresh happens automatically when an access token is expired or within a 60-second safety margin.
- Concurrent runs (e.g. Dimmela + Takku firing simultaneously) coordinate refresh via an advisory file lock (`auth.json.lock`) and atomic write-then-rename (`auth.json.tmp` → `auth.json`) so two processes never race on or burn the same single-use refresh token.

Example schema:

```json
{
  "version": 1,
  "providers": {
    "codex": {
      "type": "oauth",
      "access_token": "...",
      "refresh_token": "...",
      "expires_at": 1790000000,
      "account_id": "..."
    },
    "copilot": {
      "type": "oauth_copilot",
      "github_token": "...",
      "copilot_token": "...",
      "copilot_expires_at": 1790000000,
      "api_base_url": "https://api.individual.githubcopilot.com"
    },
    "openrouter": {
      "type": "api_key",
      "api_key": "sk-or-..."
    }
  }
}
```

### 5.3 Model & Auth Discovery

- `mu auth status --json` checks `auth.json` locally (no network call) and reports which providers are configured/signed in and whether tokens are present.
- `mu models --json` returns available `provider/model` entries (cached with a short TTL or queried from provider catalog where available, with a static fallback list for `codex`/`copilot` when offline).

---

## 6. Configuration (`config.toml`)

Location: `$XDG_CONFIG_HOME/mu-harness/config.toml` (fallback: `~/.config/mu-harness/config.toml`).

Precedence: **CLI flags > `config.toml` > built-in defaults**.
When `--no-config` is passed, `config.toml` is not read at all and `--model` is mandatory.

```toml
default_model = "codex/gpt-5.4-mini"
default_reasoning = "off"
bash_timeout_secs = 60

[sandbox]
mode = "unrestricted"
network = false
writable_paths = []
# max_output_bytes = 1048576

[providers.ollama]
base_url = "http://127.0.0.1:11434/v1"
wire = "openai-chat-completions"

[providers.mistral]
base_url = "https://api.mistral.ai/v1"
wire = "openai-chat-completions"
api_key_env = "MISTRAL_API_KEY"
```

---

## 7. Agent Loop, System Prompt, and `bash` Tool

### 7.1 System Prompt

- Default system prompt is kept under ~180 words: states the working directory, OS, shell, and the single `bash` tool, with no rigid multi-step workflow.
- In normal agent mode (neither `--no-config` nor `--no-tools`), if `./AGENTS.md` exists in the current working directory, its content is appended to the system prompt.
- With `--system-prompt`, the default prompt (and `AGENTS.md`) is replaced completely.

### 7.2 Single Tool: `bash`

Registered only when `--no-tools` is **not** set.

Schema:
```json
{
  "name": "bash",
  "description": "Run a shell command in the current working directory using bash -c.",
  "parameters": {
    "type": "object",
    "properties": {
      "command": { "type": "string", "description": "Shell command to execute" },
      "timeout_secs": { "type": "integer", "description": "Optional timeout in seconds (overrides default)" }
    },
    "required": ["command"]
  }
}
```

Execution rules:
- Stateless `bash -c <command>` in the process's current working directory, optionally wrapped by the native OS sandbox (`sandbox-exec` on macOS, `bwrap` on Linux) when `--sandbox workspace` or `--sandbox read-only` is configured.
- In `workspace` and `read-only` modes, the child environment is built from a safe allowlist, `HOME` and `TMPDIR` point to a private `0700` directory, and personal `$HOME` is blocked.
- Captures combined or clearly labeled `stdout` and `stderr`, plus exit code and wall-clock duration.
- Default timeout: `60s` (overridable via `--bash-timeout` or per-call `timeout_secs`). On timeout, kills the process group and returns a timeout tool result to the model.
- Output truncation: if output exceeds `32 KB`, keeps a head + tail preview (~16 KB total) and spills the full output to a `0600` temp file (inside the private `0700` temp dir when sandboxed), returning the path in the tool result so the model can inspect specific slices with `sed`/`grep`. Optional `[sandbox].max_output_bytes` caps total captured bytes per command.

### 7.3 Per-Turn Meter

Every tool result includes a compact one-line meter footer injected into the tool message (and emitted as `Event::Meter`), e.g.:

```text
[exit: 0 | 140ms | tokens: 4.2k/200k (2%) | turn: 2 | elapsed: 2.1s]
```

No automatic hidden compaction occurs in v1.

---

## 8. Sessions

Location: `$XDG_DATA_HOME/mu-harness/sessions/<timestamp>-<shortid>.jsonl` (fallback: `~/.local/share/mu-harness/sessions/`).

- Append-only JSONL: line 1 is session metadata (`id`, `cwd`, `model`, `created_at`); subsequent lines are conversation messages (`system`, `user`, `assistant`, `tool`) and usage records.
- With `--no-session`: no directory is created, no file is read or written.

---

## 9. Integration with Dimmela and Takku

Dimmela ([ADR 0005](https://github.com/mameli/Dimmela/blob/main/docs/adr/0005-agent-clis-run-with-nothing-of-the-users-setup.md)) and Takku ([ADR 0017](https://github.com/mameli/Takku/blob/main/docs/adr/0017-agent-clis-run-with-nothing-of-the-users-setup.md)) can invoke `mu` directly as an `AgentCLI` profile:

```sh
mu \
  --no-tools \
  --no-session \
  --no-config \
  --model codex/gpt-5.4-mini \
  --reasoning off \
  --system-prompt @/tmp/prompt.txt
```

With the transcript or dictation piped to `stdin`:
- Zero tools registered, zero `AGENTS.md` or `config.toml` read, zero session written.
- Only `auth.json` is accessed (with locked atomic refresh).
- Clean plain-text response on `stdout`; single-line reason on `stderr` if anything fails.
- Sub-10 ms process startup overhead before the network request begins.
