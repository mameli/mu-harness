---
name: mu-harness
description: Operate, configure, troubleshoot, and customize `mu` (`mu-harness`), the minimal Rust terminal agent. Use when the user asks how `mu` works, wants to configure models, aliases, providers, or auth, run hermetic pipes, or customize the `mu` TUI via `config.toml` or source code.
---

# mu-harness (`mu`)

Guide for operating, configuring, and customizing `mu` (`mu-harness`), a minimal native Rust terminal agent (~3.8 MB binary, ~11 ms cold start, single stateless `bash` tool, isolated OAuth credentials, and hermetic CLI mode).

## File & State Locations

All paths respect `XDG_CONFIG_HOME` and `XDG_DATA_HOME` with standard macOS/Linux fallbacks:

- Config: `~/.config/mu-harness/config.toml`
- Isolated auth (permissions `0600`): `~/.config/mu-harness/auth.json`
- Sessions (append-only JSONL, permissions `0600`): `~/.local/share/mu-harness/sessions/<id>.jsonl`
- Persistent prompt history (max 200 entries, permissions `0600`): `~/.local/share/mu-harness/history.jsonl`

## How `mu` Works

### Providers & Authentication
- Built-in providers:
  - `codex`: OpenAI / ChatGPT Codex OAuth (`openai-responses` wire). Login: `mu auth login codex` (PKCE) or `--device` (headless).
  - `copilot`: GitHub Copilot Device Flow (`openai-chat-completions` wire). Login: `mu auth login copilot` or `--enterprise <domain>`.
  - `xai`: xAI SuperGrok / X Premium OAuth Device Flow (`openai-responses` wire). Never falls back to `XAI_API_KEY`.
  - `meta`: Meta Muse OAuth Device Flow + 24h key mint (`openai-responses` wire). Never falls back to `META_API_KEY`.
  - `openrouter`: API key in `auth.json` or `OPENROUTER_API_KEY`.
  - `opencode-go`: API key in `auth.json` or `OPENCODE_API_KEY`. Routes per model across `openai-chat-completions`, `openai-responses`, and `anthropic-messages`, sends `x-opencode-session`, and discovers models via `/v1/models` (`MU_OPENCODE_GO_BASE_URL` override).
  - `kimi`: Kimi Code OAuth Device Flow (`openai-chat-completions` wire on `/coding/v1`) or API key (`--api-key` / `KIMI_API_KEY`, `anthropic-messages` wire on `/coding`).
  - Coding plans (`zai`, `minimax`): API key in `auth.json` or `ZAI_API_KEY` / `MINIMAX_API_KEY`.
- Custom OpenAI-compatible providers live under `[providers.<name>]` in `config.toml` (`base_url`, `wire`, optional `api_key_env`).
- Isolation rule: `codex/*`, `copilot/*`, `xai/*`, and `meta/*` never fall back to ambient `OPENAI_API_KEY`, `GITHUB_TOKEN`, `XAI_API_KEY`, or `META_API_KEY`.
- Auth commands:
  - `mu auth status [--json]` (local only, no network call)
  - `mu auth print-token <provider>` (prints raw token to `stdout`, refreshes OAuth if expired)
  - `mu auth logout <provider>`

### Model Resolution & Reasoning
- Format: `<provider>/<model>`, a configured alias from `[aliases]`, or a fuzzy query (e.g. `-m sonnet-5.5`).
- Optional `:off|low|medium|high` suffix on `--model` or `/model` (non-reasoning suffixes like `:free` are left untouched).
- Precedence for reasoning: `--reasoning` CLI flag > `:level` suffix > `default_reasoning` in `config.toml`.

