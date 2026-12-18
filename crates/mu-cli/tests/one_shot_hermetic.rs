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

    // 500 from provider -> exit 1
    let server_500 = MockServer::start_queue(vec![MockResponse::json(
        500,
        &json!({"error": {"message": "upstream overloaded"}}),
    )]);
    let out = env
        .cmd()
        .env("OPENROUTER_API_KEY", "ok")
        .env("MU_OPENROUTER_BASE_URL", &server_500.base_url)
        .args(["-p", "hi", "--no-config", "--model", "openrouter/test/m"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(1));
    assert_eq!(
        String::from_utf8_lossy(&out.stderr).trim(),
        "error: upstream overloaded"
    );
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
