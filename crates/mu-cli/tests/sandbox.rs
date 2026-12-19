mod common;

use common::{MockResponse, MockServer, TestEnv};
use std::os::unix::fs::PermissionsExt;

fn write_config(env: &TestEnv, content: &str) {
    let dir = env.xdg_config.join("mu-harness");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("config.toml"), content).unwrap();
}

fn bash_call_response(command: &str) -> MockResponse {
    let args = serde_json::json!({ "command": command }).to_string();
    let ev = serde_json::json!({
        "choices": [{
            "delta": {
                "tool_calls": [{
                    "index": 0,
                    "id": "call_1",
                    "type": "function",
                    "function": { "name": "bash", "arguments": args }
                }]
            },
            "finish_reason": "tool_calls"
        }]
    });
    MockResponse::sse(&[&ev.to_string()])
}

fn final_text_response(text: &str) -> MockResponse {
    let ev = serde_json::json!({
        "choices": [{
            "delta": { "content": text },
            "finish_reason": "stop"
        }]
    });
    MockResponse::sse(&[&ev.to_string()])
}

fn extract_tool_output(server: &MockServer) -> String {
    let body = server.recorded()[1].json_body();
    body["messages"]
        .as_array()
        .unwrap()
        .iter()
        .find(|m| m["role"] == "tool")
        .unwrap()["content"]
        .as_str()
        .unwrap()
        .to_string()
}

#[test]
fn workspace_sandbox_allows_cwd_and_private_tmp_but_blocks_outside_home_and_env_secrets() {
    let env = TestEnv::new();
    let home_secret = env.home.join("personal-secret.txt");
    std::fs::write(&home_secret, "TOP_SECRET_HOME_DATA").unwrap();
    let outside_dir = tempfile::tempdir().unwrap();
    let outside_target = outside_dir.path().join("escaped.txt");

    let script = format!(
        "echo ok > inside.txt && \
         echo tmp_ok > \"$TMPDIR/scratch.txt\" && \
         stat -f '%Lp' \"$TMPDIR\" 2>/dev/null || stat -c '%a' \"$TMPDIR\"; \
         (echo bad > '{}' 2>&1 || echo OUTSIDE_WRITE_BLOCKED); \
         (cat '{}' 2>&1 || echo HOME_READ_BLOCKED); \
         echo \"API_KEY=$OPENROUTER_API_KEY\"; \
         echo \"CUSTOM_SECRET=$MY_CUSTOM_SECRET\"",
        outside_target.display(),
        home_secret.display(),
    );

    let server = MockServer::start_queue(vec![
        bash_call_response(&script),
        final_text_response("done"),
    ]);

    let out = env
        .cmd()
        .env("OPENROUTER_API_KEY", "sk-should-not-leak")
        .env("MY_CUSTOM_SECRET", "super-secret-val")
        .env("MU_OPENROUTER_BASE_URL", &server.base_url)
        .args([
            "-p",
            "test",
            "--sandbox",
            "workspace",
            "--no-session",
            "--model",
            "openrouter/test/m",
        ])
        .output()
        .unwrap();

    assert_eq!(out.status.code(), Some(0));
    assert_eq!(std::fs::read_to_string(env.cwd.join("inside.txt")).unwrap().trim(), "ok");
    assert!(!outside_target.exists(), "outside write must be blocked");

    let tool_out = extract_tool_output(&server);
    assert!(tool_out.contains("700"), "private TMPDIR must be 0700: {tool_out}");
    assert!(tool_out.contains("OUTSIDE_WRITE_BLOCKED"), "{tool_out}");
    assert!(tool_out.contains("HOME_READ_BLOCKED"), "{tool_out}");
    assert!(!tool_out.contains("TOP_SECRET_HOME_DATA"), "{tool_out}");
    assert!(!tool_out.contains("sk-should-not-leak"), "{tool_out}");
    assert!(!tool_out.contains("super-secret-val"), "{tool_out}");
    assert!(tool_out.contains("API_KEY=\n") || tool_out.contains("API_KEY=\r\n"), "{tool_out}");
}

#[test]
fn read_only_sandbox_blocks_cwd_writes_but_allows_reads_and_private_tmp() {
    let env = TestEnv::new();
    std::fs::write(env.cwd.join("readme.txt"), "hello_ro").unwrap();

    let script = "cat readme.txt; echo tmp > \"$TMPDIR/ok.txt\" && cat \"$TMPDIR/ok.txt\"; (echo nope > blocked.txt 2>&1 || echo CWD_WRITE_BLOCKED)";
    let server = MockServer::start_queue(vec![
        bash_call_response(script),
        final_text_response("done"),
    ]);

    let out = env
        .cmd()
        .env("OPENROUTER_API_KEY", "sk-key")
        .env("MU_OPENROUTER_BASE_URL", &server.base_url)
        .args([
            "-p",
            "ro test",
            "--sandbox",
            "read-only",
            "--no-session",
            "--model",
            "openrouter/test/m",
        ])
        .output()
        .unwrap();

    assert_eq!(out.status.code(), Some(0));
    assert!(!env.cwd.join("blocked.txt").exists());
    let tool_out = extract_tool_output(&server);
    assert!(tool_out.contains("hello_ro"), "{tool_out}");
    assert!(tool_out.contains("tmp"), "{tool_out}");
    assert!(tool_out.contains("CWD_WRITE_BLOCKED"), "{tool_out}");
}

