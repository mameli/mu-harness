# Minimal tool surface (`bash` + `view_image`), tiny system prompt, and transparent meter

`mu` is primarily a fast, hermetic LLM runner for pipes, scripts, and local host apps, with a deliberately minimal interactive/agent mode for occasional use. In agent mode, it follows FreeHand's minimal philosophy: a short system prompt, a tiny tool surface (`bash` plus `view_image` for multimodal inspection), append-only JSONL sessions, explicit user-triggered `/compact` (never automatic or hidden), and a per-turn token meter — with no specialized file-editing tools (`read`/`write`/`edit`/`patch`), no MCP client, and no plugin runtime.

Specialized coding-agent tool suites add schema weight to every request, introduce partial-diff failure modes, and require ongoing maintenance as models evolve. Because `mu` is not intended as a full-time coding IDE/agent, keeping only `bash` and `view_image` gives a functional fallback loop with minimal harness complexity.

Similarly, automatic background compaction hides what the model can still see and often drops critical details silently. Injecting a one-line meter (`exit`, `duration`, `tokens` including `cached`, `turn`, `elapsed`) into every tool result gives both the model and the user continuous visibility into context usage.

## Consequences

- When `bash` is enabled, commands execute directly without an interactive `[y/N]` confirmation prompt (optionally confined via `--sandbox workspace|read-only`). Untrusted or non-agentic runs use `--pipe` (or `--no-tools --no-session --no-config`).
- `./AGENTS.md` is appended to the system prompt only in normal agent mode (never when `--no-config` or `--no-tools` is active).
- Context compaction is strictly explicit via `/compact [focus]` in interactive sessions; it never runs automatically.
- Non-interactive agent runs can bound iterations via `--max-turns <N>` (or `max_turns` in `config.toml`) to prevent runaway tool loops.
- The interactive TUI is intentionally kept minimal and frozen in scope; core engineering effort focuses on the hermetic runner and `mu-core` reliability.
