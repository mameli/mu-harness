mod common;

use common::{MockResponse, MockServer, TestEnv};

#[test]
fn agent_loop_executes_bash_tool_injects_meter_and_keeps_stdout_clean() {
    let server = MockServer::start_queue(vec![
        // Turn 1: model calls bash tool
        MockResponse::sse(&[
            r#"{"choices":[{"delta":{"tool_calls":[{"index":0,"id":"call_1","type":"function","function":{"name":"bash","arguments":"{\"command\":\"echo hello_from_bash\"}"}}]},"finish_reason":"tool_calls"}],"usage":{"prompt_tokens":100,"completion_tokens":20}}"#,
        ]),
        // Turn 2: model returns final text
        MockResponse::sse(&[
            r#"{"choices":[{"delta":{"content":"Done: hello_from_bash"},"finish_reason":"stop"}],"usage":{"prompt_tokens":150,"completion_tokens":10}}"#,
        ]),
    ]);

    let env = TestEnv::new();
    std::fs::write(env.cwd.join("AGENTS.md"), "Always be extra terse.").unwrap();

    let out = env
        .cmd()
        .env("OPENROUTER_API_KEY", "sk-key")
        .env("MU_OPENROUTER_BASE_URL", &server.base_url)
        .args([
            "-p",
            "run echo",
            "--no-session",
            "--model",
            "openrouter/test/m",
        ])
        .output()
        .unwrap();

    assert_eq!(out.status.code(), Some(0));
    assert_eq!(String::from_utf8_lossy(&out.stdout), "Done: hello_from_bash");
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("[tool:bash] $ echo hello_from_bash"));
    assert!(stderr.contains("[exit: 0"));
    assert!(stderr.contains("[tokens:"));

    let reqs = server.recorded();
    assert_eq!(reqs.len(), 2);

    // Turn 1 includes bash tool and AGENTS.md in system prompt
    let body0 = reqs[0].json_body();
    assert_eq!(body0["tools"][0]["function"]["name"], "bash");
    assert!(
        body0["messages"][0]["content"]
            .as_str()
            .unwrap()
            .contains("Always be extra terse.")
    );

    // Turn 2 includes tool result with output + meter footer
    let body1 = reqs[1].json_body();
    let tool_msg = body1["messages"]
        .as_array()
        .unwrap()
        .iter()
        .find(|m| m["role"] == "tool")
        .unwrap();
    let content = tool_msg["content"].as_str().unwrap();
    assert!(content.contains("hello_from_bash"));
    assert!(content.contains("[exit: 0 |"));
    assert!(content.contains("turn: 1"));
}