#[test]
fn workspace_network_is_blocked_by_default_and_allowed_with_flag() {
    let probe_server = MockServer::start_fn(|_req| {
        MockResponse::json(200, &serde_json::json!({ "ok": true }))
    });
    let probe_cmd = format!(
        "python3 -c \"import urllib.request; print(urllib.request.urlopen('{}/ping', timeout=2).read().decode())\" 2>&1 || echo NET_BLOCKED",
        probe_server.base_url
    );

    // 1. Workspace mode without --network: network blocked
    let env1 = TestEnv::new();
    let llm1 = MockServer::start_queue(vec![
        bash_call_response(&probe_cmd),
        final_text_response("done"),
    ]);
    let out1 = env1
        .cmd()
        .env("OPENROUTER_API_KEY", "sk-key")
        .env("MU_OPENROUTER_BASE_URL", &llm1.base_url)
        .args([
            "-p",
            "net",
            "--sandbox",
            "workspace",
            "--no-session",
            "--model",
            "openrouter/test/m",
        ])
        .output()
        .unwrap();
    assert_eq!(out1.status.code(), Some(0));
    let tool_out1 = extract_tool_output(&llm1);
    assert!(tool_out1.contains("NET_BLOCKED"), "{tool_out1}");

    // 2. With --network: network allowed
    let env2 = TestEnv::new();
    let llm2 = MockServer::start_queue(vec![
        bash_call_response(&probe_cmd),
        final_text_response("done"),
    ]);
    let out2 = env2
        .cmd()
        .env("OPENROUTER_API_KEY", "sk-key")
        .env("MU_OPENROUTER_BASE_URL", &llm2.base_url)
        .args([
            "-p",
            "net",
            "--sandbox",
            "workspace",
            "--network",
            "--no-session",
            "--model",
            "openrouter/test/m",
        ])
        .output()
        .unwrap();
    assert_eq!(out2.status.code(), Some(0));
    let tool_out2 = extract_tool_output(&llm2);
    assert!(tool_out2.contains("\"ok\":true"), "{tool_out2}");
}

