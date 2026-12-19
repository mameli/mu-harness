mod common;

use common::{MockResponse, MockServer, TestEnv};
use std::io::Write;
use std::process::Stdio;

#[test]
fn model_reasoning_shorthand_and_non_reasoning_colon_suffix() {
    let server = MockServer::start_queue(vec![
        MockResponse::sse(&[
            r#"{"choices":[{"delta":{"content":"ok1"},"finish_reason":"stop"}]}"#,
        ]),
        MockResponse::sse(&[
            r#"{"choices":[{"delta":{"content":"ok2"},"finish_reason":"stop"}]}"#,
        ]),
    ]);

    let env = TestEnv::new();

    // :low suffix sets reasoning_effort = "low" and strips :low from model name
    let out = env
        .cmd()
        .env("OPENROUTER_API_KEY", "sk-key")
        .env("MU_OPENROUTER_BASE_URL", &server.base_url)
        .args([
            "-p",
            "hi",
            "--no-tools",
            "--no-session",
            "--no-config",
            "--model",
            "openrouter/anthropic/claude-haiku-4.5:low",
        ])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(0));
    let req0 = server.recorded()[0].json_body();
    assert_eq!(req0["model"], "anthropic/claude-haiku-4.5");
    assert_eq!(req0["reasoning"]["effort"], "low");

    // :free is NOT a reasoning level, so it stays intact in the model id
    let out = env
        .cmd()
        .env("OPENROUTER_API_KEY", "sk-key")
        .env("MU_OPENROUTER_BASE_URL", &server.base_url)
        .args([
            "-p",
            "hi",
            "--no-tools",
            "--no-session",
            "--no-config",
            "--model",
            "openrouter/google/gemma-3:free",
        ])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(0));
    let req1 = server.recorded()[1].json_body();
    assert_eq!(req1["model"], "google/gemma-3:free");
    assert!(req1.get("reasoning").is_none());
}

#[test]
fn config_aliases_and_fuzzy_model_resolution() {
    let server = MockServer::start_queue(vec![
        MockResponse::sse(&[
            r#"{"choices":[{"delta":{"content":"alias ok"},"finish_reason":"stop"}]}"#,
        ]),
        MockResponse::json(
            200,
            &serde_json::json!({
                "data": [
                    { "id": "anthropic/claude-haiku-4.5" },
                    { "id": "anthropic/claude-sonnet-4" }
                ]
            }),
        ),
        MockResponse::sse(&[
            r#"{"choices":[{"delta":{"content":"fuzzy ok"},"finish_reason":"stop"}]}"#,
        ]),
    ]);

    let env = TestEnv::new();
    let cfg_dir = env.xdg_config.join("mu-harness");
    std::fs::create_dir_all(&cfg_dir).unwrap();
    std::fs::write(
        cfg_dir.join("config.toml"),
        r#"
[aliases]
fast = "openrouter/anthropic/claude-haiku-4.5:off"
"#,
    )
    .unwrap();

    // Alias with :high override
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
            "fast:high",
        ])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(0));
    let req0 = server.recorded()[0].json_body();
    assert_eq!(req0["model"], "anthropic/claude-haiku-4.5");
    assert_eq!(req0["reasoning"]["effort"], "high");

    // Fuzzy query "sonnet" resolves via /models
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
            "sonnet",
        ])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(0));
    assert_eq!(String::from_utf8_lossy(&out.stdout), "fuzzy ok");
    let req2 = server.recorded()[2].json_body();
    assert_eq!(req2["model"], "anthropic/claude-sonnet-4");
}

