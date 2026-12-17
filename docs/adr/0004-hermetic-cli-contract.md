# Hermetic CLI contract for Dimmela, Takku, and shell pipelines

The CLI treats stateless, isolated execution as a first-class contract rather than an afterthought: `--no-tools`, `--no-session`, `--no-config`, `--system-prompt`, `--model`, and `--reasoning` guarantee that a run has zero tools, reads none of the user's configuration or `AGENTS.md`, writes nothing to disk, and emits only the model's answer on `stdout`.

Dimmela (ADR 0005) and Takku (ADR 0017) feed untrusted text (dictations quoting other people, meeting transcripts) into coding-agent CLIs. Existing CLIs require fragile workarounds to strip tools, avoid saving sessions, fake `HOME`, or discover models from debug logs. Designing the hermetic contract into `mh` from day one eliminates every one of those hacks.

## Consequences

- Under `--no-tools`, the `bash` tool definition is never sent in the API payload and the loop terminates after a single assistant turn.
- Under `--no-config`, `config.toml` and `AGENTS.md` are skipped entirely and `--model <provider>/<model>` is mandatory so the caller always controls the exact provider and model.
- Under `--no-session`, no session directory is created and no JSONL file is read or written.
- In default one-shot mode, `stdout` contains strictly the streamed model text; errors, warnings, tool traces, and meter lines go to `stderr`. Machine consumers that want the full event stream pass `--jsonl`.
- Failures print a single concise `error: <reason>` line on `stderr` with distinct exit codes (`1` runtime/API, `2` CLI usage, `3` auth failure, `130` interrupted), with no usage wall or `--help` footer.
- `mh auth status --json` (local check, no network) and `mh models --json` provide fast discovery for external integrators.