#[test]
fn config_writable_paths_and_unrestricted_mode_work() {
    let env = TestEnv::new();
    let shared_dir = tempfile::tempdir().unwrap();
    let shared_file = shared_dir.path().join("shared.txt");
    write_config(
        &env,
        &format!(
            "[sandbox]\nmode = \"workspace\"\nwritable_paths = [\"{}\"]\n",
            shared_dir.path().display()
        ),
    );

    let script = format!("echo shared_ok > '{}'", shared_file.display());
    let server = MockServer::start_queue(vec![
        bash_call_response(&script),
        final_text_response("done"),
    ]);
    let out = env
        .cmd()
        .env("OPENROUTER_API_KEY", "sk-key")
        .env("MU_OPENROUTER_BASE_URL", &server.base_url)
        .args(["-p", "write shared", "--no-session", "--model", "openrouter/test/m"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(0));
    assert_eq!(std::fs::read_to_string(&shared_file).unwrap().trim(), "shared_ok");

    // Default mode (unrestricted) can write anywhere and read HOME
    let env_default = TestEnv::new();
    let outside_dir = tempfile::tempdir().unwrap();
    let outside_file = outside_dir.path().join("free.txt");
    let server2 = MockServer::start_queue(vec![
        bash_call_response(&format!("echo free_ok > '{}'", outside_file.display())),
        final_text_response("done"),
    ]);
    let out2 = env_default
        .cmd()
        .env("OPENROUTER_API_KEY", "sk-key")
        .env("MU_OPENROUTER_BASE_URL", &server2.base_url)
        .args([
            "-p",
            "free",
            "--no-session",
            "--model",
            "openrouter/test/m",
        ])
        .output()
        .unwrap();
    assert_eq!(out2.status.code(), Some(0));
    assert_eq!(std::fs::read_to_string(&outside_file).unwrap().trim(), "free_ok");
}

#[test]
fn at_file_expansion_enforces_sandbox_read_policy() {
    let env = TestEnv::new();
    let outside_dir = tempfile::tempdir().unwrap();
    let secret_file = outside_dir.path().join("secret.txt");
    std::fs::write(&secret_file, "OUTSIDE_SECRET_CONTENT").unwrap();
    let symlink_in_cwd = env.cwd.join("link_secret.txt");
    std::os::unix::fs::symlink(&secret_file, &symlink_in_cwd).unwrap();

    // Workspace mode blocks both absolute outside path and symlink escaping cwd
    let server1 = MockServer::start_queue(vec![final_text_response("ok")]);
    let prompt = format!("Check @{} and @link_secret.txt", secret_file.display());
    let out1 = env
        .cmd()
        .env("OPENROUTER_API_KEY", "sk-key")
        .env("MU_OPENROUTER_BASE_URL", &server1.base_url)
        .args([
            "-p",
            &prompt,
            "--sandbox",
            "workspace",
            "--no-session",
            "--model",
            "openrouter/test/m",
        ])
        .output()
        .unwrap();
    assert_eq!(out1.status.code(), Some(0));
    let req1 = &server1.recorded()[0].body;
    assert!(!req1.contains("OUTSIDE_SECRET_CONTENT"), "outside @file must not be attached");
    let stderr1 = String::from_utf8_lossy(&out1.stderr);
    assert!(stderr1.contains("blocked by sandbox policy"), "{stderr1}");

    // Unrestricted mode allows attaching outside @file
    let server2 = MockServer::start_queue(vec![final_text_response("ok")]);
    let out2 = env
        .cmd()
        .env("OPENROUTER_API_KEY", "sk-key")
        .env("MU_OPENROUTER_BASE_URL", &server2.base_url)
        .args([
            "-p",
            &prompt,
            "--sandbox",
            "unrestricted",
            "--no-session",
            "--model",
            "openrouter/test/m",
        ])
        .output()
        .unwrap();
    assert_eq!(out2.status.code(), Some(0));
    let req2 = &server2.recorded()[0].body;
    assert!(req2.contains("OUTSIDE_SECRET_CONTENT"), "unrestricted should allow outside @file");
}

#[test]
fn session_and_spill_files_have_0600_permissions() {
    let env = TestEnv::new();
    let server = MockServer::start_queue(vec![
        bash_call_response("python3 -c 'print(\"X\" * 50000)'"),
        final_text_response("done"),
    ]);

    let out = env
        .cmd()
        .env("OPENROUTER_API_KEY", "sk-key")
        .env("MU_OPENROUTER_BASE_URL", &server.base_url)
        .args([
            "-p",
            "big",
            "--sandbox",
            "workspace",
            "--model",
            "openrouter/test/m",
        ])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(0));

    // Verify session file is 0600
    let sessions_dir = env.xdg_data.join("mu-harness").join("sessions");
    let session_file = std::fs::read_dir(&sessions_dir)
        .unwrap()
        .flatten()
        .next()
        .unwrap()
        .path();
    let session_mode = std::fs::metadata(&session_file).unwrap().permissions().mode() & 0o777;
    assert_eq!(session_mode, 0o600, "session file must be 0600");

    // Verify spill file is 0600 and inside a 0700 dir
    let stderr = String::from_utf8_lossy(&out.stderr);
    let spilled_line = stderr
        .lines()
        .find(|l| l.contains("spilled: "))
        .expect("expected spilled file");
    let spill_path_str = spilled_line
        .split("spilled: ")
        .nth(1)
        .unwrap()
        .trim_end_matches(']');
    let spill_path = std::path::Path::new(spill_path_str);
    let spill_mode = std::fs::metadata(spill_path).unwrap().permissions().mode() & 0o777;
    assert_eq!(spill_mode, 0o600, "spill file must be 0600");
    let dir_mode = std::fs::metadata(spill_path.parent().unwrap())
        .unwrap()
        .permissions()
        .mode()
        & 0o777;
    assert_eq!(dir_mode, 0o700, "private temp dir must be 0700");
    let _ = std::fs::remove_dir_all(spill_path.parent().unwrap());
}

#[test]
fn max_output_bytes_caps_command_output() {
    let env = TestEnv::new();
    write_config(&env, "[sandbox]\nmode = \"workspace\"\nmax_output_bytes = 2048\n");

    let server = MockServer::start_queue(vec![
        bash_call_response("python3 -c 'print(\"Z\" * 10000)'"),
        final_text_response("done"),
    ]);

    let out = env
        .cmd()
        .env("OPENROUTER_API_KEY", "sk-key")
        .env("MU_OPENROUTER_BASE_URL", &server.base_url)
        .args(["-p", "cap", "--no-session", "--model", "openrouter/test/m"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(0));
    let tool_out = extract_tool_output(&server);
    assert!(tool_out.contains("output capped at 2048 bytes"), "{tool_out}");
    assert!(tool_out.len() < 3000, "output should be bounded by max_output_bytes");
}
