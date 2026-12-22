mod common;

use common::{MockResponse, MockServer, TestEnv};
use serde_json::{Value, json};
use std::io::{BufRead, BufReader, Write};
use std::process::Stdio;

fn anthropic_sse(events: &[(&str, &str)]) -> MockResponse {
    let mut body = String::new();
    for (ev, data) in events {
        body.push_str(&format!("event: {ev}\ndata: {data}\n\n"));
    }
    MockResponse {
        status: 200,
        content_type: "text/event-stream".to_string(),
        body,
        delay_ms: 0,
    }
}

#[test]
fn custom_provider_headers_and_reasoning_dialect() {
    let server = MockServer::start_queue(vec![MockResponse::sse(&[
        r#"{"choices":[{"delta":{"content":"dialect-ok"},"finish_reason":"stop"}]}"#,
    ])]);

    let env = TestEnv::new();
    let cfg_dir = env.xdg_config.join("mu-harness");
    std::fs::create_dir_all(&cfg_dir).unwrap();
    std::fs::write(
        cfg_dir.join("config.toml"),
        format!(
            r#"
[providers.gw]
base_url = "{}"
wire = "openai-chat-completions"
reasoning_dialect = "reasoning-object"

[providers.gw.headers]
X-Custom-Client = "mu-test"
User-Agent = "mu-harness-test/1.0"
"#,
            server.base_url
        ),
    )
    .unwrap();

    let out = env
        .cmd()
        .args([
            "-p",
            "hi",
            "--no-tools",
            "--no-session",
            "--model",
            "gw/some-model",
            "--reasoning",
            "medium",
        ])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(0));
    assert_eq!(String::from_utf8_lossy(&out.stdout), "dialect-ok");

    let req = &server.recorded()[0];
    assert_eq!(
        req.headers.get("x-custom-client").map(String::as_str),
        Some("mu-test")
    );
    assert_eq!(
        req.headers.get("user-agent").map(String::as_str),
        Some("mu-harness-test/1.0")
    );
    let body = req.json_body();
    assert_eq!(body["reasoning"]["effort"], "medium");
    assert!(body.get("reasoning_effort").is_none());
}

