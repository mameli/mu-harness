# Single `bash` tool, tiny system prompt, and transparent meter

In agent mode, the harness follows FreeHand's minimal philosophy: a short system prompt (~180 words), a single tool (`bash`), append-only JSONL sessions, and an explicit per-turn meter — with no specialized file tools, no MCP client, no plugins, and no hidden context compaction.

Specialized coding-agent tool suites (`read`, `write`, `edit`, `grep`, `glob`, `patch`) add schema weight to every request, introduce partial-diff failure modes, and require ongoing maintenance as models evolve. Modern frontier models already know standard Unix tools (`rg`, `sed`, `awk`, `git`, `python3`) well enough that a single `bash` tool covers the same surface with a fraction of the harness code.

Similarly, automatic background compaction hides what the model can still see and often drops critical details silently. Injecting a one-line meter (`exit`, `duration`, `tokens`, `context %`, `turn`, `elapsed`) into every tool result gives both the model and the user continuous visibility into context usage.

## Consequences

- When `bash` is enabled, commands execute directly without an interactive `[y/N]` confirmation prompt. The harness is a personal developer tool; untrusted or non-agentic runs use `--no-tools`.
- `./AGENTS.md` is appended to the system prompt only in normal agent mode (never when `--no-config` or `--no-tools` is active).
- There is no built-in compaction in v1; when a session grows large, the user starts a fresh session or inspects the JSONL file directly.
- Dedicated `read`/`edit` tools can be added later only if real usage shows `bash` alone causes recurring friction.
