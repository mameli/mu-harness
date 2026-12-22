mod common;

use common::{MockResponse, MockServer, TestEnv};
use serde_json::{Value, json};
use std::io::Write;
use std::process::Stdio;

#[test]
fn one_shot_hermetic_streams_text_and_sends_no_tools() {
    let server = MockServer::start_queue(vec![MockResponse::sse(&[
        r#"{"choices":[{"delta":{"reasoning_content":"thinking..."}}]}"#,
        r#"{"choices":[{"delta":{"content":"Hello "}}]}"#,
        r#"{"choices":[{"delta":{"content":"world!"},"finish_reason":"stop"}],"usage":{"prompt_tokens":12,"completion_tokens":4}}"#,
    ])]);

    let env = TestEnv::new();
    let output = env
        .cmd()
        .env("OPENROUTER_API_KEY", "sk-test-key")
        .env("MU_OPENROUTER_BASE_URL", &server.base_url)
        .args([
            "-p",
            "Say hi",
            "--no-tools",
            "--no-session",
            "--no-config",
            "--model",
            "openrouter/openai/gpt-4.1-mini",
            "--reasoning",
            "off",
            "--system-prompt",
            "You are concise.",
        ])
        .output()
        .unwrap();

    assert_eq!(output.status.code(), Some(0));
    assert_eq!(String::from_utf8_lossy(&output.stdout), "Hello world!");
    assert_eq!(String::from_utf8_lossy(&output.stderr), "");

    let reqs = server.recorded();
    assert_eq!(reqs.len(), 1);
    assert_eq!(reqs[0].path, "/chat/completions");
    assert_eq!(
        reqs[0].headers.get("authorization").map(String::as_str),
        Some("Bearer sk-test-key")
    );
    let body = reqs[0].json_body();
    assert_eq!(body["model"], "openai/gpt-4.1-mini");
    assert_eq!(body["stream"], true);
    assert!(body.get("tools").is_none());
    assert_eq!(body["reasoning"]["effort"], "none");
    assert_eq!(body["messages"][0]["role"], "system");
    assert_eq!(body["messages"][0]["content"], "You are concise.");
    assert_eq!(body["messages"][1]["role"], "user");
    assert_eq!(body["messages"][1]["content"], "Say hi");
}