#[test]
fn append_system_prompt_and_at_file_expansion() {
    let server = MockServer::start_queue(vec![MockResponse::sse(&[
        r#"{"choices":[{"delta":{"content":"done"},"finish_reason":"stop"}]}"#,
    ])]);

    let env = TestEnv::new();
    let extra_sys = env.cwd.join("extra.md");
    std::fs::write(&extra_sys, "Always respond in Italian.").unwrap();
    let sample_file = env.cwd.join("notes.txt");
    std::fs::write(&sample_file, "secret-line-42").unwrap();

    let out = env
        .cmd()
        .env("OPENROUTER_API_KEY", "sk-key")
        .env("MU_OPENROUTER_BASE_URL", &server.base_url)
        .args([
            "--no-session",
            "--no-config",
            "--model",
            "openrouter/test/m",
            "--append-system-prompt",
            "Be brief.",
            "--append-system-prompt",
            &format!("@{}", extra_sys.display()),
            "-p",
            "Check @notes.txt and ignore @not_a_file",
        ])
        .output()
        .unwrap();

    assert_eq!(out.status.code(), Some(0));
    let req = server.recorded()[0].json_body();
    let msgs = req["messages"].as_array().unwrap();
    let sys = msgs[0]["content"].as_str().unwrap();
    assert!(sys.contains("You have two tools: `bash` and `view_image`"));
    assert!(sys.contains("Be brief."));
    assert!(sys.contains("Always respond in Italian."));

    let user = msgs[1]["content"].as_str().unwrap();
    assert!(user.contains("<file path=\"notes.txt\">\nsecret-line-42\n</file>"));
    assert!(user.contains("@not_a_file"));
}

