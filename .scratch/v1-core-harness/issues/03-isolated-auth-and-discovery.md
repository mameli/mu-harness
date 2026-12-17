# 03: Isolated auth storage, file-locked atomic updates, and auth/model discovery

**What to build:** A dedicated `0600` JSON credentials store under XDG config (completely separate from user configuration and sessions) with advisory file locking and atomic write-then-rename, plus `auth login` (for API-key providers), `auth logout`, local-only `auth status --json`, `models --json`, and strict isolation preventing OAuth providers from falling back to ambient API-key environment variables.

**Blocked by:** 01: Tracer bullet — one-shot hermetic prompt over OpenAI Chat Completions

**Status:** done

- [x] Credentials are stored in an isolated auth file created with `0600` permissions on Unix, updated via an advisory lock file and atomic temp-file rename.
- [x] `mh auth login <api-key-provider>` stores the provider's API key in the isolated auth file; `mh auth logout <provider>` removes only that provider's entry.
- [x] API-key providers resolve credentials from the isolated auth file first, falling back to their configured environment variable; OAuth providers (`codex`, `copilot`) never fall back to ambient API-key environment variables.
- [x] `mh auth status --json` inspects the isolated auth file locally without making any network requests and reports configured/signed-in status per provider.
- [x] `mh models [--provider <name>] --json` returns available `provider/model` entries (querying provider catalogs where available with an offline static fallback).
- [x] Running with `--no-config --no-session --no-tools` still reads credentials from the isolated auth file and touches no other config or data files.
- [x] Black-box CLI tests verify `0600` permissions, auth login/logout/status, `models --json`, and env-var isolation.
