mod common;

use common::{MockResponse, MockServer, TestEnv};

#[test]
fn config_defaults_and_flag_precedence_with_custom_keyless_provider() {
    let server = MockServer::start_queue(vec![
        MockResponse::sse(&[r#"{"choices":[{"delta":{"content":"from-default"},"finish_reason":"stop"}]}"#]),
        MockResponse::sse(&[r#"{"choices":[{"delta":{"content":"from-override"},"finish_reason":"stop"}]}"#]),
    ]);

    let env = TestEnv::new();
    let cfg_dir = env.xdg_config.join("micro-harness");
    std::fs::create_dir_all(&cfg_dir).unwrap();
    std::fs::write(
        cfg_dir.join("config.toml"),
        format!(
            r#"
default_model = "ollama/qwen2.5-coder"
default_reasoning = "low"
bash_timeout_secs = 45

[providers.ollama]
base_url = "{}"
wire = "openai-chat-completions"
"#,
            server.base_url
        ),
    )
    .unwrap();

    // 1. Uses config defaults (model + reasoning) and sends no Authorization header for keyless provider
    let out = env
        .cmd()
        .args(["-p", "hi", "--no-tools", "--no-session"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(0));
    assert_eq!(String::from_utf8_lossy(&out.stdout), "from-default");

    let req0 = &server.recorded()[0];
    assert!(req0.headers.get("authorization").is_none());
    let body0 = req0.json_body();
    assert_eq!(body0["model"], "qwen2.5-coder");
    assert_eq!(body0["reasoning_effort"], "low");

    // 2. CLI flags override config defaults
    let out = env
        .cmd()
        .args([
            "-p",
            "hi2",
            "--no-tools",
            "--no-session",
            "--model",
            "ollama/llama3.3",
            "--reasoning",
            "high",
        ])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(0));
    assert_eq!(String::from_utf8_lossy(&out.stdout), "from-override");

    let body1 = server.recorded()[1].json_body();
    assert_eq!(body1["model"], "llama3.3");
    assert_eq!(body1["reasoning_effort"], "high");
}

#[test]
fn custom_keyed_provider_uses_configured_env_var() {
    let server = MockServer::start_queue(vec![MockResponse::sse(&[
        r#"{"choices":[{"delta":{"content":"mistral-ok"},"finish_reason":"stop"}]}"#,
    ])]);

    let env = TestEnv::new();
    let cfg_dir = env.xdg_config.join("micro-harness");
    std::fs::create_dir_all(&cfg_dir).unwrap();
    std::fs::write(
        cfg_dir.join("config.toml"),
        format!(
            r#"
[providers.mistral]
base_url = "{}"
api_key_env = "MISTRAL_API_KEY"
"#,
            server.base_url
        ),
    )
    .unwrap();

    // Missing MISTRAL_API_KEY -> exit 3
    let out = env
        .cmd()
        .env_remove("MISTRAL_API_KEY")
        .args([
            "-p",
            "hi",
            "--no-tools",
            "--no-session",
            "--model",
            "mistral/mistral-small",
        ])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(3));

    // With MISTRAL_API_KEY -> exit 0 and Bearer header set
    let out = env
        .cmd()
        .env("MISTRAL_API_KEY", "sk-mistral-123")
        .args([
            "-p",
            "hi",
            "--no-tools",
            "--no-session",
            "--model",
            "mistral/mistral-small",
        ])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(0));
    assert_eq!(String::from_utf8_lossy(&out.stdout), "mistral-ok");
    assert_eq!(
        server.recorded()[0]
            .headers
            .get("authorization")
            .map(String::as_str),
        Some("Bearer sk-mistral-123")
    );
}

#[test]
fn no_config_ignores_config_toml_and_malformed_config_exits_2() {
    let env = TestEnv::new();
    let cfg_dir = env.xdg_config.join("micro-harness");
    std::fs::create_dir_all(&cfg_dir).unwrap();
    std::fs::write(cfg_dir.join("config.toml"), "this is = [not valid toml").unwrap();

    // Without --no-config -> malformed config exits 2 with single-line error
    let out = env
        .cmd()
        .args(["-p", "hi", "--model", "openrouter/test/m"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(2));
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(stderr.lines().count(), 1);
    assert!(stderr.starts_with("error: invalid config.toml"));

    // With --no-config -> malformed config is ignored, and missing --model exits 2
    let out = env
        .cmd()
        .args(["-p", "hi", "--no-config"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(2));
    assert!(
        String::from_utf8_lossy(&out.stderr)
            .contains("--model is required when --no-config is set")
    );
}
