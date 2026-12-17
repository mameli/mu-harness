# 06: GitHub Copilot OAuth (Device Flow and concurrent session token refresh)

**What to build:** End-to-end GitHub Copilot subscription support: signing in via GitHub's OAuth Device Flow (`mh auth login copilot`), automatically exchanging and refreshing short-lived Copilot session tokens with file-locked atomic updates to the isolated auth file, and running `copilot/*` models over `openai-chat-completions` in both hermetic and agent modes.

**Blocked by:** 03: Isolated auth storage, file-locked atomic updates, and auth/model discovery

**Status:** done

- [x] `mh auth login copilot` initiates GitHub's OAuth Device Flow, prints the verification URL and user code (working identically on macOS and headless Linux/SSH), polls until authorized, and stores the GitHub token plus Copilot session token in the isolated auth file.
- [x] Calling `--model copilot/<model>` automatically exchanges/refreshes the short-lived Copilot session token when expired or within a 60-second safety margin, routing requests to the Copilot API base URL over `openai-chat-completions`.
- [x] Two parallel `mh` processes hitting an expired Copilot token coordinate via the auth file lock so only one refreshes and both succeed without corrupting the auth file.
- [x] Missing or unrefreshable Copilot credentials exit with code `3` and a single-line `error: <reason>` on `stderr`, never falling back to `GITHUB_TOKEN`.
- [x] Black-box tests against a local mock OAuth + Copilot HTTP/SSE server verify Device Flow login (using injectable poll interval), concurrent parallel refresh, and end-to-end streaming inference.
