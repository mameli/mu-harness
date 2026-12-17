mod common;

use common::{MockResponse, MockServer, TestEnv};
use serde_json::{Value, json};
#[cfg(unix)]
use std::os::unix::fs::PermissionsExt;

#[test]
fn auth_login_logout_status_and_0600_permissions() {
    let env = TestEnv::new();

    // Initially openrouter is signed out
    let out = env.cmd().args(["auth", "status", "--json"]).output().unwrap();
    assert_eq!(out.status.code(), Some(0));
    let statuses: Vec<Value> = serde_json::from_slice(&out.stdout).unwrap();
    let or = statuses.iter().find(|s| s["provider"] == "openrouter").unwrap();
    assert_eq!(or["signed_in"], false);

    // Login openrouter with --api-key
    let out = env
        .cmd()
        .args(["auth", "login", "openrouter", "--api-key", "sk-stored-999"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(0));

    let auth_path = env.xdg_config.join("micro-harness").join("auth.json");
    assert!(auth_path.exists());
    #[cfg(unix)]
    {
        let mode = std::fs::metadata(&auth_path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
    }

    // Status now reports signed_in = true
    let out = env.cmd().args(["auth", "status", "--json"]).output().unwrap();
    assert_eq!(out.status.code(), Some(0));
    let statuses: Vec<Value> = serde_json::from_slice(&out.stdout).unwrap();
    let or = statuses.iter().find(|s| s["provider"] == "openrouter").unwrap();
    assert_eq!(or["signed_in"], true);
    assert_eq!(or["auth_type"], "api_key");

    // Hermetic run (--no-config --no-session --no-tools) still reads auth.json
    let server = MockServer::start_queue(vec![MockResponse::sse(&[
        r#"{"choices":[{"delta":{"content":"auth-ok"},"finish_reason":"stop"}]}"#,
    ])]);
    let out = env
        .cmd()
        .env("MH_OPENROUTER_BASE_URL", &server.base_url)
        .args([
            "-p",
            "hi",
            "--no-tools",
            "--no-session",
            "--no-config",
            "--model",
            "openrouter/test/m",
        ])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(0));
    assert_eq!(String::from_utf8_lossy(&out.stdout), "auth-ok");
    assert_eq!(
        server.recorded()[0]
            .headers
            .get("authorization")
            .map(String::as_str),
        Some("Bearer sk-stored-999")
    );

    // Logout removes credentials
    let out = env.cmd().args(["auth", "logout", "openrouter"]).output().unwrap();
    assert_eq!(out.status.code(), Some(0));

    let out = env.cmd().args(["auth", "status", "--json"]).output().unwrap();
    let statuses: Vec<Value> = serde_json::from_slice(&out.stdout).unwrap();
    let or = statuses.iter().find(|s| s["provider"] == "openrouter").unwrap();
    assert_eq!(or["signed_in"], false);
}

#[test]
fn oauth_providers_never_fall_back_to_ambient_api_keys() {
    let env = TestEnv::new();

    // Even with OPENAI_API_KEY and GITHUB_TOKEN set, codex/* and copilot/* must fail with exit 3
    let out = env
        .cmd()
        .env("OPENAI_API_KEY", "sk-ambient-openai")
        .args([
            "-p",
            "hi",
            "--no-tools",
            "--no-session",
            "--no-config",
            "--model",
            "codex/gpt-5.4-mini",
        ])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(3));

    let out = env
        .cmd()
        .env("GITHUB_TOKEN", "ghp-ambient-token")
        .args([
            "-p",
            "hi",
            "--no-tools",
            "--no-session",
            "--no-config",
            "--model",
            "copilot/gpt-4.1",
        ])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(3));
}

#[test]
fn models_json_discovers_openrouter_models() {
    let server = MockServer::start_queue(vec![MockResponse::json(
        200,
        &json!({
            "data": [
                {"id": "anthropic/claude-sonnet-4"},
                {"id": "openai/gpt-4.1-mini"}
            ]
        }),
    )]);

    let env = TestEnv::new();
    let out = env
        .cmd()
        .env("OPENROUTER_API_KEY", "sk-key")
        .env("MH_OPENROUTER_BASE_URL", &server.base_url)
        .args(["models", "--provider", "openrouter", "--json"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(0));
    let models: Vec<Value> = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(models.len(), 2);
    assert_eq!(models[0]["id"], "openrouter/anthropic/claude-sonnet-4");
    assert_eq!(models[1]["id"], "openrouter/openai/gpt-4.1-mini");
}
