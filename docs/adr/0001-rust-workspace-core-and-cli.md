# Rust workspace split into `core` and `cli`

The harness is written in Rust as a two-crate Cargo workspace (`mu-core` library and `mu-cli` binary), using `tokio` with `current_thread` flavor and `reqwest` backed by `rustls`.

Process startup speed is a primary requirement: Dimmela invokes the harness on the hot path of every dictation, and interactive terminal commands should feel instant. Node, Bun, and Python pay 50–300 ms of interpreter startup on every invocation and ship large runtimes; Swift is fast on macOS but awkward on headless Linux VPSs. Rust produces a single native binary with ~2–5 ms cold start on both macOS and Linux, and is already installed on the host.

Splitting `core` from `cli` on day one keeps the agent loop, wire adapters, OAuth, and session log decoupled from terminal rendering. `core` exposes an async stream of typed events (`TextDelta`, `ReasoningDelta`, `ToolCall`, `ToolResult`, `Meter`, `Done`, `Error`), so v1 ships only a one-shot CLI and minimal line-oriented REPL while leaving a clean seam for a future TUI (`ratatui`) or JSONL RPC daemon.

## Consequences

- `tokio` uses `current_thread` rather than a multi-threaded work-stealing pool, avoiding thread-pool startup latency and keeping memory overhead minimal while still supporting SSE streaming, subprocess timeouts, and `SIGINT` cancellation.
- `reqwest` uses `rustls` instead of `native-tls`/OpenSSL, eliminating system library mismatches when building or running on Linux VPSs.
- No terminal UI code, ANSI escape formatting, or `clap` types may leak into `mu-core`.
- Compile times are higher than Go or interpreted languages, so dependencies in `Cargo.toml` are kept intentionally small.