### Sandboxing
- Native OS sandboxing confines `bash` tool calls and interactive `!cmd`/`!!cmd` escapes without containers, daemons, or approval prompts (`sandbox-exec` on macOS, `bwrap` on Linux).
- Modes (`--sandbox <mode>`):
  - `unrestricted` (default): direct `bash -c` with zero sandbox wrapper overhead.
  - `workspace`: read/write inside `cwd` and a private `0700` `$TMPDIR`, personal `$HOME` blocked, network disabled unless `--network` or `network = true`.
  - `read-only`: read `cwd`, write only to private `$TMPDIR`, network always disabled.
- Fail-closed: if the native backend is missing when tools are enabled and mode is not `unrestricted`, `mu` exits with code `2` instead of silently falling back.
- Additional protections in `workspace`/`read-only`: allowlisted child environment (no API key leaks), canonicalized read-policy checks on `@file` attachments, `AGENTS.md`, and local `./skills`, `0600` spill files inside the `0700` temp dir.
- `--no-tools` skips sandbox initialization completely.
- Persistent defaults in `config.toml`:
  ```toml
  [sandbox]
  mode = "unrestricted"       # unrestricted (default) | workspace | read-only
  network = false             # overridden by --network / --no-network
  writable_paths = []         # extra writable directories (supports ~/)
  # max_output_bytes = 1048576
  ```

### Interactive TUI
- Inline composer that preserves native terminal scrollback (no fullscreen alt-screen).
- Positional initial prompt (`mu "Summarize @README.md"`) runs the first turn and stays interactive in a TTY.
- Slash commands: `/model [spec]`, `/default`, `/reasoning <off|low|medium|high|default>`, `/<skill-name> [prompt]` (and `/skill` picker), `/resume`, `/compact [focus]`, `/copy`, `/clear`, `/exit` (`/quit`).
- Shortcuts: `Shift+Tab` (cycle reasoning live), `Ctrl+G` (edit draft in `$VISUAL`/`$EDITOR`), `Shift+Enter` / `Alt+Enter` / `Ctrl+J` (newline), `Up`/`Down` (persistent history), `Ctrl+C` (clear draft / interrupt / double-press exit), `Ctrl+D` (exit).
- Inline syntax:
  - `!cmd`: run shell command and add output to model context and session.
  - `!!cmd`: run shell command locally without adding to model context.
  - `@path`: attach existing file contents inline as `<file path="...">...</file>`.

### One-Shot & Hermetic CLI
- Hermetic flags: `--pipe` (shorthand for `--no-tools --no-session --no-config`; requires `--model`). Writes nothing to disk, ignores `config.toml` and `AGENTS.md`, disables `@file` expansion.
- Structured output: `--json-schema <JSON|FILE|@FILE>` enforces JSON Schema output on both Chat Completions (`response_format`) and OpenAI Responses (`text.format`).
- Reliability controls: `--timeout <SECS>` (default `120`, connect timeout `15s`), `--retries <N>` (default `2`, `0` disables; exponential backoff on `408`/`429`/`5xx`/`529` and pre-stream network errors), `--max-turns <N>` (bounds agent tool loops). Also configurable in `config.toml` as `request_timeout_secs`, `max_retries`, `max_turns`.
- Streams: `stdout` receives only streamed model text (or JSONL events with `--jsonl`, including `cached_tokens` in `meter`); tool traces and single-line errors go to `stderr`.
- System prompt flags: `--system-prompt <TEXT|@FILE>` (replaces default), `--append-system-prompt <TEXT|@FILE>` (repeatable, appends to base prompt).
- Sessions: `-c/--continue` (latest non-empty for `cwd`), `-r/--resume` (interactive picker), `--session <ID|PATH>`.
- Exit codes: `0` ok, `1` runtime/network/provider error, `2` CLI usage/config error, `3` auth error, `130` `Ctrl+C`.

---

## Customizing the TUI

### 1. Configuration-Level Customization (`config.toml`)

Prefer editing `~/.config/mu-harness/config.toml` first whenever the user wants to toggle header or footer elements.

Always read `~/.config/mu-harness/config.toml` before editing so you preserve `default_model`, `default_reasoning`, `[aliases]`, and `[providers.*]`.