#[test]
fn anthropic_messages_adapter_streams_text_thinking_and_tools() {
    let server = MockServer::start_queue(vec![
        anthropic_sse(&[
            (
                "message_start",
                r#"{"type":"message_start","message":{"usage":{"input_tokens":100,"cache_read_input_tokens":40,"output_tokens":0}}}"#,
            ),
            (
                "content_block_start",
                r#"{"type":"content_block_start","index":0,"content_block":{"type":"thinking","thinking":""}}"#,
            ),
            (
                "content_block_delta",
                r#"{"type":"content_block_delta","index":0,"delta":{"type":"thinking_delta","thinking":"plan"}}"#,
            ),
            (
                "content_block_start",
                r#"{"type":"content_block_start","index":1,"content_block":{"type":"tool_use","id":"toolu_1","name":"bash","input":{}}}"#,
            ),
            (
                "content_block_delta",
                r#"{"type":"content_block_delta","index":1,"delta":{"type":"input_json_delta","partial_json":"{\"command\":\"echo hi-anth\"}"}}"#,
            ),
            (
                "message_delta",
                r#"{"type":"message_delta","delta":{"stop_reason":"tool_use"},"usage":{"output_tokens":20}}"#,
            ),
        ]),
        anthropic_sse(&[
            (
                "message_start",
                r#"{"type":"message_start","message":{"usage":{"input_tokens":120,"output_tokens":0}}}"#,
            ),
            (
                "content_block_delta",
                r#"{"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"done-anth"}}"#,
            ),
            (
                "message_delta",
                r#"{"type":"message_delta","delta":{"stop_reason":"end_turn"},"usage":{"output_tokens":5}}"#,
            ),
        ]),
    ]);

    let env = TestEnv::new();
    let cfg_dir = env.xdg_config.join("mu-harness");
    std::fs::create_dir_all(&cfg_dir).unwrap();
    std::fs::write(
        cfg_dir.join("config.toml"),
        format!(
            r#"
[providers.plan]
base_url = "{}"
wire = "anthropic-messages"
api_key_env = "PLAN_KEY"
"#,
            server.base_url
        ),
    )
    .unwrap();

    let out = env
        .cmd()
        .env("PLAN_KEY", "sk-plan-abc")
        .args([
            "-p",
            "run echo",
            "--no-session",
            "--model",
            "plan/claude-like-1",
            "--reasoning",
            "low",
            "--temperature",
            "0.5",
        ])
        .output()
        .unwrap();
    assert_eq!(
        out.status.code(),
        Some(0),
        "stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(String::from_utf8_lossy(&out.stdout), "done-anth");

    let reqs = server.recorded();
    assert_eq!(reqs.len(), 2);
    assert_eq!(reqs[0].path, "/v1/messages");
    assert_eq!(
        reqs[0].headers.get("authorization").map(String::as_str),
        Some("Bearer sk-plan-abc")
    );
    assert_eq!(
        reqs[0].headers.get("anthropic-version").map(String::as_str),
        Some("2023-06-01")
    );

    let b0 = reqs[0].json_body();
    assert_eq!(b0["thinking"]["type"], "enabled");
    assert_eq!(b0["thinking"]["budget_tokens"], 2048);
    // Temperature must be omitted when thinking is enabled.
    assert!(b0.get("temperature").is_none());

    let b1 = reqs[1].json_body();
    let last_msg = b1["messages"].as_array().unwrap().last().unwrap();
    assert_eq!(last_msg["role"], "user");
    assert_eq!(last_msg["content"][0]["type"], "tool_result");
    assert_eq!(last_msg["content"][0]["tool_use_id"], "toolu_1");
    assert!(
        last_msg["content"][0]["content"]
            .as_str()
            .unwrap()
            .contains("hi-anth")
    );
}

#[test]
fn builtin_coding_plan_providers_route_and_appear_in_status() {
    let zai_server = MockServer::start_queue(vec![MockResponse::sse(&[
        r#"{"choices":[{"delta":{"content":"zai-ok"},"finish_reason":"stop"}]}"#,
    ])]);
    let minimax_server = MockServer::start_queue(vec![anthropic_sse(&[(
        "content_block_delta",
        r#"{"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"mm-ok"}}"#,
    )])]);
    let kimi_server = MockServer::start_queue(vec![anthropic_sse(&[(
        "content_block_delta",
        r#"{"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"kimi-ok"}}"#,
    )])]);

    let env = TestEnv::new();

    // Auth status includes all three built-in coding-plan providers
    let out = env
        .cmd()
        .env("ZAI_API_KEY", "z-key")
        .args(["auth", "status", "--json"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(0));
    let statuses: Vec<Value> = serde_json::from_slice(&out.stdout).unwrap();
    let zai = statuses.iter().find(|s| s["provider"] == "zai").unwrap();
    assert_eq!(zai["signed_in"], true);
    assert_eq!(zai["auth_type"], "env_api_key");
    assert!(statuses.iter().any(|s| s["provider"] == "minimax"));
    assert!(statuses.iter().any(|s| s["provider"] == "kimi"));

    let out = env
        .cmd()
        .env("ZAI_API_KEY", "z-key")
        .env("MU_ZAI_BASE_URL", &zai_server.base_url)
        .args(["--pipe", "-p", "hi", "--model", "zai/glm-5"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(0));
    assert_eq!(String::from_utf8_lossy(&out.stdout), "zai-ok");

    let out = env
        .cmd()
        .env("MINIMAX_API_KEY", "mm-key")
        .env("MU_MINIMAX_BASE_URL", &minimax_server.base_url)
        .args(["--pipe", "-p", "hi", "--model", "minimax/MiniMax-M4"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(0));
    assert_eq!(String::from_utf8_lossy(&out.stdout), "mm-ok");
    assert_eq!(minimax_server.recorded()[0].path, "/v1/messages");

    let out = env
        .cmd()
        .env("KIMI_API_KEY", "km-key")
        .env("MU_KIMI_BASE_URL", &kimi_server.base_url)
        .args(["--pipe", "-p", "hi", "--model", "kimi/kimi-for-coding"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(0));
    assert_eq!(String::from_utf8_lossy(&out.stdout), "kimi-ok");
    assert_eq!(kimi_server.recorded()[0].path, "/v1/messages");
}

#[test]
fn opencode_go_status_routing_session_header_and_discovery() {
    let server = MockServer::start_queue(vec![
        // 1. deepseek-v4.1-flash -> /openai/v1/chat/completions
        MockResponse::sse(&[
            r#"{"choices":[{"delta":{"content":"chat-ok"},"finish_reason":"stop"}]}"#,
        ]),
        // 2. minimax-m3.1-flash -> /openai/v1/chat/completions (not anthropic!)
        MockResponse::sse(&[
            r#"{"choices":[{"delta":{"content":"mm31-ok"},"finish_reason":"stop"}]}"#,
        ]),
        // 3. minimax-m4 -> /anthropic/v1/messages
        MockResponse::sse(&[
            r#"{"type":"content_block_start","index":0,"content_block":{"type":"text","text":""}}"#,
            r#"{"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"anth-ok"}}"#,
            r#"{"type":"message_delta","delta":{"stop_reason":"end_turn"},"usage":{"output_tokens":2}}"#,
            r#"{"type":"message_stop"}"#,
        ]),
        // 4. gpt-5.6-luna -> /openai/v1/responses
        MockResponse::sse(&[
            r#"{"type":"response.output_text.delta","delta":"resp-ok"}"#,
            r#"{"type":"response.completed","response":{"status":"completed","usage":{"input_tokens":1,"output_tokens":1}}}"#,
        ]),
        // 5. models discovery -> /v1/models
        MockResponse::json(
            200,
            &json!({
                "data": [
                    {"id": "deepseek-v4.1-flash"},
                    {"id": "gpt-5.6-luna"}
                ]
            }),
        ),
        // 6. models discovery error -> static fallback
        MockResponse::json(500, &json!({"error": "boom"})),
    ]);

    let env = TestEnv::new();

    // Status: initially signed out
    let out = env
        .cmd()
        .args(["auth", "status", "--json"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(0));
    let statuses: Vec<Value> = serde_json::from_slice(&out.stdout).unwrap();
    let oc = statuses
        .iter()
        .find(|s| s["provider"] == "opencode-go")
        .unwrap();
    assert_eq!(oc["signed_in"], false);
    assert_eq!(oc["auth_type"], "api_key");

    // Status: env_api_key when OPENCODE_API_KEY is set
    let out = env
        .cmd()
        .env("OPENCODE_API_KEY", "oc_env_key")
        .args(["auth", "status", "--json"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(0));
    let statuses: Vec<Value> = serde_json::from_slice(&out.stdout).unwrap();
    let oc = statuses
        .iter()
        .find(|s| s["provider"] == "opencode-go")
        .unwrap();
    assert_eq!(oc["signed_in"], true);
    assert_eq!(oc["auth_type"], "env_api_key");

    // Pipe call generates a ses_* x-opencode-session header
    let out = env
        .cmd()
        .env("OPENCODE_API_KEY", "oc_env_key")
        .env("MU_OPENCODE_GO_BASE_URL", &server.base_url)
        .args([
            "--pipe",
            "-p",
            "hi",
            "--model",
            "opencode-go/deepseek-v4.1-flash",
        ])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(0));
    assert_eq!(String::from_utf8_lossy(&out.stdout), "chat-ok");

    // Explicit --session propagates verbatim in x-opencode-session
    let out = env
        .cmd()
        .env("OPENCODE_API_KEY", "oc_env_key")
        .env("MU_OPENCODE_GO_BASE_URL", &server.base_url)
        .args([
            "--no-tools",
            "--no-config",
            "--session",
            "my-sess-42",
            "-p",
            "hi",
            "--model",
            "opencode-go/minimax-m3.1-flash",
        ])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(0));
    assert_eq!(String::from_utf8_lossy(&out.stdout), "mm31-ok");

    // Stored auth.json key takes precedence over OPENCODE_API_KEY
    let out = env
        .cmd()
        .args(["auth", "login", "opencode-go", "--api-key", "oc_stored_key"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(0));

    let out = env
        .cmd()
        .env("OPENCODE_API_KEY", "oc_env_key")
        .env("MU_OPENCODE_GO_BASE_URL", &server.base_url)
        .args(["--pipe", "-p", "hi", "--model", "opencode-go/minimax-m4"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(0));
    assert_eq!(String::from_utf8_lossy(&out.stdout), "anth-ok");

    let out = env
        .cmd()
        .env("OPENCODE_API_KEY", "oc_env_key")
        .env("MU_OPENCODE_GO_BASE_URL", &server.base_url)
        .args(["--pipe", "-p", "hi", "--model", "opencode-go/gpt-5.6-luna"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(0));
    assert_eq!(String::from_utf8_lossy(&out.stdout), "resp-ok");

    // Live model discovery hits /v1/models
    let out = env
        .cmd()
        .env("MU_OPENCODE_GO_BASE_URL", &server.base_url)
        .args(["models", "--provider", "opencode-go", "--json"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(0));
    let models: Vec<Value> = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(models.len(), 2);
    assert_eq!(models[0]["id"], "opencode-go/deepseek-v4.1-flash");
    assert_eq!(models[1]["id"], "opencode-go/gpt-5.6-luna");

    // Failed discovery with --refresh falls back to static catalog
    let out = env
        .cmd()
        .env("MU_OPENCODE_GO_BASE_URL", &server.base_url)
        .args(["models", "--provider", "opencode-go", "--refresh", "--json"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(0));
    let fallback: Vec<Value> = serde_json::from_slice(&out.stdout).unwrap();
    assert!(fallback.len() >= 20);
    assert!(
        fallback
            .iter()
            .any(|m| m["id"] == "opencode-go/deepseek-v4.1-flash")
    );

    // print-token returns stored key
    let out = env
        .cmd()
        .args(["auth", "print-token", "opencode-go"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(0));
    assert_eq!(String::from_utf8_lossy(&out.stdout).trim(), "oc_stored_key");

    // Verify all recorded requests (paths, auth headers, session headers)
    let reqs = server.recorded();
    assert_eq!(reqs.len(), 6);

    assert_eq!(reqs[0].path, "/openai/v1/chat/completions");
    assert_eq!(
        reqs[0].headers.get("authorization").map(String::as_str),
        Some("Bearer oc_env_key")
    );
    assert!(
        reqs[0]
            .headers
            .get("x-opencode-session")
            .is_some_and(|v| v.starts_with("ses_") && v.len() > 8)
    );

    assert_eq!(reqs[1].path, "/openai/v1/chat/completions");
    assert_eq!(
        reqs[1].headers.get("x-opencode-session").map(String::as_str),
        Some("my-sess-42")
    );

    assert_eq!(reqs[2].path, "/anthropic/v1/messages");
    assert_eq!(
        reqs[2].headers.get("authorization").map(String::as_str),
        Some("Bearer oc_stored_key")
    );
    assert!(
        reqs[2]
            .headers
            .get("x-opencode-session")
            .is_some_and(|v| v.starts_with("ses_"))
    );

    assert_eq!(reqs[3].path, "/openai/v1/responses");
    assert_eq!(
        reqs[3].headers.get("authorization").map(String::as_str),
        Some("Bearer oc_stored_key")
    );
    assert!(
        reqs[3]
            .headers
            .get("x-opencode-session")
            .is_some_and(|v| v.starts_with("ses_"))
    );

    assert_eq!(reqs[4].path, "/v1/models");
    assert_eq!(
        reqs[4].headers.get("authorization").map(String::as_str),
        Some("Bearer oc_stored_key")
    );
    assert_eq!(reqs[5].path, "/v1/models");
}

#[test]
fn pipe_image_flag_attaches_multiple_images_and_rejects_invalid() {
    let server = MockServer::start_queue(vec![MockResponse::sse(&[
        r#"{"choices":[{"delta":{"content":"saw-2"},"finish_reason":"stop"}]}"#,
    ])]);

    let env = TestEnv::new();
    let img1 = env.cwd.join("a.png");
    let img2 = env.cwd.join("b.png");
    let png_bytes = b"\x89PNG\r\n\x1a\n\x00\x00\x00\rIHDR";
    std::fs::write(&img1, png_bytes).unwrap();
    std::fs::write(&img2, png_bytes).unwrap();

    let out = env
        .cmd()
        .env("OPENROUTER_API_KEY", "sk-test")
        .env("MU_OPENROUTER_BASE_URL", &server.base_url)
        .args([
            "--pipe",
            "-p",
            "compare",
            "--model",
            "openrouter/test/vision",
            "--image",
            "a.png",
            "--image",
            "b.png",
        ])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(0));
    assert_eq!(String::from_utf8_lossy(&out.stdout), "saw-2");

    let body = server.recorded()[0].json_body();
    let parts = body["messages"][0]["content"].as_array().unwrap();
    assert_eq!(parts.len(), 3);
    assert_eq!(parts[0]["type"], "text");
    assert_eq!(parts[1]["type"], "image_url");
    assert_eq!(parts[2]["type"], "image_url");
    assert!(
        parts[1]["image_url"]["url"]
            .as_str()
            .unwrap()
            .starts_with("data:image/png;base64,")
    );

    // Rejects invalid image file with exit 2
    let bad = env.cwd.join("bad.png");
    std::fs::write(&bad, b"not an image").unwrap();
    let out = env
        .cmd()
        .env("OPENROUTER_API_KEY", "sk-test")
        .env("MU_OPENROUTER_BASE_URL", &server.base_url)
        .args([
            "--pipe",
            "-p",
            "check",
            "--model",
            "openrouter/test/vision",
            "--image",
            "bad.png",
        ])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(2));
}

#[test]
fn max_tokens_and_temperature_flags_and_validation() {
    let server = MockServer::start_queue(vec![
        MockResponse::sse(&[r#"{"choices":[{"delta":{"content":"ok1"},"finish_reason":"stop"}]}"#]),
        MockResponse::sse(&[r#"{"choices":[{"delta":{"content":"ok2"},"finish_reason":"stop"}]}"#]),
    ]);

    let env = TestEnv::new();

    // Omitted when unset
    let out = env
        .cmd()
        .env("OPENROUTER_API_KEY", "sk-test")
        .env("MU_OPENROUTER_BASE_URL", &server.base_url)
        .args(["--pipe", "-p", "hi", "--model", "openrouter/test/m"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(0));
    let b0 = server.recorded()[0].json_body();
    assert!(b0.get("max_tokens").is_none());
    assert!(b0.get("temperature").is_none());

    // Sent when set
    let out = env
        .cmd()
        .env("OPENROUTER_API_KEY", "sk-test")
        .env("MU_OPENROUTER_BASE_URL", &server.base_url)
        .args([
            "--pipe",
            "-p",
            "hi",
            "--model",
            "openrouter/test/m",
            "--max-tokens",
            "256",
            "--temperature",
            "0.2",
        ])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(0));
    let b1 = server.recorded()[1].json_body();
    assert_eq!(b1["max_tokens"], 256);
    assert_eq!(b1["temperature"], 0.2);

    // Invalid values exit 2
    let out = env
        .cmd()
        .args([
            "--pipe",
            "-p",
            "hi",
            "--model",
            "openrouter/test/m",
            "--max-tokens",
            "0",
        ])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(2));

    let out = env
        .cmd()
        .args([
            "--pipe",
            "-p",
            "hi",
            "--model",
            "openrouter/test/m",
            "--temperature",
            "2.5",
        ])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(2));
}

#[test]
fn models_cache_reuses_results_and_respects_refresh_and_no_config() {
    let server = MockServer::start_queue(vec![
        MockResponse::json(200, &json!({ "data": [{ "id": "m1" }] })),
        MockResponse::json(200, &json!({ "data": [{ "id": "m2" }] })),
        MockResponse::json(200, &json!({ "data": [{ "id": "m3" }] })),
    ]);

    let env = TestEnv::new();

    // First call hits server and writes cache
    let out = env
        .cmd()
        .env("OPENROUTER_API_KEY", "sk-key")
        .env("MU_OPENROUTER_BASE_URL", &server.base_url)
        .args(["models", "--provider", "openrouter", "--json"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(0));
    assert_eq!(server.recorded().len(), 1);
    let m1: Vec<Value> = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(m1[0]["id"], "openrouter/m1");

    // Second call uses cache (no extra HTTP request)
    let out = env
        .cmd()
        .env("OPENROUTER_API_KEY", "sk-key")
        .env("MU_OPENROUTER_BASE_URL", &server.base_url)
        .args(["models", "--provider", "openrouter", "--json"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(0));
    assert_eq!(server.recorded().len(), 1);
    let m1_cached: Vec<Value> = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(m1_cached[0]["id"], "openrouter/m1");

    // --refresh bypasses cache and updates it
    let out = env
        .cmd()
        .env("OPENROUTER_API_KEY", "sk-key")
        .env("MU_OPENROUTER_BASE_URL", &server.base_url)
        .args(["models", "--provider", "openrouter", "--json", "--refresh"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(0));
    assert_eq!(server.recorded().len(), 2);
    let m2: Vec<Value> = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(m2[0]["id"], "openrouter/m2");

    // --no-config bypasses cache
    let out = env
        .cmd()
        .env("OPENROUTER_API_KEY", "sk-key")
        .env("MU_OPENROUTER_BASE_URL", &server.base_url)
        .args(["--no-config", "models", "--provider", "openrouter", "--json"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(0));
    assert_eq!(server.recorded().len(), 3);
    let m3: Vec<Value> = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(m3[0]["id"], "openrouter/m3");
}

#[test]
fn acp_initialize_prompt_tool_update_and_cancel() {
    let chat_turn = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let chat_turn_ref = std::sync::Arc::clone(&chat_turn);
    let server = MockServer::start_fn(move |req| {
        if req.path.ends_with("/models") {
            return MockResponse::json(200, &json!({ "data": [{ "id": "test/acp" }] }));
        }
        let n = chat_turn_ref.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        match n {
            0 => MockResponse::sse(&[
                r#"{"choices":[{"delta":{"tool_calls":[{"index":0,"id":"c1","type":"function","function":{"name":"bash","arguments":"{\"command\":\"echo acp-hi\"}"}}]}}]}"#,
                r#"{"choices":[{"delta":{},"finish_reason":"tool_calls"}]}"#,
            ]),
            1 => MockResponse::sse(&[
                r#"{"choices":[{"delta":{"content":"acp-done"},"finish_reason":"stop"}]}"#,
            ]),
            _ => MockResponse::sse(&[
                r#"{"choices":[{"delta":{"content":"never"},"finish_reason":"stop"}]}"#,
            ])
            .with_delay_ms(5000),
        }
    });

    let env = TestEnv::new();
    let mut child = env
        .cmd()
        .env("OPENROUTER_API_KEY", "sk-test")
        .env("MU_OPENROUTER_BASE_URL", &server.base_url)
        .args([
            "acp",
            "--no-config",
            "--no-session",
            "--model",
            "openrouter/test/acp",
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();

    let mut stdin = child.stdin.take().unwrap();
    let mut stdout = BufReader::new(child.stdout.take().unwrap());

    let mut send = |val: Value| {
        writeln!(stdin, "{val}").unwrap();
        stdin.flush().unwrap();
    };
    let mut recv = || -> Value {
        let mut line = String::new();
        let n = stdout.read_line(&mut line).unwrap();
        assert!(n > 0, "unexpected EOF from mu acp");
        serde_json::from_str(&line).unwrap()
    };

    // 1. initialize
    send(json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":1}}));
    let init = recv();
    assert_eq!(init["id"], 1);
    assert_eq!(init["result"]["agentInfo"]["name"], "mu");

    // 2. unknown method -> -32601
    send(json!({"jsonrpc":"2.0","id":2,"method":"bogus/method","params":{}}));
    let err = recv();
    assert_eq!(err["id"], 2);
    assert_eq!(err["error"]["code"], -32601);

    // 3. session/new
    send(json!({"jsonrpc":"2.0","id":3,"method":"session/new","params":{"cwd": env.cwd.to_str().unwrap()}}));
    let created = recv();
    assert_eq!(created["id"], 3);
    let sid = created["result"]["sessionId"].as_str().unwrap().to_string();

    // 4. session/set_config_option (reasoning)
    send(json!({"jsonrpc":"2.0","id":4,"method":"session/set_config_option","params":{"sessionId": sid, "configId":"reasoning","value":"low"}}));
    let cfg_resp = recv();
    assert_eq!(cfg_resp["id"], 4);
    assert_eq!(
        cfg_resp["result"]["configOptions"][0]["currentValue"],
        "low"
    );

    // 5. session/prompt with tool call + text
    send(json!({
        "jsonrpc":"2.0",
        "id":5,
        "method":"session/prompt",
        "params":{
            "sessionId": sid,
            "prompt":[{"type":"text","text":"say acp-hi"}]
        }
    }));

    let mut saw_tool_call = false;
    let mut saw_tool_update = false;
    let mut saw_text = String::new();
    let mut seen_updates = Vec::new();
    let prompt_resp = loop {
        let m = recv();
        if m.get("id") == Some(&json!(5)) {
            break m;
        }
        let upd = &m["params"]["update"];
        seen_updates.push(upd.clone());
        match upd["sessionUpdate"].as_str() {
            Some("tool_call") => saw_tool_call = true,
            Some("tool_call_update") => saw_tool_update = true,
            Some("agent_message_chunk") => {
                if let Some(t) = upd["content"]["text"].as_str() {
                    saw_text.push_str(t);
                }
            }
            _ => {}
        }
    };
    assert_eq!(prompt_resp["result"]["stopReason"], "end_turn");
    assert!(saw_tool_call, "seen_updates: {seen_updates:?}");
    assert!(saw_tool_update, "seen_updates: {seen_updates:?}");
    assert_eq!(saw_text, "acp-done");

    // 6. session/cancel interrupts delayed turn cleanly
    send(json!({
        "jsonrpc":"2.0",
        "id":6,
        "method":"session/prompt",
        "params":{
            "sessionId": sid,
            "prompt":[{"type":"text","text":"hang"}]
        }
    }));
    std::thread::sleep(std::time::Duration::from_millis(100));
    send(json!({
        "jsonrpc":"2.0",
        "method":"session/cancel",
        "params":{"sessionId": sid}
    }));
    let cancel_resp = loop {
        let m = recv();
        if m.get("id") == Some(&json!(6)) {
            break m;
        }
    };
    assert_eq!(cancel_resp["result"]["stopReason"], "cancelled");

    drop(stdin);
    let status = child.wait().unwrap();
    assert!(status.success());
}
