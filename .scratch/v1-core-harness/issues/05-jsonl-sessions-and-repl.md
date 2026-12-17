# 05: Append-only JSONL sessions and minimal interactive REPL

**What to build:** Append-only JSONL session persistence under XDG data with `--continue` and `--session` resumption (and guaranteed zero disk writes under `--no-session`), plus a minimal line-oriented interactive REPL when `mh` is invoked on a TTY without a one-shot prompt.

**Blocked by:** 04: Agent loop, stateless bash tool, timeout/spill, meter, and AGENTS.md

**Status:** done

- [x] Interactive and agent runs create an append-only JSONL session file under XDG data whose first line holds session metadata (`id`, `cwd`, `model`, `created_at`) followed by conversation messages and usage records.
- [x] `--continue` resumes the most recent session recorded for the current working directory; `--session <id|path>` resumes or creates a specific session file.
- [x] Passing `--no-session` creates no session directory and reads or writes no session files.
- [x] Invoking `mh` on a TTY with no `-p` prompt starts a minimal line-oriented REPL that streams model text to `stdout`, prints compact tool/meter summaries to `stderr`, and preserves conversation state across user turns.
- [x] Pressing `Ctrl+C` (`SIGINT`) during an active turn cancels the in-flight request or child process group cleanly without leaving orphaned processes, and exits with code `130` in one-shot mode.
- [x] Black-box tests verify JSONL session creation, `--continue`/`--session` replay across invocations, zero filesystem side effects under `--no-session`, and multi-turn REPL input/output.