All `[tui]` keys are optional (defaults shown below):

```toml
[tui]
accent = "green"                                # green, cyan, blue, magenta, yellow, red, white, none
prompt_symbol = "›"                             # Prompt prefix character(s), e.g. ">", "❯", "μ"
placeholder = "Ask anything, @file, !cmd, /help…"  # Set "" to hide placeholder
borders = true                                  # Top and bottom ─ rules around the composer
show_header = true                              # Compact 1-line banner: μ mu <ver>  ~/dir (branch) · bash (unrestricted)
show_git_branch = true                          # Show (branch) in the header
show_spinner = true                             # Show inline spinner while waiting for first token
completions = true                              # Enable / and @ inline Tab completion menu
footer = true                                   # Master toggle for the entire footer line below the composer
show_model = true                               # Active provider/model in bold
show_reasoning = true                           # reasoning: default|off|low|medium|high
show_tokens = true                              # Last turn tokens: 248↑ 12↓
show_elapsed = true                             # Last turn elapsed time: 0.8s
show_hints = true                               # Key hints: Shift+Tab · Ctrl+G
```

Common presets:
- **Clean minimal (model and tokens only)**:
  ```toml
  [tui]
  show_reasoning = false
  show_elapsed = false
  show_hints = false
  ```
- **Ultra-minimal (no footer, no header)**:
  ```toml
  [tui]
  show_header = false
  footer = false
  ```
- **Keep metrics, hide shortcut hints**:
  ```toml
  [tui]
  show_hints = false
  ```

After editing `config.toml`, validate that it parses cleanly:
```sh
mu models --json >/dev/null
```
(If `config.toml` has a syntax error, `mu` exits with code `2` and prints the exact TOML error.)

### 2. Code-Level Customization (Layout, Colors, Symbols, New Toggles)

When the user wants visual changes not covered by `[tui]` toggles (colors, borders, symbols, placeholder text, spinner frames, or new `[tui]` options), edit the `mu-harness` repository:

- **Config schema**: `crates/mu-core/src/config.rs` (`TuiConfig` struct). Use `#[serde(default = "default_true")]` (or a backward-compatible default) so existing `config.toml` files keep working.
- **TUI rendering**: `crates/mu-cli/src/tui.rs`:
  - `print_welcome_banner`: compact 1-line header (`μ mu <ver>  <cwd> (<branch>) · <mode>`).
  - `print_user_echo`: user prompt echo in scrollback (`┃ <line>`).
  - `render_composer`: framed input (`─` top/bottom rules), `COMPOSER_PLACEHOLDER`, and footer assembly.
  - `render_tui_stream`: inline `SPINNER_FRAMES` while waiting for first token, reasoning output, markdown streaming, and `ToolCall`/`ToolResult` formatting.
  - `pick_item_interactive`: shared inline filterable picker used by `/model` and `/resume`.
- **Wiring**: `crates/mu-cli/src/main.rs` (`run_interactive_tui` builds `tui::StatusInfo` from `config.tui`).

#### Invariants When Editing `tui.rs`
1. **Light and dark terminal compatibility**: use `Attribute::Bold`, `Attribute::Dim`, `Attribute::Reset`, and basic ANSI colors (`Color::Green`, `Color::Red`, `Color::Yellow`) rather than hardcoded RGB values.
2. **Cursor row math in `render_composer`**: every `\r\n` advances a row; the final line (footer when `has_footer`, bottom rule otherwise) has no trailing `\r\n`. Keep `total_rows_below_start` and `rows_up_from_bottom` exact so redraws and `clear_composer` never leave ghost lines or eat scrollback.
3. **Hermetic isolation**: `tui.rs` runs only when stdin and stdout are both TTYs and neither `-p` nor `--jsonl` is passed. Never write TUI chrome to `stdout` in one-shot mode.

#### Verify & Install From Source
```sh
cargo test
cargo install --path crates/mu-cli
```
