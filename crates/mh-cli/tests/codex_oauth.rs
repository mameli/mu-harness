mod common;

use common::{MockResponse, MockServer, TestEnv};
use serde_json::{Value, json};
use std::io::Write;
use std::process::Stdio;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

fn fake_jwt_with_account_id(account_id: &str) -> String {
    use std::fmt::Write as _;
    // Simple base64url encoder for test JWT payload
    fn b64url(bytes: &[u8]) -> String {
        const TABLE: &[u8; 64] =
            b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
        let mut out = String::new();
        for chunk in bytes.chunks(3) {
            let b0 = chunk[0] as u32;
            let b1 = if chunk.len() > 1 { chunk[1] as u32 } else { 0 };
            let b2 = if chunk.len() > 2 { chunk[2] as u32 } else { 0 };
            let n = (b0 << 16) | (b1 << 8) | b2;
            let _ = write!(out, "{}", TABLE[((n >> 18) & 63) as usize] as char);
            let _ = write!(out, "{}", TABLE[((n >> 12) & 63) as usize] as char);
            if chunk.len() > 1 {
                let _ = write!(out, "{}", TABLE[((n >> 6) & 63) as usize] as char);
            }
            if chunk.len() > 2 {
                let _ = write!(out, "{}", TABLE[(n & 63) as usize] as char);
            }
        }
        out
    }

    let header = b64url(br#"{"alg":"RS256","typ":"JWT"}"#);
    let payload_json = json!({
        "https://api.openai.com/auth": {
            "chatgpt_account_id": account_id
        }
    })
    .to_string();
    let payload = b64url(payload_json.as_bytes());
    format!("{header}.{payload}.fakesig")
}

#[test]
fn codex_headless_login_and_responses_hermetic_inference() {
    let jwt = fake_jwt_with_account_id("acct_test_123");
    let jwt_for_server = jwt.clone();

    let server = MockServer::start_fn(move |req| match (req.method.as_str(), req.path.as_str()) {
        ("POST", "/oauth/token") => {
            assert!(req.body.contains("grant_type=authorization_code"));
            assert!(req.body.contains("code=auth_code_xyz"));
            MockResponse::json(
                200,
                &json!({
                    "access_token": jwt_for_server,
                    "refresh_token": "rt_initial_1",
                    "expires_in": 3600
                }),
            )
        }
        ("POST", "/responses") => {
            assert_eq!(
                req.headers.get("chatgpt-account-id").map(String::as_str),
                Some("acct_test_123")
            );
            let body = req.json_body();
            assert_eq!(body["model"], "gpt-5.4-mini");
            assert_eq!(body["store"], false);
            assert_eq!(body["stream"], true);
            assert_eq!(body["instructions"], "Be brief.");
            assert_eq!(body["reasoning"]["effort"], "none");
            assert!(body.get("tools").is_none());

            MockResponse::sse(&[
                r#"{"type":"response.reasoning_summary_text.delta","delta":"thinking"}"#,
                r#"{"type":"response.output_text.delta","delta":"codex "}"#,
                r#"{"type":"response.output_text.delta","delta":"works!"}"#,
                r#"{"type":"response.completed","response":{"status":"completed","usage":{"input_tokens":20,"output_tokens":7}}}"#,
            ])
        }
        _ => MockResponse::json(404, &json!({"error": "not found"})),
    });

    let env = TestEnv::new();

    // 1. Headless login via --device (pasting raw auth code)
    let mut child = env
        .cmd()
        .env("MH_CODEX_AUTH_URL", &server.base_url)
        .args(["auth", "login", "codex", "--device"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    writeln!(child.stdin.as_mut().unwrap(), "auth_code_xyz").unwrap();
    let out = child.wait_with_output().unwrap();
    assert_eq!(out.status.code(), Some(0), "stderr: {}", String::from_utf8_lossy(&out.stderr));

    // 2. auth status & models --provider codex --json
    let out = env.cmd().args(["auth", "status", "--json"]).output().unwrap();
    let statuses: Vec<Value> = serde_json::from_slice(&out.stdout).unwrap();
    let codex = statuses.iter().find(|s| s["provider"] == "codex").unwrap();
    assert_eq!(codex["signed_in"], true);
    assert_eq!(codex["auth_type"], "oauth");

    let out = env
        .cmd()
        .args(["models", "--provider", "codex", "--json"])
        .output()
        .unwrap();
    let models: Vec<Value> = serde_json::from_slice(&out.stdout).unwrap();
    assert!(models.iter().any(|m| m["id"] == "codex/gpt-5.4-mini"));

    // 3. Hermetic one-shot over openai-responses
    let out = env
        .cmd()
        .env("MH_CODEX_BASE_URL", &server.base_url)
        .args([
            "-p",
            "hello codex",
            "--no-tools",
            "--no-session",
            "--no-config",
            "--model",
            "codex/gpt-5.4-mini",
            "--reasoning",
            "off",
            "--system-prompt",
            "Be brief.",
        ])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(0));
    assert_eq!(String::from_utf8_lossy(&out.stdout), "codex works!");
}

#[test]
fn codex_responses_multi_turn_bash_tool_call() {
    let turn = Arc::new(AtomicUsize::new(0));
    let turn_clone = Arc::clone(&turn);

    let server = MockServer::start_fn(move |req| match (req.method.as_str(), req.path.as_str()) {
        ("POST", "/responses") => {
            let n = turn_clone.fetch_add(1, Ordering::SeqCst);
            if n == 0 {
                let body = req.json_body();
                assert_eq!(body["tools"][0]["name"], "bash");
                MockResponse::sse(&[
                    r#"{"type":"response.output_item.added","item":{"id":"fc_1","type":"function_call","call_id":"call_resp_1","name":"bash"}}"#,
                    r#"{"type":"response.function_call_arguments.delta","item_id":"fc_1","delta":"{\"command\":\"echo codex_bash_ok\"}"}"#,
                    r#"{"type":"response.completed","response":{"status":"completed","usage":{"input_tokens":50,"output_tokens":15}}}"#,
                ])
            } else {
                let body = req.json_body();
                let input = body["input"].as_array().unwrap();
                let tool_out = input
                    .iter()
                    .find(|i| i["type"] == "function_call_output")
                    .expect("turn 2 should contain function_call_output");
                assert_eq!(tool_out["call_id"], "call_resp_1");
                assert!(tool_out["output"].as_str().unwrap().contains("codex_bash_ok"));

                MockResponse::sse(&[
                    r#"{"type":"response.output_text.delta","delta":"tool-done"}"#,
                    r#"{"type":"response.completed","response":{"status":"completed","usage":{"input_tokens":90,"output_tokens":5}}}"#,
                ])
            }
        }
        _ => MockResponse::json(404, &json!({"error": "not found"})),
    });

    let env = TestEnv::new();
    let cfg_dir = env.xdg_config.join("micro-harness");
    std::fs::create_dir_all(&cfg_dir).unwrap();
    std::fs::write(
        cfg_dir.join("auth.json"),
        json!({
            "version": 1,
            "providers": {
                "codex": {
                    "type": "oauth",
                    "access_token": fake_jwt_with_account_id("acct_tool"),
                    "refresh_token": "rt_valid",
                    "expires_at": 4_100_000_000u64,
                    "account_id": "acct_tool"
                }
            }
        })
        .to_string(),
    )
    .unwrap();

    let out = env
        .cmd()
        .env("MH_CODEX_BASE_URL", &server.base_url)
        .args([
            "-p",
            "run bash",
            "--no-session",
            "--model",
            "codex/gpt-5.4-mini",
        ])
        .output()
        .unwrap();

    assert_eq!(out.status.code(), Some(0));
    assert_eq!(String::from_utf8_lossy(&out.stdout), "tool-done");
}

#[test]
fn codex_concurrent_refresh_runs_exactly_once() {
    let refresh_calls = Arc::new(AtomicUsize::new(0));
    let refresh_calls_clone = Arc::clone(&refresh_calls);
    let fresh_jwt = fake_jwt_with_account_id("acct_refreshed");
    let fresh_jwt_clone = fresh_jwt.clone();

    let server = MockServer::start_fn(move |req| match (req.method.as_str(), req.path.as_str()) {
        ("POST", "/oauth/token") => {
            let n = refresh_calls_clone.fetch_add(1, Ordering::SeqCst);
            std::thread::sleep(std::time::Duration::from_millis(80));
            if n > 0 {
                return MockResponse::json(401, &json!({"error": "refresh token already used"}));
            }
            MockResponse::json(
                200,
                &json!({
                    "access_token": fresh_jwt_clone,
                    "refresh_token": "rt_rotated_2",
                    "expires_in": 3600
                }),
            )
        }
        ("POST", "/responses") => {
            assert_eq!(
                req.headers.get("chatgpt-account-id").map(String::as_str),
                Some("acct_refreshed")
            );
            MockResponse::sse(&[
                r#"{"type":"response.output_text.delta","delta":"refreshed-ok"}"#,
                r#"{"type":"response.completed","response":{"status":"completed"}}"#,
            ])
        }
        _ => MockResponse::json(404, &json!({"error": "not found"})),
    });

    let env = TestEnv::new();
    let cfg_dir = env.xdg_config.join("micro-harness");
    std::fs::create_dir_all(&cfg_dir).unwrap();
    std::fs::write(
        cfg_dir.join("auth.json"),
        json!({
            "version": 1,
            "providers": {
                "codex": {
                    "type": "oauth",
                    "access_token": "expired_jwt",
                    "refresh_token": "rt_single_use",
                    "expires_at": 1000,
                    "account_id": "acct_old"
                }
            }
        })
        .to_string(),
    )
    .unwrap();

    let c1 = env
        .cmd()
        .env("MH_CODEX_AUTH_URL", &server.base_url)
        .env("MH_CODEX_BASE_URL", &server.base_url)
        .args([
            "-p",
            "one",
            "--no-tools",
            "--no-session",
            "--no-config",
            "--model",
            "codex/gpt-5.4-mini",
        ])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();

    let c2 = env
        .cmd()
        .env("MH_CODEX_AUTH_URL", &server.base_url)
        .env("MH_CODEX_BASE_URL", &server.base_url)
        .args([
            "-p",
            "two",
            "--no-tools",
            "--no-session",
            "--no-config",
            "--model",
            "codex/gpt-5.4-mini",
        ])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();

    let o1 = c1.wait_with_output().unwrap();
    let o2 = c2.wait_with_output().unwrap();

    assert_eq!(o1.status.code(), Some(0), "c1 stderr: {}", String::from_utf8_lossy(&o1.stderr));
    assert_eq!(o2.status.code(), Some(0), "c2 stderr: {}", String::from_utf8_lossy(&o2.stderr));
    assert_eq!(String::from_utf8_lossy(&o1.stdout), "refreshed-ok");
    assert_eq!(String::from_utf8_lossy(&o2.stdout), "refreshed-ok");
    assert_eq!(refresh_calls.load(Ordering::SeqCst), 1);
}
