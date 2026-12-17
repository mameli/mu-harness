# 07: OpenAI Codex OAuth and `openai-responses` wire adapter

**What to build:** End-to-end OpenAI ChatGPT/Codex subscription support: signing in via browser PKCE localhost callback (with `--device` / manual URL-paste fallback for headless VPSs), automatic file-locked atomic token refresh, and the `openai-responses` SSE wire adapter supporting streaming text, reasoning, tool calls, usage accounting, and `--reasoning` mapping for `codex/*` models.

**Blocked by:** 03: Isolated auth storage, file-locked atomic updates, and auth/model discovery

**Status:** done

- [x] `mh auth login codex` performs browser PKCE OAuth with a `localhost` callback and stores access token, refresh token, expiry, and account ID in the isolated auth file.
- [x] `mh auth login codex --device` (or headless fallback when no browser is available) allows completing authentication without a local browser.
- [x] Calling `--model codex/<model>` uses the `openai-responses` SSE wire adapter, streaming `TextDelta`, `ReasoningDelta`, `ToolCall`, usage/meter data, and mapping `--reasoning <off|low|medium|high>` to the Responses API dialect.
- [x] Expired Codex tokens refresh automatically before the request under the auth file lock; parallel `mh` invocations against a mock endpoint that rejects duplicate refresh-token use both succeed without burning the token.
- [x] Missing or unrefreshable Codex credentials exit with code `3` and a single-line `error: <reason>` on `stderr`, never falling back to `OPENAI_API_KEY`.
- [x] Black-box tests against a local mock OAuth + Responses API HTTP/SSE server verify PKCE/headless login, concurrent refresh locking, hermetic one-shot calls, and multi-turn tool calls over `openai-responses`.
