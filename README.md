<p align="left">
  <img src="docs/assets/logo.svg" alt="mu" width="72" height="72" />
</p>

# mu-harness (`mu`)

A fast, minimal personal agent harness in Rust.

It combines two ideas:

- **FreeHand's minimal core**: a tiny system prompt, a single `bash` tool, transparent append-only JSONL sessions, and an explicit per-turn context meter instead of hidden scaffolding.
- **Pi's hermetic CLI discipline**: first-class stateless execution (`--no-tools --no-session --no-config`), clean `stdout`/`stderr` separation, fast model/auth discovery, and millisecond cold start — built to integrate cleanly with [Dimmela](https://github.com/mameli/Dimmela) and [Takku](https://github.com/mameli/Takku) as well as everyday terminal work on macOS and Linux.

## Status

v1 implemented and verified against the black-box CLI integration test suite (22 tests covering Tickets 01–07). Ready for live OAuth login testing (`mu auth login codex` / `mu auth login copilot`).

## Scope (v1)

- **Single binary in Rust** (`core` library + `cli` binary workspace), targeting macOS and Linux with ~2–5 ms cold start and no OpenSSL dependency.
- **Two modes**:
  - **One-shot** (`mu -p "..."` or piped `stdin`), streaming plain text to `stdout` (or structured events with `--jsonl`).
  - **Minimal line-oriented REPL** (`mu`) for interactive agent sessions. TUI and RPC/daemon modes are intentionally deferred to later phases.
- **Providers & Auth**:
  - OpenAI / ChatGPT (Codex) via OAuth (PKCE localhost callback + headless fallback).
  - GitHub Copilot via OAuth Device Flow.
  - OpenRouter and any OpenAI-compatible API or local endpoint (Ollama, MLX, llama.cpp, Mistral, Groq) via API key.
  - Credentials stored in an isolated `auth.json` (`0600`), completely separate from `config.toml` and sessions.
- **One tool**: stateless `bash` with model-overridable timeout and spill-to-file truncation. Disabled completely with `--no-tools`.

## Documentation

- [SPEC.md](docs/SPEC.md) — full v1 specification (CLI contract, architecture, wire adapters, auth/config/session formats, Dimmela/Takku integration).
- [ADR 0001](docs/adr/0001-rust-workspace-core-and-cli.md) — Rust workspace (`core` + `cli`) with `tokio` (`current_thread`) and `reqwest` (`rustls`).
- [ADR 0002](docs/adr/0002-single-bash-tool-and-minimal-loop.md) — Single `bash` tool, tiny system prompt, and transparent meter without hidden compaction.
- [ADR 0003](docs/adr/0003-oauth-and-isolated-auth-file.md) — OAuth for OpenAI Codex and GitHub Copilot with isolated `auth.json`.
- [ADR 0004](docs/adr/0004-hermetic-cli-contract.md) — Hermetic CLI contract for Dimmela, Takku, and shell pipelines.
- [ADR 0005](docs/adr/0005-two-wire-adapters.md) — Two wire adapters: `openai-responses` and `openai-chat-completions`.
- [ADR 0006](docs/adr/0006-stateless-bash-with-spill-to-file.md) — Stateless `bash -c` execution with configurable timeout and spill-to-file output truncation.
