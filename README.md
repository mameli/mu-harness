<p align="left">
  <img src="docs/assets/logo.svg" alt="mu" width="72" height="72" />
</p>

# mu-harness (`mu`)

`mu` is a personal terminal agent written in Rust. It compiles to a single 3.5 MB binary and starts in under 10 ms.

The name comes from the Greek letter μ, the SI prefix for micro (10^-6). It reflects a small binary, short startup time, and a minimal tool surface (`bash` and `view_image`), and pairs with [Pi](https://pi.dev/), which inspired its hermetic CLI flags.

`mu` combines the core of [FreeHand](https://github.com/microsoft/FreeHand) with the hermetic flags of [Pi](https://pi.dev/). It uses a short system prompt, a stateless `bash` tool with optional native OS sandboxing, a `view_image` tool for multimodal models, turn-scoped `reasoning_content` pass-through for thinking models, append-only JSONL sessions, and a per-turn token meter. It runs interactively in a terminal or as an isolated pipe for [Dimmela](https://github.com/mameli/Dimmela) and [Takku](https://github.com/mameli/Takku).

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

You can set a default model, aliases, and sandbox defaults in `~/.config/mu-harness/config.toml`:

```toml
default_model = "copilot/gpt-5.6-luna"

[aliases]
fast = "copilot/gpt-5.6-luna:off"
smart = "copilot/claude-sonnet-5.5:high"

[sandbox]
mode = "unrestricted"       # unrestricted (default) | workspace | read-only
network = false             # enable network in workspace mode
writable_paths = []         # extra writable directories (supports ~/)
```

Run `mu`:

```sh
# Interactive inline terminal UI (native scrollback, persistent history)
# Commands: /model, /default, /reasoning, /skill, /resume, /compact, /copy, /clear
# Shortcuts: Shift+Tab (cycle reasoning), Tab (completions), Ctrl+G ($EDITOR), !cmd / !!cmd, @file
mu                              # unrestricted (default)
mu --sandbox workspace          # confine writes to project, block $HOME & network
mu --sandbox workspace --network
mu --sandbox read-only          # read project only, no writes, no network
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

Measured on Apple Silicon macOS against `pi 1.10.0` using the same GitHub Copilot Enterprise account, the same Italian dictation prompt, the same system prompt, and hermetic flags with no tools and no session. Runs were interleaved (`n=20` for `--version`, `n=10` for one-shot) using `/usr/bin/time -l`:

| Metric | `pi` 1.10.0 | `mu` 0.1.5 |
| :--- | :---: | :---: |
| Cold start (`--version`, median, `n=20`) | 157.4 ms | 7.8 ms (20x faster) |
| Peak RAM (`--version`, median) | 102.4 MB | 2.8 MB (37x less) |
| Local CPU per one-shot (mean, `n=10`) | 351 ms (Node/JS) | <10 ms (Rust, >35x less) |
| Peak RAM per one-shot (median) | 135.2 MB | 13.6 MB (10x less) |
| One-shot (`copilot/gpt-5.6-luna`, reasoning off, `n=10`) | 1.11 s median (1.04 to 1.23 s) | 0.88 s median (0.83 to 1.48 s, -21%) |
| Runtime and size | Node.js and npm packages | Single binary (3.5 MB) |
| Hermetic isolation | 7 flags, settings next to auth | `--no-tools --no-session --no-config`, isolated `auth.json` |
| Agent tools | `bash`, `read`, `write`, `edit`, extensions, skills | `bash` (stateless, spill-to-file) + `view_image`, meter |
| Interactive UI | Full TUI and extension ecosystem | Inline terminal UI with native scrollback |

### Agent benchmark (Harbor / Terminal-Bench 2.0)

Evaluated with [Harbor](https://github.com/laude-institute/harbor) on an 8-task sample of `terminal-bench@2.0` using the same model (`openrouter/deepseek/deepseek-v4.1-flash`) and identical Docker containers (`adaptive-rejection-sampler` at default reasoning; the other 7 tasks at `reasoning_effort=medium`).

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

On this sample, `mu` matches `pi` in pass rate with roughly half the fixed turn-1 prompt overhead (~1.0k vs ~2.2k tokens) and lower total input token volume on multi-step build and CLI tasks. The Harbor adapter is included in [evals/harbor_mu_agent.py](evals/harbor_mu_agent.py):

```sh
PYTHONPATH=evals harbor run -d terminal-bench@2.0 \
  -a harbor_mu_agent:MuAgent \
  -m openrouter/deepseek/deepseek-v4.1-flash \
  --ak reasoning_effort=medium
```

`mu` trades breadth for speed and isolation. It starts faster, uses less disk space, and isolates runs for shell pipelines and host apps like Dimmela and Takku. `pi` covers more ground for interactive coding with extensions, skills, and more built-in providers.

## Documentation

- [SPEC.md](docs/SPEC.md): CLI contract, architecture, wire adapters, and auth, config, and session formats.
- [ADR 0001](docs/adr/0001-rust-workspace-core-and-cli.md): Rust workspace (`mu-core` and `mu-cli`), `tokio` (`current_thread`), and `reqwest` (`rustls`).
- [ADR 0002](docs/adr/0002-single-bash-tool-and-minimal-loop.md): Single `bash` tool, short system prompt, and per-turn meter.
- [ADR 0003](docs/adr/0003-oauth-and-isolated-auth-file.md): OAuth for Codex and Copilot with isolated `auth.json`.
- [ADR 0004](docs/adr/0004-hermetic-cli-contract.md): Hermetic CLI contract.
- [ADR 0005](docs/adr/0005-two-wire-adapters.md): Two wire adapters (`openai-responses` and `openai-chat-completions`).
- [ADR 0006](docs/adr/0006-stateless-bash-with-spill-to-file.md): Stateless `bash -c` with timeout and spill-to-file truncation.
- [ADR 0007](docs/adr/0007-native-bash-sandboxing.md): Optional native OS sandboxing (`sandbox-exec` on macOS, `bwrap` on Linux).
