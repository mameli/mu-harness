# 01: Tracer bullet — one-shot hermetic prompt over OpenAI Chat Completions

**What to build:** A working Rust workspace (`core` library and `cli` binary) that lets a user run a one-shot prompt from the command line or piped standard input against an OpenAI Chat Completions endpoint (using OpenRouter via environment variable) in hermetic mode (`--no-tools`, `--no-session`, `--no-config`, `--system-prompt`, `--model`, `--reasoning`), streaming plain text to `stdout` (or structured events with `--jsonl`) and clean single-line errors to `stderr` with distinct exit codes. Includes the black-box CLI integration test harness backed by a local mock HTTP/SSE server.

**Blocked by:** None (can start immediately)

**Status:** done

- [x] Two-crate Cargo workspace compiles cleanly with `tokio` (`current_thread`) and `reqwest` (`rustls`), with `core` exposing a typed `Event` stream free of terminal rendering or CLI parsing.
- [x] Running `mh -p "..." --no-tools --no-session --no-config --model openrouter/<model>` streams only the model's final text to `stdout` and exits `0`.
- [x] Piping input on `stdin` works standalone or appended after `-p` separated by a blank line.
- [x] `--system-prompt` supports both inline text and `@<path>` file loading and replaces the default system prompt completely.
- [x] `--reasoning <off|low|medium|high>` maps cleanly to the Chat Completions wire payload and omits reasoning parameters when unset.
- [x] `--jsonl` emits one JSON-serialized `Event` per line (`TextDelta`, `ReasoningDelta`, `Meter`, `Done`, `Error`) to `stdout`.
- [x] Under `--no-tools`, no tool definitions are sent in the API payload and the loop executes a single turn.
- [x] Failures print a single concise `error: <reason>` line to `stderr` (no usage dump or `--help` hint) and exit with `1` (runtime/API), `2` (CLI usage / missing `--model` under `--no-config`), `3` (missing/rejected auth), or `130` (`SIGINT`).
- [x] Black-box integration tests spawn the compiled `mh` binary in isolated temp XDG directories against a local mock HTTP/SSE server and verify all of the above end-to-end.
