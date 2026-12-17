# Native OAuth for Codex and Copilot with an isolated `auth.json`

In v1, the harness supports OAuth sign-in for **OpenAI (ChatGPT/Codex)** and **GitHub Copilot**, alongside API-key authentication for **OpenRouter** and any custom OpenAI-compatible or local endpoint. All credentials live in a dedicated `auth.json` file (`0600`) completely separate from `config.toml` and `sessions/`.

The main reason to build a personal harness rather than relying solely on direct HTTP calls is to reuse existing coding-agent subscriptions with millisecond cold start. Anthropic OAuth is deliberately excluded from v1 because Anthropic's terms and active enforcement against third-party OAuth clients carry unacceptable account risk; Google/Antigravity OAuth is deferred until needed.

Keeping credentials in an isolated `auth.json` instead of the OS Keychain or alongside settings/sessions solves two problems at once:
1. It works identically on macOS and headless Linux/VPS over SSH without keyring/DBus friction.
2. It avoids the coupling that complicates Pi and OpenCode in Dimmela and Takku: running with `--no-config --no-session --no-tools` reads `auth.json` and nothing else.

## Consequences

- `mh auth login copilot` uses GitHub's OAuth Device Flow (URL + user code), which works uniformly on desktop and headless SSH.
- `mh auth login codex` uses browser PKCE with a `localhost` callback, plus a `--device` / manual URL-paste fallback for headless VPS environments.
- Token refresh happens automatically before expiry and is serialized across concurrent invocations via an advisory lock file (`auth.json.lock`) and atomic write-then-rename so parallel runs (e.g. Dimmela and Takku at the same time) cannot corrupt `auth.json` or burn the same refresh token twice.
- Vendor OAuth endpoints and client flows are unofficial/mutable surfaces and will require occasional maintenance when upstream changes; isolating them in `auth.rs` keeps that churn out of the rest of the codebase.
- An explicit OAuth provider (`codex/*`, `copilot/*`) never falls back to ambient environment variables like `OPENAI_API_KEY` or `GITHUB_TOKEN`, preventing accidental per-token billing.