#[test]
fn agents_md_is_skipped_under_no_config_or_no_tools() {
    let server = MockServer::start_queue(vec![
        MockResponse::sse(&[r#"{"choices":[{"delta":{"content":"ok1"},"finish_reason":"stop"}]}"#]),
        MockResponse::sse(&[r#"{"choices":[{"delta":{"content":"ok2"},"finish_reason":"stop"}]}"#]),
    ]);

    let env = TestEnv::new();
    std::fs::write(env.cwd.join("AGENTS.md"), "SECRET_AGENT_RULE").unwrap();

    // --no-config with tools enabled: still skips AGENTS.md
    let out = env
        .cmd()
        .env("OPENROUTER_API_KEY", "sk-key")
        .env("MU_OPENROUTER_BASE_URL", &server.base_url)
        .args([
            "-p",
            "hi",
            "--no-config",
            "--no-session",
            "--model",
            "openrouter/test/m",
        ])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(0));

    // --no-tools without --no-config: also skips AGENTS.md
    let out = env
        .cmd()
        .env("OPENROUTER_API_KEY", "sk-key")
        .env("MU_OPENROUTER_BASE_URL", &server.base_url)
        .args([
            "-p",
            "hi",
            "--no-tools",
            "--no-session",
            "--model",
            "openrouter/test/m",
        ])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(0));

    for req in server.recorded() {
        assert!(!req.body.contains("SECRET_AGENT_RULE"));
    }
}

#[test]
fn bash_timeout_kills_process_group_and_returns_timeout_result() {
    let server = MockServer::start_queue(vec![
        MockResponse::sse(&[
            r#"{"choices":[{"delta":{"tool_calls":[{"index":0,"id":"call_t","type":"function","function":{"name":"bash","arguments":"{\"command\":\"sleep 30 & sleep 30\",\"timeout_secs\":1}"}}]},"finish_reason":"tool_calls"}]}"#,
        ]),
        MockResponse::sse(&[
            r#"{"choices":[{"delta":{"content":"timed out handled"},"finish_reason":"stop"}]}"#,
        ]),
    ]);

    let env = TestEnv::new();
    let started = std::time::Instant::now();
    let out = env
        .cmd()
        .env("OPENROUTER_API_KEY", "sk-key")
        .env("MU_OPENROUTER_BASE_URL", &server.base_url)
        .args([
            "-p",
            "run slow",
            "--no-session",
            "--model",
            "openrouter/test/m",
        ])
        .output()
        .unwrap();

    assert_eq!(out.status.code(), Some(0));
    assert_eq!(String::from_utf8_lossy(&out.stdout), "timed out handled");
    assert!(
        started.elapsed().as_secs() < 5,
        "process group should be killed promptly on timeout"
    );

    let body1 = server.recorded()[1].json_body();
    let tool_msg = body1["messages"]
        .as_array()
        .unwrap()
        .iter()
        .find(|m| m["role"] == "tool")
        .unwrap();
    let content = tool_msg["content"].as_str().unwrap();
    assert!(content.contains("[timed out after 1s]"));
    assert!(content.contains("[exit: 124"));
}

#[test]
fn bash_large_output_spills_to_temp_file_and_truncates_inline() {
    let server = MockServer::start_queue(vec![
        MockResponse::sse(&[
            r#"{"choices":[{"delta":{"tool_calls":[{"index":0,"id":"call_big","type":"function","function":{"name":"bash","arguments":"{\"command\":\"python3 -c 'print(\\\"A\\\" * 50000)'\"}"}}]},"finish_reason":"tool_calls"}]}"#,
        ]),
        MockResponse::sse(&[
            r#"{"choices":[{"delta":{"content":"spilled ok"},"finish_reason":"stop"}]}"#,
        ]),
    ]);

    let env = TestEnv::new();
    let out = env
        .cmd()
        .env("OPENROUTER_API_KEY", "sk-key")
        .env("MU_OPENROUTER_BASE_URL", &server.base_url)
        .args([
            "-p",
            "big output",
            "--no-session",
            "--model",
            "openrouter/test/m",
        ])
        .output()
        .unwrap();

    assert_eq!(out.status.code(), Some(0));
    assert_eq!(String::from_utf8_lossy(&out.stdout), "spilled ok");

    let body1 = server.recorded()[1].json_body();
    let tool_msg = body1["messages"]
        .as_array()
        .unwrap()
        .iter()
        .find(|m| m["role"] == "tool")
        .unwrap();
    let content = tool_msg["content"].as_str().unwrap();
    assert!(content.len() < 25_000, "inline output should be truncated");
    assert!(content.contains("full output saved to "));

    // Verify the spilled file exists and holds the full 50000+ bytes
    let stderr = String::from_utf8_lossy(&out.stderr);
    let spilled_line = stderr
        .lines()
        .find(|l| l.contains("spilled: "))
        .expect("stderr should mention spilled file path");
    let path_str = spilled_line
        .split("spilled: ")
        .nth(1)
        .unwrap()
        .trim_end_matches(']');
    let spilled_contents = std::fs::read_to_string(path_str).unwrap();
    assert!(spilled_contents.len() >= 50_000);
    let _ = std::fs::remove_file(path_str);
}

#[test]
fn bash_stderr_before_stdout_keeps_streams_separated() {
    let server = MockServer::start_queue(vec![
        MockResponse::sse(&[
            r#"{"choices":[{"delta":{"tool_calls":[{"index":0,"id":"call_err_first","type":"function","function":{"name":"bash","arguments":"{\"command\":\"echo err_line >&2; sleep 0.05; echo out_line\"}"}}]},"finish_reason":"tool_calls"}]}"#,
        ]),
        MockResponse::sse(&[
            r#"{"choices":[{"delta":{"content":"ok"},"finish_reason":"stop"}]}"#,
        ]),
    ]);

    let env = TestEnv::new();
    let out = env
        .cmd()
        .env("OPENROUTER_API_KEY", "sk-key")
        .env("MU_OPENROUTER_BASE_URL", &server.base_url)
        .args([
            "-p",
            "stderr first",
            "--no-session",
            "--model",
            "openrouter/test/m",
        ])
        .output()
        .unwrap();

    assert_eq!(out.status.code(), Some(0));
    let body1 = server.recorded()[1].json_body();
    let tool_msg = body1["messages"]
        .as_array()
        .unwrap()
        .iter()
        .find(|m| m["role"] == "tool")
        .unwrap();
    let content = tool_msg["content"].as_str().unwrap();
    let out_pos = content.find("out_line").expect("stdout missing");
    let marker_pos = content.find("[stderr]\n").expect("[stderr] marker missing");
    let err_pos = content.find("err_line").expect("stderr missing");
    assert!(
        out_pos < marker_pos && marker_pos < err_pos,
        "expected stdout before [stderr] marker, got: {content}"
    );
}

#[test]
fn bash_background_child_holding_pipes_is_bounded_by_timeout() {
    let server = MockServer::start_queue(vec![
        MockResponse::sse(&[
            r#"{"choices":[{"delta":{"tool_calls":[{"index":0,"id":"call_bg","type":"function","function":{"name":"bash","arguments":"{\"command\":\"sleep 5 &\"}"}}]},"finish_reason":"tool_calls"}]}"#,
        ]),
        MockResponse::sse(&[
            r#"{"choices":[{"delta":{"content":"done"},"finish_reason":"stop"}]}"#,
        ]),
    ]);

    let env = TestEnv::new();
    let started = std::time::Instant::now();
    let out = env
        .cmd()
        .env("OPENROUTER_API_KEY", "sk-key")
        .env("MU_OPENROUTER_BASE_URL", &server.base_url)
        .args([
            "-p",
            "bg child",
            "--no-session",
            "--bash-timeout",
            "1",
            "--model",
            "openrouter/test/m",
        ])
        .output()
        .unwrap();

    assert_eq!(out.status.code(), Some(0));
    assert!(
        started.elapsed() < std::time::Duration::from_secs(3),
        "background child holding pipes should time out near 1s, took {:?}",
        started.elapsed()
    );

    let body1 = server.recorded()[1].json_body();
    let tool_msg = body1["messages"]
        .as_array()
        .unwrap()
        .iter()
        .find(|m| m["role"] == "tool")
        .unwrap();
    let content = tool_msg["content"].as_str().unwrap();
    assert!(content.contains("[timed out after 1s]"), "got: {content}");
    assert!(content.contains("[exit: 124"), "got: {content}");
}
