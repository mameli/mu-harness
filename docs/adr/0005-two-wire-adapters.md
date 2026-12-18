# Two wire adapters: `openai-responses` and `openai-chat-completions`

`mu-core` implements exactly two HTTP/SSE wire adapters in v1:
- `openai-responses` — used by the OpenAI Codex OAuth backend (and optionally OpenAI direct).
- `openai-chat-completions` — used by GitHub Copilot, OpenRouter, and any custom OpenAI-compatible remote or local endpoint (Ollama, MLX, llama.cpp, Mistral, Groq).

Both adapters normalize streaming SSE frames, tool calls, reasoning deltas, and token usage into the same internal `Event` stream so the agent loop and CLI remain completely provider-agnostic.

A single Chat Completions adapter is not enough because the ChatGPT/Codex OAuth backend speaks the Responses API wire format. Conversely, implementing vendor-specific adapters (Anthropic Messages, Google Gemini) is deferred until a provider in v1 actually requires them.

## Consequences

- Each adapter owns its own request serialization (including mapping `--reasoning <off|low|medium|high>` to the dialect expected by that wire format) and SSE frame parser.
- Adding a new OpenAI-compatible provider (e.g. a local MLX server or Groq) requires only a `[providers.<name>]` block in `config.toml`, with zero Rust code changes.
- Adding Anthropic direct or Google OAuth in a future version means adding one new wire adapter module under `mu-core/src/provider/` without touching the loop or CLI.
