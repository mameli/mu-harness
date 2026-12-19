# Hermetic CLI contract for Dimmela, Takku, and shell pipelines

The CLI treats stateless, isolated execution as a first-class contract rather than an afterthought: `--pipe` (shorthand for `--no-tools --no-session --no-config`), `--system-prompt`, `--model`, `--reasoning`, `--json-schema`, `--timeout`, and `--retries` guarantee that a run has zero tools, reads none of the user's configuration or `AGENTS.md`, writes nothing to disk, handles transient network/provider failures cleanly, and emits only the model's answer on `stdout`.

Dimmela (ADR 0005) and Takku (ADR 0017) feed untrusted text (dictations quoting other people, meeting transcripts) into coding-agent CLIs. Existing CLIs require fragile workarounds to strip tools, avoid saving sessions, fake `HOME`, or discover models from debug logs. Designing the hermetic contract into `mu` from day one eliminates every one of those hacks.

## Consequences

- `--pipe` is an exact shorthand for `--no-tools --no-session --no-config`.
- Under `--no-tools`, no tool definitions are sent in the API payload, `@file` expansion is disabled, and the loop terminates after a single assistant turn.
- Under `--no-config`, `config.toml` and `AGENTS.md` are skipped entirely and `--model <provider>/<model>` is mandatory so the caller always controls the exact provider and model.
- Under `--no-session`, no session directory is created and no JSONL file is read or written.
- `--json-schema <json|file|@file>` enforces structured JSON output across both wire adapters (`response_format` for Chat Completions, `text.format` for OpenAI Responses).
- Network calls enforce a connect timeout (`15s`) and a configurable request/stream-idle timeout (`--timeout`, default `120s`), and automatically retry transient errors (`408`, `429`, `5xx`, `529`, pre-stream network errors) with exponential backoff + jitter (`--retries`, default `2`, `0` disables) only before any output delta is emitted.
- In default one-shot mode, `stdout` contains strictly the streamed model text; errors, warnings, tool traces, and meter lines go to `stderr`. Machine consumers that want the full event stream (including `cached_tokens`) pass `--jsonl`.
- Failures print a single concise `error: <reason>` line on `stderr` with distinct exit codes (`1` runtime/API, `2` CLI usage, `3` auth failure, `130` interrupted), with no usage wall or `--help` footer.
- `mu auth status --json` (local check, no network) and `mu models --json` provide fast discovery for external integrators.
