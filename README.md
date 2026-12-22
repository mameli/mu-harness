<p align="left">
  <img src="docs/assets/logo.svg" alt="mu" width="72" height="72" />
</p>

# mu-harness (`mu`)

`mu` is a small Rust CLI for calling AI models with your own subscriptions and API providers. It compiles to a single 3.8 MB binary, starts in ~11 ms, and needs no background daemon.

Think of it as `curl` for LLMs you already pay for. It handles OAuth for OpenAI Codex and GitHub Copilot (including Enterprise), API keys for OpenRouter, and OpenAI-compatible local or hosted endpoints, built for shell pipelines and local apps like [Dimmela](https://github.com/mameli/Dimmela) and [Takku](https://github.com/mameli/Takku).

The name comes from the Greek letter μ, the SI prefix for micro (10^-6). It borrows its hermetic CLI flags from [Pi](https://pi.dev/) and keeps a minimal loop inspired by [FreeHand](https://github.com/microsoft/FreeHand).

What it focuses on:

- Fast cold start (11.0 ms median) and low memory (2.8 MB on `--version`, 13.8 MB peak on a one-shot call) with no Node or Python runtime.
- Hermetic pipe mode (`--pipe`), shorthand for `--no-tools --no-session --no-config`. Only the model response goes to `stdout`, with zero disk writes.
- Isolated credentials in `~/.config/mu-harness/auth.json` (`0600`). OAuth providers (`codex`, `copilot`, `xai`, `meta`) never fall back to ambient environment variables.
- Automation controls: connect and stream-idle timeouts (`--timeout`), exponential-backoff retries on transient `429`/`5xx`/network errors (`--retries`), structured output via `--json-schema`, `--max-tokens` / `--temperature`, repeatable `--image`, `--jsonl` event streaming, `--max-turns`, and `cached_tokens` tracking.
- Third-party coding plans and custom providers: built-in presets for `opencode-go`, `zai`, `minimax`, and `kimi` (API key or OAuth) alongside `codex`, `copilot`, `xai`, `meta`, and `openrouter`; `anthropic-messages` wire adapter (API-key / coding-plan endpoints only); custom `headers` and `reasoning_dialect` in `config.toml`; and an optional `mu acp` JSON-RPC 2.0 server over `stdio`.

`mu` also includes a basic `bash` + `view_image` agent loop, optional OS sandboxing (`sandbox-exec` / `bwrap`), an inline terminal UI, and append-only JSONL sessions. There are no file-editing tools (`read`/`edit`/`patch`), no plugin runtime, and no MCP client. For daily coding or multi-file refactors, use [Pi](https://pi.dev/), Claude Code, or Codex.

Usage guide: [mameli.github.io/mu-harness](https://mameli.github.io/mu-harness/).

## Install and quick start

### Homebrew on macOS and Linux

```sh
brew install mameli/mu/mu
```

### Cargo from Git

```sh
cargo install --git https://github.com/mameli/mu-harness mu-cli
```

Sign in to your providers. Credentials are saved to `~/.config/mu-harness/auth.json` with `0600` permissions:

```sh
mu auth login codex                                 # OpenAI / ChatGPT Codex OAuth (PKCE, --device for headless)
mu auth login copilot                               # GitHub Copilot Device Flow
mu auth login copilot --enterprise company.ghe.com  # GitHub Copilot Enterprise
mu auth login xai                                   # xAI SuperGrok / X Premium (Device Flow)
mu auth login meta                                  # Meta Muse subscription (Device Flow)
mu auth login kimi                                  # Kimi Code OAuth Device Flow (or pass --api-key / KIMI_API_KEY)
mu auth login openrouter                            # OpenRouter API key
mu auth login opencode-go                           # OpenCode Go API key (or OPENCODE_API_KEY)
```

Run one-shot calls in scripts or pipes:

```sh
# Hermetic one-shot pipe (--pipe = --no-tools --no-session --no-config)
cat transcript.txt | mu --pipe -p "Clean up punctuation" \
  --model copilot/gpt-5.6-luna:off

# Structured JSON output with timeout and retries
cat notes.txt | mu --pipe -p "Extract action items" \
  --model openrouter/openai/gpt-4.1-mini \
  --json-schema @schema.json --timeout 30 --retries 2

# Credential checks, raw token export, and model discovery
mu auth status --json
mu auth print-token copilot
mu models --json
mu models --refresh --json

# Image attachments in hermetic pipe mode, plus token/temperature guardrails
mu --pipe -p "Summarize this screenshot" \
  --model openrouter/openai/gpt-4.1-mini \
  --image shot.png --max-tokens 512 --temperature 0

# Optional Agent Client Protocol (ACP) server over stdio
mu acp --sandbox workspace

# Typed decision queries via OpenRouter Decisions API
cat ticket.txt | mu decide -m openrouter/typesafe/jev-1.16 \
  -q "Classify the ticket" \
  --choice "billing=Invoices, payments" "technical=Bugs, crashes" "spam"

cat email.txt | mu decide --predicate "Needs a reply today?" # uses default_decision_model
```

You can store defaults, model aliases, and custom OpenAI-compatible endpoints (Ollama, MLX, llama.cpp, Groq) in `~/.config/mu-harness/config.toml`:

```toml
default_model = "copilot/gpt-5.6-luna"
default_decision_model = "openrouter/typesafe/jev-1.16"

[aliases]
fast = "copilot/gpt-5.6-luna:off"
smart = "copilot/claude-sonnet-5.5:high"

[providers.ollama]
base_url = "http://127.0.0.1:11434/v1"
wire = "openai-chat-completions"

[providers.custom_gw]
base_url = "https://gateway.example/v1"
wire = "openai-chat-completions"
api_key_env = "CUSTOM_GW_KEY"
reasoning_dialect = "reasoning-object"

[providers.custom_gw.headers]
X-Custom-Client = "mu"

[providers.coding_plan]
base_url = "https://api.minimax.io/anthropic"
wire = "anthropic-messages"
api_key_env = "MINIMAX_API_KEY"
```

When you want the optional built-in loop or inline UI:

```sh
mu -p "Inspect @src/main.rs" --max-turns 5 --append-system-prompt "Be terse."
mu                              # unrestricted (default)
mu --sandbox workspace          # confine writes to project, block $HOME & network
mu --sandbox read-only          # read project only, no writes, no network
mu "Summarize @README.md"
mu --continue
mu --resume
```

## Overhead comparison with Pi

People often script Node-based coding agents like `pi` in headless mode to reuse Codex or Copilot OAuth subscriptions. Measured on Apple Silicon macOS against `pi 1.10.0` with the same GitHub Copilot Enterprise account, Italian dictation prompt, system prompt, and hermetic flags (no tools, no session). Runs were interleaved (`n=20` for `--version`, `n=10` for one-shot) using `/usr/bin/time -l`:

| Metric | `pi` 1.10.0 | `mu` 0.1.7 |
| :--- | :---: | :---: |
| Cold start (`--version`, median, `n=20`) | 173.4 ms | 11.0 ms (16x faster) |
| Peak RAM (`--version`, median) | 102.3 MB | 2.8 MB (37x less) |
| Local CPU per one-shot (mean, `n=10`) | 368 ms (Node/JS) | <10 ms (Rust, >35x less) |
| Peak RAM per one-shot (median) | 134.6 MB | 13.8 MB (10x less) |
| One-shot (`copilot/gpt-5.6-luna`, reasoning off, `n=10`) | 1.15 s median (1.08 to 1.57 s) | 0.99 s median (0.94 to 1.42 s, -14%) |
| Runtime and size | Node.js and npm packages | Single binary (3.8 MB) |
| Hermetic isolation | 8 flags, settings next to auth | `--pipe` (`--no-tools --no-session --no-config`), isolated `auth.json` |

On a single call from a terminal, the ~156 ms wall-time gap is small because model generation dominates. Startup time and memory matter when host apps like Dimmela or Takku spawn `mu` repeatedly, when shell loops run calls in parallel, or inside tight containers and CI runners.

## Optional agent loop

When tools are enabled, `mu` gives the model stateless `bash` (with optional `sandbox-exec` or `bwrap` sandboxing and spill-to-file truncation) plus `view_image`, with turn-scoped `reasoning_content` pass-through. It is not tuned for daily coding. To verify the loop itself works end to end, we ran an 8-task sample of `terminal-bench@2.0` via [Harbor](https://github.com/laude-institute/harbor) using `openrouter/deepseek/deepseek-v4.1-flash`: both `mu 0.1.5` and `pi` passed 6 of 8 tasks (75%), with `mu` using about half the turn-1 prompt overhead (~1.0k vs ~2.2k tokens).

<details>
<summary>Terminal-Bench 2.0 sample results (8 tasks)</summary>

Identical Docker containers (`adaptive-rejection-sampler` at default reasoning; the other 7 tasks at `reasoning_effort=medium`).

| Task | `pi` (Harbor built-in) | `mu` 0.1.5 |
| :--- | :---: | :---: |
| `adaptive-rejection-sampler` | 0.0 (18m24s · 2.52M in) | **1.0** (17m50s · 571k in) |
| `bn-fit-modify` | 0.0 (145s · 185k in) | 0.0 (130s · 95k in) |
| `break-filter-js-from-html` | 1.0 (93s · 129k in) | **1.0** (**28s** · **15k in**) |
| `build-cython-ext` | 1.0 (310s · 1.44M in) | 1.0 (386s · 1.06M in) |
| `build-pmars` | 1.0 (95s · 221k in) | 1.0 (101s · 100k in) |
| `build-pov-ray` | 1.0 (272s · 2.01M in) | **1.0** (**105s** · **199k in**) |
| `cancel-async-tasks` | **1.0** (45s · 40k in) | 0.0 (89s · 20k in) |
| `chess-best-move` | 1.0 (51s · 84k in) | 1.0 (58s · 149k in) |
| **Total (8 tasks)** | **6 / 8 (75%)** | **6 / 8 (75%)** |

Reproduce with [evals/harbor_mu_agent.py](evals/harbor_mu_agent.py):

```sh
PYTHONPATH=evals harbor run -d terminal-bench@2.0 \
  -a harbor_mu_agent:MuAgent \
  -m openrouter/deepseek/deepseek-v4.1-flash \
  --ak reasoning_effort=medium
```

</details>

## Documentation

- [SPEC.md](docs/SPEC.md): CLI contract, architecture, wire adapters, and auth, config, and session formats.
- [ADR 0001](docs/adr/0001-rust-workspace-core-and-cli.md): Rust workspace (`mu-core` and `mu-cli`), `tokio` (`current_thread`), and `reqwest` (`rustls`).
- [ADR 0002](docs/adr/0002-single-bash-tool-and-minimal-loop.md): Single `bash` tool, short system prompt, and per-turn meter.
- [ADR 0003](docs/adr/0003-oauth-and-isolated-auth-file.md): OAuth for Codex and Copilot with isolated `auth.json`.
- [ADR 0004](docs/adr/0004-hermetic-cli-contract.md): Hermetic CLI contract.
- [ADR 0005](docs/adr/0005-two-wire-adapters.md): Two wire adapters (`openai-responses` and `openai-chat-completions`).
- [ADR 0006](docs/adr/0006-stateless-bash-with-spill-to-file.md): Stateless `bash -c` with timeout and spill-to-file truncation.
- [ADR 0007](docs/adr/0007-native-bash-sandboxing.md): Optional native OS sandboxing (`sandbox-exec` on macOS, `bwrap` on Linux).