#[test]
fn stdin_and_prompt_are_combined_and_system_prompt_file_is_loaded() {
    let server = MockServer::start_queue(vec![MockResponse::sse(&[
        r#"{"choices":[{"delta":{"content":"OK"},"finish_reason":"stop"}]}"#,
    ])]);

    let env = TestEnv::new();
    let sys_path = env.cwd.join("sys.txt");
    std::fs::write(&sys_path, "Custom file system prompt").unwrap();

    let mut child = env
        .cmd()
        .env("OPENROUTER_API_KEY", "sk-test-key")
        .env("MU_OPENROUTER_BASE_URL", &server.base_url)
        .args([
            "-p",
            "Clean this:",
            "--no-tools",
            "--no-session",
            "--no-config",
            "--model",
            "openrouter/test/model",
            "--system-prompt",
            &format!("@{}", sys_path.display()),
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();

    child
        .stdin
        .as_mut()
        .unwrap()
        .write_all(b"raw transcript text")
        .unwrap();
    let output = child.wait_with_output().unwrap();

    assert_eq!(output.status.code(), Some(0));
    assert_eq!(String::from_utf8_lossy(&output.stdout), "OK");

    let body = server.recorded()[0].json_body();
    assert_eq!(body["messages"][0]["content"], "Custom file system prompt");
    assert_eq!(
        body["messages"][1]["content"],
        "Clean this:\n\nraw transcript text"
    );
}

#[test]
fn jsonl_mode_emits_typed_events() {
    let server = MockServer::start_queue(vec![MockResponse::sse(&[
        r#"{"choices":[{"delta":{"reasoning_content":"plan"}}]}"#,
        r#"{"choices":[{"delta":{"content":"answer"},"finish_reason":"stop"}],"usage":{"prompt_tokens":10,"completion_tokens":5}}"#,
    ])]);

    let env = TestEnv::new();
    let output = env
        .cmd()
        .env("OPENROUTER_API_KEY", "sk-test-key")
        .env("MU_OPENROUTER_BASE_URL", &server.base_url)
        .args([
            "-p",
            "hi",
            "--no-tools",
            "--no-session",
            "--no-config",
            "--model",
            "openrouter/test/model",
            "--jsonl",
        ])
        .output()
        .unwrap();

    assert_eq!(output.status.code(), Some(0));
    let lines: Vec<Value> = String::from_utf8_lossy(&output.stdout)
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    assert_eq!(lines[0]["type"], "reasoning_delta");
    assert_eq!(lines[1]["type"], "text_delta");
    assert_eq!(lines[1]["text"], "answer");
    assert_eq!(lines[2]["type"], "meter");
    assert_eq!(lines[2]["input_tokens"], 10);
    assert_eq!(lines[3]["type"], "done");
    assert_eq!(lines[3]["finish_reason"], "stop");
    assert_eq!(lines[3]["model"], "openrouter/test/model");
    assert!(lines[3].get("upstream_model").is_none());
}

#[test]
fn exit_codes_and_single_line_errors() {
    let env = TestEnv::new();

    // Missing --model under --no-config -> exit 2
    let out = env
        .cmd()
        .args(["-p", "hi", "--no-config"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(2));
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(stderr.lines().count(), 1);
    assert!(stderr.starts_with("error: "));

    // Missing API key -> exit 3
    let out = env
        .cmd()
        .args(["-p", "hi", "--no-config", "--model", "openrouter/test/m"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(3));
    assert!(String::from_utf8_lossy(&out.stderr).starts_with("error: "));

    // 401 from provider -> exit 3
    let server_401 = MockServer::start_queue(vec![MockResponse::json(
        401,
        &json!({"error": {"message": "invalid api key"}}),
    )]);
    let out = env
        .cmd()
        .env("OPENROUTER_API_KEY", "bad")
        .env("MU_OPENROUTER_BASE_URL", &server_401.base_url)
        .args(["-p", "hi", "--no-config", "--model", "openrouter/test/m"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(3));
    assert_eq!(
        String::from_utf8_lossy(&out.stderr).trim(),
        "error: invalid api key"
    );

    // 500 from provider -> exit 1 (with --retries 0)
    let server_500 = MockServer::start_queue(vec![MockResponse::json(
        500,
        &json!({"error": {"message": "upstream overloaded"}}),
    )]);
    let out = env
        .cmd()
        .env("OPENROUTER_API_KEY", "ok")
        .env("MU_OPENROUTER_BASE_URL", &server_500.base_url)
        .args([
            "-p",
            "hi",
            "--no-config",
            "--retries",
            "0",
            "--model",
            "openrouter/test/m",
        ])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(1));
    assert_eq!(
        String::from_utf8_lossy(&out.stderr).trim(),
        "error: upstream overloaded"
    );

    // Invalid --max-turns 0 / --timeout 0 -> exit 2
    let out = env
        .cmd()
        .env("OPENROUTER_API_KEY", "ok")
        .args([
            "-p",
            "hi",
            "--pipe",
            "--model",
            "openrouter/test/m",
            "--max-turns",
            "0",
        ])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(2));

    let out = env
        .cmd()
        .env("OPENROUTER_API_KEY", "ok")
        .args([
            "-p",
            "hi",
            "--pipe",
            "--model",
            "openrouter/test/m",
            "--timeout",
            "0",
        ])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(2));
}

#[test]
fn no_tools_does_not_expand_at_file_references() {
    let server = MockServer::start_queue(vec![MockResponse::sse(&[
        r#"{"choices":[{"delta":{"content":"OK"},"finish_reason":"stop"}]}"#,
    ])]);

    let env = TestEnv::new();
    let secret_path = env.cwd.join("secret.txt");
    std::fs::write(&secret_path, "TOP_SECRET_CONTENT").unwrap();
    let prompt_text = format!("Transcript mentioned @secret.txt and @{}", secret_path.display());

    let mut child = env
        .cmd()
        .env("OPENROUTER_API_KEY", "sk-test-key")
        .env("MU_OPENROUTER_BASE_URL", &server.base_url)
        .args([
            "--no-tools",
            "--no-session",
            "--no-config",
            "--model",
            "openrouter/test/model",
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();

    child
        .stdin
        .as_mut()
        .unwrap()
        .write_all(prompt_text.as_bytes())
        .unwrap();
    let output = child.wait_with_output().unwrap();

    assert_eq!(output.status.code(), Some(0));
    assert_eq!(String::from_utf8_lossy(&output.stdout), "OK");

    let body = server.recorded()[0].json_body();
    let last_msg = body["messages"].as_array().unwrap().last().unwrap();
    let sent = last_msg["content"].as_str().unwrap();
    assert_eq!(sent, prompt_text);
    assert!(!sent.contains("TOP_SECRET_CONTENT"));
}

#[test]
fn pipe_flag_is_hermetic_and_requires_model() {
    let env = TestEnv::new();
    std::fs::write(env.cwd.join("AGENTS.md"), "SHOULD_NOT_BE_LOADED").unwrap();
    let cfg_dir = env.xdg_config.join("mu-harness");
    std::fs::create_dir_all(&cfg_dir).unwrap();
    std::fs::write(
        cfg_dir.join("config.toml"),
        "default_model = \"openrouter/should/ignore\"\n",
    )
    .unwrap();

    // --pipe implies --no-config, so missing --model exits 2
    let out = env.cmd().args(["--pipe", "-p", "hi"]).output().unwrap();
    assert_eq!(out.status.code(), Some(2));

    let server = MockServer::start_queue(vec![MockResponse::sse(&[
        r#"{"choices":[{"delta":{"content":"clean"},"finish_reason":"stop"}]}"#,
    ])]);

    let out = env
        .cmd()
        .env("OPENROUTER_API_KEY", "sk-test")
        .env("MU_OPENROUTER_BASE_URL", &server.base_url)
        .args(["--pipe", "-p", "hi", "-m", "openrouter/test/model"])
        .output()
        .unwrap();

    assert_eq!(out.status.code(), Some(0));
    assert_eq!(String::from_utf8_lossy(&out.stdout), "clean");

    // No tools, no AGENTS.md, no session written
    let body = server.recorded()[0].json_body();
    assert!(body.get("tools").is_none());
    assert!(!body.to_string().contains("SHOULD_NOT_BE_LOADED"));
    assert!(!env.xdg_data.join("mu-harness/sessions").exists());
}

#[test]
fn retries_transient_errors_and_respects_retries_zero() {
    let server = MockServer::start_queue(vec![
        MockResponse::json(429, &json!({"error": {"message": "rate limited"}})),
        MockResponse::json(503, &json!({"error": {"message": "temporarily unavailable"}})),
        MockResponse::sse(&[
            r#"{"choices":[{"delta":{"content":"recovered"},"finish_reason":"stop"}]}"#,
        ]),
    ]);

    let env = TestEnv::new();
    let out = env
        .cmd()
        .env("OPENROUTER_API_KEY", "sk-test")
        .env("MU_OPENROUTER_BASE_URL", &server.base_url)
        .env("MU_RETRY_BASE_MS", "0")
        .args(["--pipe", "-p", "hi", "-m", "openrouter/test/model"])
        .output()
        .unwrap();

    assert_eq!(out.status.code(), Some(0));
    assert_eq!(String::from_utf8_lossy(&out.stdout), "recovered");
    assert_eq!(server.recorded().len(), 3);

    // With --retries 0, a single 429 fails immediately without retrying
    let server2 = MockServer::start_queue(vec![
        MockResponse::json(429, &json!({"error": {"message": "rate limited"}})),
        MockResponse::sse(&[
            r#"{"choices":[{"delta":{"content":"should not reach"},"finish_reason":"stop"}]}"#,
        ]),
    ]);
    let out2 = env
        .cmd()
        .env("OPENROUTER_API_KEY", "sk-test")
        .env("MU_OPENROUTER_BASE_URL", &server2.base_url)
        .env("MU_RETRY_BASE_MS", "0")
        .args([
            "--pipe",
            "-p",
            "hi",
            "--retries",
            "0",
            "-m",
            "openrouter/test/model",
        ])
        .output()
        .unwrap();

    assert_eq!(out2.status.code(), Some(1));
    assert_eq!(server2.recorded().len(), 1);
}

#[test]
fn request_timeout_aborts_stalled_server() {
    let server = MockServer::start_queue(vec![
        MockResponse::sse(&[
            r#"{"choices":[{"delta":{"content":"too late"},"finish_reason":"stop"}]}"#,
        ])
        .with_delay_ms(2500),
    ]);

    let env = TestEnv::new();
    let out = env
        .cmd()
        .env("OPENROUTER_API_KEY", "sk-test")
        .env("MU_OPENROUTER_BASE_URL", &server.base_url)
        .args([
            "--pipe",
            "-p",
            "hi",
            "--timeout",
            "1",
            "--retries",
            "0",
            "-m",
            "openrouter/test/model",
        ])
        .output()
        .unwrap();

    assert_eq!(out.status.code(), Some(1));
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("timed out"),
        "stderr was: {}",
        String::from_utf8_lossy(&out.stderr)
    );
}

#[test]
fn max_turns_stops_multi_turn_tool_loop() {
    let tool_call_sse = MockResponse::sse(&[
        r#"{"choices":[{"delta":{"tool_calls":[{"index":0,"id":"call_1","type":"function","function":{"name":"bash","arguments":"{\"command\":\"echo hi\"}"}}]},"finish_reason":"tool_calls"}],"usage":{"prompt_tokens":10,"completion_tokens":5}}"#,
    ]);
    let server = MockServer::start_queue(vec![tool_call_sse.clone(), tool_call_sse]);

    let env = TestEnv::new();
    let out = env
        .cmd()
        .env("OPENROUTER_API_KEY", "sk-test")
        .env("MU_OPENROUTER_BASE_URL", &server.base_url)
        .args([
            "-p",
            "loop forever",
            "--no-session",
            "--no-config",
            "--max-turns",
            "1",
            "-m",
            "openrouter/test/model",
        ])
        .output()
        .unwrap();

    assert_eq!(out.status.code(), Some(1));
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("max turns (1)"),
        "stderr was: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(server.recorded().len(), 1);
}

#[test]
fn json_schema_and_cached_tokens_work_for_chat_and_responses() {
    // 1. Chat Completions with inline --json-schema + cached_tokens
    let chat_server = MockServer::start_queue(vec![MockResponse::sse(&[
        r#"{"choices":[{"delta":{"content":"{\"ok\":true}"},"finish_reason":"stop"}],"usage":{"prompt_tokens":100,"completion_tokens":8,"prompt_tokens_details":{"cached_tokens":80}}}"#,
    ])]);

    let env = TestEnv::new();
    let schema = r#"{"type":"object","properties":{"ok":{"type":"boolean"}},"required":["ok"],"additionalProperties":false}"#;
    let out = env
        .cmd()
        .env("OPENROUTER_API_KEY", "sk-test")
        .env("MU_OPENROUTER_BASE_URL", &chat_server.base_url)
        .args([
            "--pipe",
            "-p",
            "return json",
            "-m",
            "openrouter/test/model",
            "--json-schema",
            schema,
            "--jsonl",
        ])
        .output()
        .unwrap();

    assert_eq!(out.status.code(), Some(0));
    let chat_body = chat_server.recorded()[0].json_body();
    assert_eq!(chat_body["response_format"]["type"], "json_schema");
    assert_eq!(chat_body["response_format"]["json_schema"]["name"], "response");
    assert_eq!(chat_body["response_format"]["json_schema"]["strict"], true);
    assert_eq!(
        chat_body["response_format"]["json_schema"]["schema"]["type"],
        "object"
    );

    let lines: Vec<Value> = String::from_utf8_lossy(&out.stdout)
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    let meter = lines.iter().find(|v| v["type"] == "meter").unwrap();
    assert_eq!(meter["input_tokens"], 100);
    assert_eq!(meter["cached_tokens"], 80);

    // 2. Responses wire adapter with @file --json-schema + cached_tokens
    let resp_server = MockServer::start_queue(vec![MockResponse::sse(&[
        r#"{"type":"response.output_text.delta","delta":"{\"summary\":\"ok\"}"}"#,
        r#"{"type":"response.completed","response":{"status":"completed","usage":{"input_tokens":50,"output_tokens":6,"input_tokens_details":{"cached_tokens":40}}}}"#,
    ])]);
    let schema_path = env.cwd.join("schema.json");
    std::fs::write(
        &schema_path,
        r#"{"name":"meeting_summary","strict":true,"schema":{"type":"object","properties":{"summary":{"type":"string"}},"required":["summary"],"additionalProperties":false}}"#,
    )
    .unwrap();
    let cfg_dir = env.xdg_config.join("mu-harness");
    std::fs::create_dir_all(&cfg_dir).unwrap();
    std::fs::write(
        cfg_dir.join("config.toml"),
        format!(
            "[providers.localresp]\nbase_url = \"{}\"\nwire = \"openai-responses\"\n",
            resp_server.base_url
        ),
    )
    .unwrap();

    let out2 = env
        .cmd()
        .args([
            "-p",
            "summarize",
            "--no-tools",
            "--no-session",
            "-m",
            "localresp/gpt-5",
            "--json-schema",
            &format!("@{}", schema_path.display()),
            "--jsonl",
        ])
        .output()
        .unwrap();

    assert_eq!(out2.status.code(), Some(0));
    let resp_body = resp_server.recorded()[0].json_body();
    assert_eq!(resp_body["text"]["format"]["type"], "json_schema");
    assert_eq!(resp_body["text"]["format"]["name"], "meeting_summary");
    assert_eq!(resp_body["text"]["format"]["strict"], true);

    let lines2: Vec<Value> = String::from_utf8_lossy(&out2.stdout)
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    let meter2 = lines2.iter().find(|v| v["type"] == "meter").unwrap();
    assert_eq!(meter2["input_tokens"], 50);
    assert_eq!(meter2["cached_tokens"], 40);
}

#[test]
fn jsonl_done_reports_model_and_upstream_model_across_wires() {
    let env = TestEnv::new();
    let cfg_dir = env.xdg_config.join("mu-harness");
    std::fs::create_dir_all(&cfg_dir).unwrap();

    // 1. Chat Completions
    let chat_server = MockServer::start_queue(vec![MockResponse::sse(&[
        r#"{"model":"gpt-6.2-sol-2026-10-01","choices":[{"delta":{"content":"OK"},"finish_reason":"stop"}]}"#,
    ])]);
    let out_chat = env
        .cmd()
        .env("OPENROUTER_API_KEY", "sk-test-key")
        .env("MU_OPENROUTER_BASE_URL", &chat_server.base_url)
        .args([
            "--pipe",
            "--jsonl",
            "-m",
            "openrouter/openai/gpt-6.2-sol",
            "Reply OK",
        ])
        .output()
        .unwrap();
    assert_eq!(out_chat.status.code(), Some(0));
    let chat_done: Value = String::from_utf8_lossy(&out_chat.stdout)
        .lines()
        .map(|l| serde_json::from_str::<Value>(l).unwrap())
        .find(|v| v["type"] == "done")
        .unwrap();
    assert_eq!(chat_done["model"], "openrouter/openai/gpt-6.2-sol");
    assert_eq!(chat_done["upstream_model"], "gpt-6.2-sol-2026-10-01");

    // 2. Responses
    let resp_server = MockServer::start_queue(vec![MockResponse::sse(&[
        r#"{"type":"response.output_text.delta","delta":"OK"}"#,
        r#"{"type":"response.completed","response":{"model":"gpt-5.4-mini-2026-09-12","status":"completed"}}"#,
    ])]);
    // 3. Anthropic Messages
    let anth_server = MockServer::start_queue(vec![MockResponse::sse(&[
        r#"{"type":"message_start","message":{"model":"claude-haiku-5-5-20261101","usage":{"input_tokens":5,"output_tokens":0}}}"#,
        r#"{"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"OK"}}"#,
        r#"{"type":"message_delta","delta":{"stop_reason":"end_turn"},"usage":{"output_tokens":1}}"#,
    ])]);

    std::fs::write(
        cfg_dir.join("config.toml"),
        format!(
            "[providers.localresp]\nbase_url = \"{}\"\nwire = \"openai-responses\"\n\n\
             [providers.localanth]\nbase_url = \"{}\"\nwire = \"anthropic-messages\"\n",
            resp_server.base_url, anth_server.base_url
        ),
    )
    .unwrap();

    let out_resp = env
        .cmd()
        .args([
            "--no-tools",
            "--no-session",
            "--jsonl",
            "-m",
            "localresp/gpt-5.4-mini",
            "Reply OK",
        ])
        .output()
        .unwrap();
    assert_eq!(out_resp.status.code(), Some(0));
    let resp_done: Value = String::from_utf8_lossy(&out_resp.stdout)
        .lines()
        .map(|l| serde_json::from_str::<Value>(l).unwrap())
        .find(|v| v["type"] == "done")
        .unwrap();
    assert_eq!(resp_done["model"], "localresp/gpt-5.4-mini");
    assert_eq!(resp_done["upstream_model"], "gpt-5.4-mini-2026-09-12");

    let out_anth = env
        .cmd()
        .args([
            "--no-tools",
            "--no-session",
            "--jsonl",
            "-m",
            "localanth/claude-haiku-5-5",
            "Reply OK",
        ])
        .output()
        .unwrap();
    assert_eq!(out_anth.status.code(), Some(0));
    let anth_done: Value = String::from_utf8_lossy(&out_anth.stdout)
        .lines()
        .map(|l| serde_json::from_str::<Value>(l).unwrap())
        .find(|v| v["type"] == "done")
        .unwrap();
    assert_eq!(anth_done["model"], "localanth/claude-haiku-5-5");
    assert_eq!(anth_done["upstream_model"], "claude-haiku-5-5-20261101");
}
