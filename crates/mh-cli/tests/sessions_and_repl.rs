mod common;

use common::{MockResponse, MockServer, TestEnv};
use std::io::Write;
use std::process::Stdio;

#[test]
fn no_session_writes_nothing_to_data_dir() {
    let server = MockServer::start_queue(vec![MockResponse::sse(&[
        r#"{"choices":[{"delta":{"content":"ephemeral"},"finish_reason":"stop"}]}"#,
    ])]);

    let env = TestEnv::new();
    let out = env
        .cmd()
        .env("OPENROUTER_API_KEY", "sk-key")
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
    assert!(!env.xdg_data.join("micro-harness").exists());
}

#[test]
fn session_persists_jsonl_and_resumes_with_continue_and_explicit_session() {
    let server = MockServer::start_queue(vec![
        MockResponse::sse(&[
            r#"{"choices":[{"delta":{"content":"Remembered: 42"},"finish_reason":"stop"}],"usage":{"prompt_tokens":10,"completion_tokens":5}}"#,
        ]),
        MockResponse::sse(&[
            r#"{"choices":[{"delta":{"content":"It was 42"},"finish_reason":"stop"}],"usage":{"prompt_tokens":30,"completion_tokens":5}}"#,
        ]),
        MockResponse::sse(&[
            r#"{"choices":[{"delta":{"content":"Named session ok"},"finish_reason":"stop"}]}"#,
        ]),
    ]);

    let env = TestEnv::new();

    // Run 1: creates a JSONL session
    let out = env
        .cmd()
        .env("OPENROUTER_API_KEY", "sk-key")
        .env("MH_OPENROUTER_BASE_URL", &server.base_url)
        .args([
            "-p",
            "Remember 42",
            "--no-tools",
            "--model",
            "openrouter/test/m",
        ])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(0));

    let sessions_dir = env.xdg_data.join("micro-harness").join("sessions");
    let entries: Vec<_> = std::fs::read_dir(&sessions_dir)
        .unwrap()
        .map(|e| e.unwrap().path())
        .collect();
    assert_eq!(entries.len(), 1);
    let session_raw = std::fs::read_to_string(&entries[0]).unwrap();
    let first_line: serde_json::Value =
        serde_json::from_str(session_raw.lines().next().unwrap()).unwrap();
    assert_eq!(first_line["type"], "meta");
    assert_eq!(first_line["model"], "openrouter/test/m");

    // Run 2: --continue replays prior messages
    let out = env
        .cmd()
        .env("OPENROUTER_API_KEY", "sk-key")
        .env("MH_OPENROUTER_BASE_URL", &server.base_url)
        .args([
            "-p",
            "What did I say?",
            "--no-tools",
            "--continue",
            "--model",
            "openrouter/test/m",
        ])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(0));
    assert_eq!(String::from_utf8_lossy(&out.stdout), "It was 42");

    let req1 = server.recorded()[1].json_body();
    let msgs = req1["messages"].as_array().unwrap();
    assert_eq!(msgs.len(), 3);
    assert_eq!(msgs[0]["content"], "Remember 42");
    assert_eq!(msgs[1]["content"], "Remembered: 42");
    assert_eq!(msgs[2]["content"], "What did I say?");

    // Run 3: explicit --session path
    let custom_session = env.cwd.join("my-session.jsonl");
    let out = env
        .cmd()
        .env("OPENROUTER_API_KEY", "sk-key")
        .env("MH_OPENROUTER_BASE_URL", &server.base_url)
        .args([
            "-p",
            "hello named",
            "--no-tools",
            "--session",
            custom_session.to_str().unwrap(),
            "--model",
            "openrouter/test/m",
        ])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(0));
    assert!(custom_session.exists());
}

#[test]
fn repl_handles_multiple_turns_and_preserves_history() {
    let server = MockServer::start_queue(vec![
        MockResponse::sse(&[r#"{"choices":[{"delta":{"content":"first-reply"},"finish_reason":"stop"}]}"#]),
        MockResponse::sse(&[r#"{"choices":[{"delta":{"content":"second-reply"},"finish_reason":"stop"}]}"#]),
    ]);

    let env = TestEnv::new();
    let mut child = env
        .cmd()
        .env("OPENROUTER_API_KEY", "sk-key")
        .env("MH_OPENROUTER_BASE_URL", &server.base_url)
        .args([
            "--repl",
            "--no-tools",
            "--no-session",
            "--model",
            "openrouter/test/m",
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();

    {
        let stdin = child.stdin.as_mut().unwrap();
        writeln!(stdin, "turn one").unwrap();
        writeln!(stdin, "turn two").unwrap();
        writeln!(stdin, "/exit").unwrap();
    }

    let output = child.wait_with_output().unwrap();
    assert_eq!(output.status.code(), Some(0));
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(stdout.contains("first-reply"));
    assert!(stdout.contains("second-reply"));

    let reqs = server.recorded();
    assert_eq!(reqs.len(), 2);
    let msgs2 = reqs[1].json_body()["messages"].as_array().unwrap().clone();
    assert_eq!(msgs2.len(), 3);
    assert_eq!(msgs2[0]["content"], "turn one");
    assert_eq!(msgs2[1]["content"], "first-reply");
    assert_eq!(msgs2[2]["content"], "turn two");
}
