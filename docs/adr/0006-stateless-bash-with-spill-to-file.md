# Stateless `bash -c` execution with timeout and spill-to-file truncation

Each `bash` tool call spawns a fresh `bash -c <command>` subprocess in the harness's current working directory, with a default 60-second timeout (overridable per call by the model via `timeout_secs` or globally via `--bash-timeout`) and automatic spill-to-file truncation for outputs larger than 32 KB.

A persistent interactive shell or PTY preserves `cd` and shell variables across turns, but introduces prompt-detection heuristics, zombie process edge cases, and subtle state drift across platforms. Stateless `bash -c` is deterministic, trivial to time out cleanly by killing the process group, and matches how models naturally chain commands (`cd foo && cargo test`).

Unbounded command output (e.g. verbose test logs or `find` across a large repo) can blow up the context window in a single turn. Capping inline output at 32 KB while spilling the full output to a temporary file gives the model a preview plus the exact path to query with `rg`, `sed`, or `tail`.

## Consequences

- Working directory changes (`cd`) and exported environment variables do not persist across separate `bash` tool calls; the system prompt states this explicitly.
- On timeout, the harness terminates the entire subprocess group so background child processes are not orphaned, and returns a structured timeout message to the model instead of crashing the session.
- When output exceeds 32 KB, the tool returns a head+tail preview (~16 KB) alongside the spill file path (e.g. `/tmp/mh-out-<id>.log`). Spill files live in the OS temp directory and are not automatically deleted during the session so the model can inspect them in subsequent turns.
