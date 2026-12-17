# 04: Agent loop, stateless bash tool, timeout/spill, meter, and AGENTS.md

**What to build:** The multi-turn FreeHand-style agent loop when `--no-tools` is not set: a short default system prompt, conditional `./AGENTS.md` loading, a single stateless `bash -c` tool with configurable timeout and process-group termination, >32 KB output truncation with spill-to-temp-file, and a per-turn context meter injected into every tool result and displayed on `stderr`.

**Blocked by:** 01: Tracer bullet — one-shot hermetic prompt over OpenAI Chat Completions, 02: Configuration file, precedence, and custom OpenAI-compatible providers

**Status:** done

- [x] When `--no-tools` is omitted, the harness registers the single `bash` tool (`command`, optional `timeout_secs`), executes tool calls returned by the model without interactive confirmation, and loops until the model finishes without tool calls.
- [x] Each `bash` call runs stateless `bash -c <command>` in the current working directory and returns exit code, duration, and captured `stdout`/`stderr`.
- [x] Commands exceeding `--bash-timeout` (default 60s) or the model's `timeout_secs` have their entire process group killed and return a structured timeout tool result to the model without crashing the run.
- [x] Output exceeding 32 KB is truncated to a ~16 KB head+tail preview and the full output is spilled to a temporary file whose path is included in the tool result.
- [x] Every tool result appends a compact one-line meter footer (`exit`, `duration`, `tokens`, `context %`, `turn`, `elapsed`) and emits a `Meter` event rendered to `stderr` (never polluting `stdout`).
- [x] `./AGENTS.md` in the current working directory is appended to the default system prompt only in normal agent mode, and is skipped when `--no-config`, `--no-tools`, or `--system-prompt` is active.
- [x] Black-box CLI tests with real `bash` subprocesses and the mock HTTP/SSE server verify multi-turn tool execution, timeout process-group kill, spill-to-file truncation, meter output, and `AGENTS.md` gating.
