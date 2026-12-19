# Native OS sandboxing for `bash` execution

`mu` isolates every `bash` tool call (and interactive `!cmd` / `!!cmd` shell escapes) using the host OS's native sandbox—Seatbelt (`sandbox-exec`) on macOS and Bubblewrap (`bwrap`) on Linux—without containers, daemons, or interactive per-command approval prompts.

Because `mu` exposes a single `bash` tool, confining that subprocess and its descendants covers tool execution in one place ([shell.rs](../../crates/mu-core/src/shell.rs) and [sandbox.rs](../../crates/mu-core/src/sandbox.rs)) while the main `mu` process continues handling provider HTTP requests, OAuth refresh, and sessions normally. Three explicit modes cover common workflows: `workspace` (default: read/write inside `cwd` and a private `0700` temp dir, personal `$HOME` hidden, network disabled unless `--network` or `network = true`), `read-only` (read `cwd`, write only to private `$TMPDIR`, no network), and `unrestricted` (direct `bash -c`, zero sandbox overhead).

## Consequences

- **Fail-closed startup**: when tools are enabled and mode is not `unrestricted`, `mu` verifies backend availability (`sandbox-exec` on macOS, `bwrap` on Linux) before making any provider request and exits with code `2` if unavailable—never silently falling back to `unrestricted`.
- **Sanitized environment**: in `read-only` and `workspace` modes, child processes receive an allowlisted environment (`PATH`, `LANG`, `TERM`, etc.) with `HOME` and `TMPDIR` pointed at the private `0700` directory, preventing ambient API keys (`OPENROUTER_API_KEY`, etc.) from leaking into shell commands.
- **Host-side parity**: `@file` expansion, `AGENTS.md`, and local `./skills` enforce canonicalized path checks against the same read policy so symlinks or absolute paths cannot bypass the sandbox via the main process.
- **Zero overhead for hermetic pipes**: `--no-tools` skips sandbox initialization completely, and `unrestricted` runs `bash -c` directly.
- **macOS deprecation note**: `sandbox-exec` is deprecated by Apple; keeping the backend isolated in `sandbox.rs` allows replacing it if macOS removes it in a future release.
