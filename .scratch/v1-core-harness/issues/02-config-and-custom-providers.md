# 02: Configuration file, precedence, and custom OpenAI-compatible providers

**What to build:** Support for reading user defaults and custom OpenAI-compatible provider profiles (such as Ollama, MLX, llama.cpp, Mistral, Groq) from a minimal TOML configuration file under XDG config, enforcing strict precedence (`CLI flags > config > built-in defaults`) and skipping the config file entirely when `--no-config` is passed.

**Blocked by:** 01: Tracer bullet — one-shot hermetic prompt over OpenAI Chat Completions

**Status:** done

- [x] Reads `default_model`, `default_reasoning`, `bash_timeout_secs`, and `[providers.<name>]` blocks (`base_url`, `wire`, optional `api_key_env`) from the XDG config TOML file.
- [x] Running `mh -p "..."` without `--model` or `--reasoning` uses the configured defaults; passing CLI flags overrides them.
- [x] Calling a custom provider (with or without an API key, e.g. local Ollama/MLX vs Mistral) routes requests to its configured `base_url` and attaches the `Authorization` header only when a key is configured.
- [x] Passing `--no-config` ignores the TOML config file completely and exits with code `2` if `--model` is not explicitly provided.
- [x] Malformed config files fail cleanly with a single-line `error: <reason>` on `stderr` and exit code `2`.
- [x] Black-box CLI tests against the local mock HTTP/SSE server verify config loading, flag override precedence, custom keyless and keyed providers, and `--no-config` isolation.
