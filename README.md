<p align="left">
  <img src="docs/assets/logo.svg" alt="mu" width="72" height="72" />
</p>

# mu-harness (`mu`)

A fast, minimal personal agent harness in Rust (~5.8 MB single binary, ~4–7 ms cold start).

**Why `mu` (μ)?** In the Greek alphabet, **μ** (*mu*) is the international SI prefix for **micro** ($10^{-6}$). The name captures the design goal: a micro agent harness small enough in binary size, startup latency, and surface area to stay out of the way in both interactive terminal sessions and host apps — and a natural companion to [Pi](https://pi.dev/) (π), which inspired its hermetic CLI discipline.

It combines [FreeHand](https://github.com/microsoft/FreeHand)'s minimal core (tiny system prompt, single stateless `bash` tool, append-only JSONL sessions, transparent per-turn meter) with [Pi](https://pi.dev/)'s hermetic CLI discipline (`--no-tools --no-session --no-config`, clean `stdout`/`stderr` separation) — built for everyday terminal work and fast, isolated runs from [Dimmela](https://github.com/mameli/Dimmela) and [Takku](https://github.com/mameli/Takku).

**Docs & guide:** [mameli.github.io/mu-harness](https://mameli.github.io/mu-harness/)

## Install & Quick Start

### Homebrew (macOS & Linux)

```sh
brew install mameli/mu/mu
```

### Cargo (from Git)

```sh
cargo install --git https://github.com/mameli/mu-harness mu-cli
```

Sign in to your providers (credentials live in an isolated `~/.config/mu-harness/auth.json` with `0600` permissions):

```sh
mu auth login codex                                 # OpenAI / ChatGPT Codex OAuth (PKCE, --device for headless)
mu auth login copilot                               # GitHub Copilot Device Flow
mu auth login copilot --enterprise company.ghe.com  # GitHub Copilot Enterprise
mu auth login openrouter                            # OpenRouter API key
```

Optionally set a default model and aliases in `~/.config/mu-harness/config.toml`:

```toml
default_model = "copilot/gpt-5.6-luna"

[aliases]
fast = "copilot/gpt-5.6-luna:off"
smart = "copilot/claude-sonnet-5.5:high"
```

Run it:

```sh
# Interactive inline terminal UI (native scrollback, persistent history)
# Commands: /model, /default, /reasoning, /resume, /compact, /copy, /clear
# Shortcuts: Shift+Tab (cycle reasoning), Ctrl+G ($EDITOR), !cmd / !!cmd, @file
mu
mu "Summarize @README.md"
mu --continue
mu --resume

# One-shot hermetic pipe (no tools, no session, no config, plain text on stdout)
cat transcript.txt | mu -p "Clean up punctuation" \
  --no-tools --no-session --no-config \
  --model copilot/gpt-5.6-luna:off

# Append instructions without replacing the base system prompt
mu -p "Review @src/main.rs" --append-system-prompt "Be terse."

# Discovery & token export
mu auth status --json
mu auth print-token copilot
mu models --json
```

## Comparison with Pi

Measured head-to-head on macOS (Apple Silicon) against `pi 1.10.0` using the same GitHub Copilot Enterprise account, same Italian dictation prompt, same system prompt, and hermetic flags (no tools, no session, 3 runs each):

| Metric | `pi` (1.10.0) | `mu` (0.1.0) |
| :--- | :---: | :---: |
| **Cold start (`--version`)** | 184 ms | **7 ms** (~26× faster) |
| **Local CPU overhead per run** | ~0.35 s (Node/JS) | **~0.02 s** (Rust) |
| **One-shot (`copilot/claude-haiku-4.5`)** | 1.48 s avg (0.96–2.31 s) | **0.97 s avg** (0.80–1.09 s, **-34%**) |
| **One-shot (`copilot/gpt-5.6-luna`, reasoning off)** | 1.29 s avg (1.00–1.87 s) | **0.85 s avg** (0.73–0.96 s, **-34%**) |
| **Runtime / footprint** | Node.js + npm packages | Single native binary (**5.8 MB**) |
| **Hermetic isolation** | 6+ flags; settings sit next to auth | `--no-tools --no-session --no-config`; `auth.json` isolated |
| **Agent tools** | `bash`, `read`, `write`, `edit` + extensions/skills | Single stateless `bash` + spill-to-file + meter |
| **Interactive UI** | Mature TUI + rich ecosystem | Minimal inline terminal UI (native scrollback) |

**Trade-off:** `mu` is intentionally smaller — it wins on startup latency, binary footprint, and strict hermetic isolation for shell pipelines and host apps like Dimmela/Takku. `pi` remains broader for interactive coding with extensions, skills, and more built-in providers.

## Documentation

- [SPEC.md](docs/SPEC.md) — CLI contract, architecture, wire adapters, auth/config/session formats.
- [ADR 0001](docs/adr/0001-rust-workspace-core-and-cli.md) — Rust workspace (`mu-core` + `mu-cli`), `tokio` (`current_thread`), `reqwest` (`rustls`).
- [ADR 0002](docs/adr/0002-single-bash-tool-and-minimal-loop.md) — Single `bash` tool, tiny system prompt, transparent meter.
- [ADR 0003](docs/adr/0003-oauth-and-isolated-auth-file.md) — OAuth for Codex and Copilot with isolated `auth.json`.
- [ADR 0004](docs/adr/0004-hermetic-cli-contract.md) — Hermetic CLI contract.
- [ADR 0005](docs/adr/0005-two-wire-adapters.md) — Two wire adapters (`openai-responses`, `openai-chat-completions`).
- [ADR 0006](docs/adr/0006-stateless-bash-with-spill-to-file.md) — Stateless `bash -c` with timeout and spill-to-file truncation.
