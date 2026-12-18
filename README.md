<p align="left">
  <img src="docs/assets/logo.svg" alt="mu" width="72" height="72" />
</p>

# mu-harness (`mu`)

`mu` is a personal terminal agent written in Rust. It compiles to a single 3.4 MB binary and starts in about 5 ms.

The name comes from the Greek letter μ, the SI prefix for micro (10^-6). It reflects a small binary, short startup time, and a single `bash` tool, and pairs with [Pi](https://pi.dev/), which inspired its hermetic CLI flags.

`mu` combines the core of [FreeHand](https://github.com/microsoft/FreeHand) with the hermetic flags of [Pi](https://pi.dev/). It uses a short system prompt, one stateless `bash` tool, append-only JSONL sessions, and a per-turn token meter. It runs interactively in a terminal or as an isolated pipe for [Dimmela](https://github.com/mameli/Dimmela) and [Takku](https://github.com/mameli/Takku).

Read the usage guide at [mameli.github.io/mu-harness](https://mameli.github.io/mu-harness/).

## Install and quick start

### Homebrew on macOS and Linux

```sh
brew install mameli/mu/mu
```

### Cargo from Git

```sh
cargo install --git https://github.com/mameli/mu-harness mu-cli
```

Sign in to your providers. `mu` stores credentials in `~/.config/mu-harness/auth.json` with `0600` permissions:

```sh
mu auth login codex                                 # OpenAI / ChatGPT Codex OAuth (PKCE, --device for headless)
mu auth login copilot                               # GitHub Copilot Device Flow
mu auth login copilot --enterprise company.ghe.com  # GitHub Copilot Enterprise
mu auth login openrouter                            # OpenRouter API key
```

You can set a default model and aliases in `~/.config/mu-harness/config.toml`:

```toml
default_model = "copilot/gpt-5.6-luna"

[aliases]
fast = "copilot/gpt-5.6-luna:off"
smart = "copilot/claude-sonnet-5.5:high"
```

Run `mu`:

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

# Discovery and token export
mu auth status --json
mu auth print-token copilot
mu models --json
```

## Comparison with Pi

Measured on Apple Silicon macOS against `pi 1.10.0` using the same GitHub Copilot Enterprise account, the same Italian dictation prompt, the same system prompt, and hermetic flags with no tools and no session across 3 runs each:

| Metric | `pi` 1.10.0 | `mu` 0.1.2 |
| :--- | :---: | :---: |
| Cold start (`--version`) | 159 ms | 5.4 ms (29x faster) |
| Peak RAM (`--version`) | 102 MB | 2.7 MB (38x less) |
| Local CPU overhead per run | 0.35 s (Node/JS) | under 0.01 s (Rust) |
| Peak RAM (one-shot) | 135.6 MB | 13.6 MB (10x less) |
| One-shot (`copilot/gpt-5.6-luna`, reasoning off) | 1.42 s avg (1.03 to 2.15 s) | 1.27 s avg (0.99 to 1.78 s, -11%) |
| Runtime and size | Node.js and npm packages | Single binary (3.4 MB) |
| Hermetic isolation | 7 flags, settings next to auth | `--no-tools --no-session --no-config`, isolated `auth.json` |
| Agent tools | `bash`, `read`, `write`, `edit`, extensions, skills | One stateless `bash` tool, streaming spill-to-file, meter |
| Interactive UI | Full TUI and extension ecosystem | Inline terminal UI with native scrollback |

`mu` trades breadth for speed and isolation. It starts faster, uses less disk space, and isolates runs for shell pipelines and host apps like Dimmela and Takku. `pi` covers more ground for interactive coding with extensions, skills, and more built-in providers.

## Documentation

- [SPEC.md](docs/SPEC.md): CLI contract, architecture, wire adapters, and auth, config, and session formats.
- [ADR 0001](docs/adr/0001-rust-workspace-core-and-cli.md): Rust workspace (`mu-core` and `mu-cli`), `tokio` (`current_thread`), and `reqwest` (`rustls`).
- [ADR 0002](docs/adr/0002-single-bash-tool-and-minimal-loop.md): Single `bash` tool, short system prompt, and per-turn meter.
- [ADR 0003](docs/adr/0003-oauth-and-isolated-auth-file.md): OAuth for Codex and Copilot with isolated `auth.json`.
- [ADR 0004](docs/adr/0004-hermetic-cli-contract.md): Hermetic CLI contract.
- [ADR 0005](docs/adr/0005-two-wire-adapters.md): Two wire adapters (`openai-responses` and `openai-chat-completions`).
- [ADR 0006](docs/adr/0006-stateless-bash-with-spill-to-file.md): Stateless `bash -c` with timeout and spill-to-file truncation.