#[test]
fn repl_shell_escape_and_compact_persist_in_session() {
    let server = MockServer::start_queue(vec![
        MockResponse::sse(&[
            r#"{"choices":[{"delta":{"content":"Saw hello-ctx"},"finish_reason":"stop"}],"usage":{"prompt_tokens":20,"completion_tokens":5}}"#,
        ]),
        MockResponse::sse(&[
            r#"{"choices":[{"delta":{"content":"Summary: ran echo hello-ctx."},"finish_reason":"stop"}],"usage":{"prompt_tokens":30,"completion_tokens":10}}"#,
        ]),
        MockResponse::sse(&[
            r#"{"choices":[{"delta":{"content":"Continued after compact"},"finish_reason":"stop"}],"usage":{"prompt_tokens":15,"completion_tokens":5}}"#,
        ]),
    ]);

    let env = TestEnv::new();
    let mut child = env
        .cmd()
        .env("OPENROUTER_API_KEY", "sk-key")
        .env("MU_OPENROUTER_BASE_URL", &server.base_url)
        .args([
            "--repl",
            "--no-tools",
            "--model",
            "openrouter/test/m",
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();

    {
        let mut stdin = child.stdin.take().unwrap();
        writeln!(stdin, "!!echo local-secret-ignored").unwrap();
        writeln!(stdin, "!echo hello-ctx").unwrap();
        writeln!(stdin, "What did I run?").unwrap();
        writeln!(stdin, "/compact keep commands").unwrap();
        writeln!(stdin, "/exit").unwrap();
    }

    let out = child.wait_with_output().unwrap();
    assert_eq!(out.status.code(), Some(0));

    // Turn 1 sees !echo hello-ctx, NOT !!echo local-secret-ignored
    let req0 = server.recorded()[0].json_body();
    let msgs0 = req0["messages"].as_array().unwrap();
    assert_eq!(msgs0.len(), 2);
    assert!(msgs0[0]["content"].as_str().unwrap().contains("hello-ctx"));
    assert!(
        !msgs0
            .iter()
            .any(|m| m["content"].as_str().unwrap_or("").contains("local-secret-ignored"))
    );

    // Compact request includes the focus instruction
    let req1 = server.recorded()[1].json_body();
    let compact_prompt = req1["messages"][0]["content"].as_str().unwrap();
    assert!(compact_prompt.contains("keep commands"));

    // Next run with --continue loads the compacted context, not the raw old turns
    let out2 = env
        .cmd()
        .env("OPENROUTER_API_KEY", "sk-key")
        .env("MU_OPENROUTER_BASE_URL", &server.base_url)
        .args([
            "-p",
            "next step",
            "--no-tools",
            "--continue",
            "--model",
            "openrouter/test/m",
        ])
        .output()
        .unwrap();
    assert_eq!(out2.status.code(), Some(0));
    let req2 = server.recorded()[2].json_body();
    let msgs2 = req2["messages"].as_array().unwrap();
    assert_eq!(msgs2.len(), 3);
    assert!(
        msgs2[0]["content"]
            .as_str()
            .unwrap()
            .contains("[Compacted conversation summary]")
    );
    assert!(
        msgs2[0]["content"]
            .as_str()
            .unwrap()
            .contains("Summary: ran echo hello-ctx.")
    );
    assert_eq!(msgs2[2]["content"], "next step");
}

#[test]
fn auth_print_token_prints_raw_key_and_fails_when_missing() {
    let env = TestEnv::new();

    // Missing token -> auth error exit code 3
    let out = env
        .cmd()
        .args(["auth", "print-token", "openrouter"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(3));

    // Login then print-token -> clean raw token on stdout
    let login = env
        .cmd()
        .args(["auth", "login", "openrouter", "--api-key", "sk-or-secret-123"])
        .output()
        .unwrap();
    assert_eq!(login.status.code(), Some(0));

    let out = env
        .cmd()
        .args(["auth", "print-token", "openrouter"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(0));
    assert_eq!(String::from_utf8_lossy(&out.stdout), "sk-or-secret-123\n");
}

#[test]
fn positional_initial_prompt_works_in_repl() {
    let server = MockServer::start_queue(vec![
        MockResponse::sse(&[
            r#"{"choices":[{"delta":{"content":"First answer"},"finish_reason":"stop"}]}"#,
        ]),
        MockResponse::sse(&[
            r#"{"choices":[{"delta":{"content":"Second answer"},"finish_reason":"stop"}]}"#,
        ]),
    ]);

    let env = TestEnv::new();
    let mut child = env
        .cmd()
        .env("OPENROUTER_API_KEY", "sk-key")
        .env("MU_OPENROUTER_BASE_URL", &server.base_url)
        .args([
            "--repl",
            "--no-tools",
            "--no-session",
            "--no-config",
            "--model",
            "openrouter/test/m",
            "Initial",
            "question",
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();

    {
        let mut stdin = child.stdin.take().unwrap();
        writeln!(stdin, "Follow up").unwrap();
        writeln!(stdin, "/exit").unwrap();
    }

    let out = child.wait_with_output().unwrap();
    assert_eq!(out.status.code(), Some(0));
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(stdout.contains("First answer"));
    assert!(stdout.contains("Second answer"));

    let req1 = server.recorded()[1].json_body();
    let msgs = req1["messages"].as_array().unwrap();
    assert_eq!(msgs[0]["content"], "Initial question");
    assert_eq!(msgs[2]["content"], "Follow up");
}

#[test]
fn repl_skill_command_loads_skill_and_runs_inline_prompt() {
    let server = MockServer::start_queue(vec![MockResponse::sse(&[
        r#"{"choices":[{"delta":{"content":"Skill applied"},"finish_reason":"stop"}]}"#,
    ])]);

    let env = TestEnv::new();
    let skill_dir = env.cwd.join("skills").join("demo-skill");
    std::fs::create_dir_all(&skill_dir).unwrap();
    std::fs::write(
        skill_dir.join("SKILL.md"),
        "---\nname: demo-skill\n---\nAlways end with [DEMO].",
    )
    .unwrap();

    let mut child = env
        .cmd()
        .env("OPENROUTER_API_KEY", "sk-key")
        .env("MU_OPENROUTER_BASE_URL", &server.base_url)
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
        let mut stdin = child.stdin.take().unwrap();
        writeln!(stdin, "/demo-skill Say hello").unwrap();
        writeln!(stdin, "/exit").unwrap();
    }

    let out = child.wait_with_output().unwrap();
    assert_eq!(out.status.code(), Some(0));
    let req0 = server.recorded()[0].json_body();
    let msgs = req0["messages"].as_array().unwrap();
    assert_eq!(msgs.len(), 2);
    assert!(msgs[0]["content"].as_str().unwrap().contains("[Loaded skill: demo-skill]"));
    assert!(msgs[0]["content"].as_str().unwrap().contains("Always end with [DEMO]."));
    assert_eq!(msgs[1]["content"], "Say hello");
}
