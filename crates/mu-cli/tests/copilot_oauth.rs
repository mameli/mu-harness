mod common;

use common::{MockResponse, MockServer, TestEnv};
use serde_json::{Value, json};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

#[test]
fn copilot_device_flow_login_and_hermetic_inference() {
    let poll_count = Arc::new(AtomicUsize::new(0));
    let poll_count_clone = Arc::clone(&poll_count);

    let server = MockServer::start_fn(move |req| match (req.method.as_str(), req.path.as_str()) {
        ("POST", "/login/device/code") => MockResponse::json(
            200,
            &json!({
                "device_code": "dev-123",
                "user_code": "ABCD-1234",
                "verification_uri": "https://github.com/login/device",
                "expires_in": 900,
                "interval": 1
            }),
        ),
        ("POST", "/login/oauth/access_token") => {
            let n = poll_count_clone.fetch_add(1, Ordering::SeqCst);
            if n == 0 {
                MockResponse::json(200, &json!({"error": "authorization_pending"}))
            } else {
                MockResponse::json(200, &json!({"access_token": "ghu_github_oauth_token"}))
            }
        }
        ("GET", "/copilot_internal/v2/token") => {
            assert_eq!(
                req.headers.get("authorization").map(String::as_str),
                Some("Bearer ghu_github_oauth_token")
            );
            MockResponse::json(
                200,
                &json!({
                    "token": "tid=1;exp=4100000000;proxy-ep=proxy.enterprise.githubcopilot.com",
                    "expires_at": 4_100_000_000u64,
                    "endpoints": { "api": "https://api.enterprise.githubcopilot.com" }
                }),
            )
        }
        ("GET", "/models") => MockResponse::json(
            200,
            &json!({
                "data": [
                    {
                        "id": "claude-haiku-5.5",
                        "capabilities": {
                            "type": "chat",
                            "supports": {
                                "reasoning_effort": ["low", "medium", "high", "xhigh", "max"]
                            }
                        }
                    },
                    {
                        "id": "gpt-4.1",
                        "capabilities": {
                            "type": "chat"
                        }
                    }
                ]
            }),
        ),
        ("POST", "/chat/completions") => {
            assert_eq!(
                req.headers.get("authorization").map(String::as_str),
                Some("Bearer tid=1;exp=4100000000;proxy-ep=proxy.enterprise.githubcopilot.com")
            );
            assert_eq!(
                req.headers.get("copilot-integration-id").map(String::as_str),
                Some("vscode-chat")
            );
            MockResponse::sse(&[
                r#"{"choices":[{"delta":{"content":"copilot-reply"},"finish_reason":"stop"}]}"#,
            ])
        }
        _ => MockResponse::json(404, &json!({"error": "not found"})),
    });

    let env = TestEnv::new();

    // 1. Device flow login (with --enterprise domain)
    let out = env
        .cmd()
        .env("MU_COPILOT_GITHUB_URL", &server.base_url)
        .env("MU_COPILOT_GITHUB_API_URL", &server.base_url)
        .env("MU_OAUTH_POLL_MS", "10")
        .args(["auth", "login", "copilot", "--enterprise", "https://acme.ghe.com"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(0));
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("ABCD-1234"));
    assert!(stderr.contains("https://github.com/login/device"));

    // Verify enterprise_domain and derived api_base_url are stored in auth.json
    let auth_raw: Value = serde_json::from_str(
        &std::fs::read_to_string(env.xdg_config.join("mu-harness").join("auth.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(
        auth_raw["providers"]["copilot"]["enterprise_domain"],
        "acme.ghe.com"
    );
    assert_eq!(
        auth_raw["providers"]["copilot"]["api_base_url"],
        "https://api.enterprise.githubcopilot.com"
    );

    // 2. auth status --json reports signed in
    let out = env.cmd().args(["auth", "status", "--json"]).output().unwrap();
    let statuses: Vec<Value> = serde_json::from_slice(&out.stdout).unwrap();
    let cop = statuses.iter().find(|s| s["provider"] == "copilot").unwrap();
    assert_eq!(cop["signed_in"], true);
    assert_eq!(cop["auth_type"], "oauth_copilot");

    // 2b. models --provider copilot --json exposes reasoning_efforts when present
    let out = env
        .cmd()
        .env("MU_COPILOT_BASE_URL", &server.base_url)
        .args(["models", "--provider", "copilot", "--json"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(0));
    let models: Vec<Value> = serde_json::from_slice(&out.stdout).unwrap();
    let haiku = models
        .iter()
        .find(|m| m["id"] == "copilot/claude-haiku-5.5")
        .unwrap();
    assert_eq!(
        haiku["reasoning_efforts"],
        json!(["low", "medium", "high", "xhigh", "max"])
    );
    let gpt41 = models.iter().find(|m| m["id"] == "copilot/gpt-4.1").unwrap();
    assert!(gpt41.get("reasoning_efforts").is_none());

    // 3. Hermetic inference with copilot/gpt-4.1
    let out = env
        .cmd()
        .env("MU_COPILOT_BASE_URL", &server.base_url)
        .args([
            "-p",
            "hi copilot",
            "--no-tools",
            "--no-session",
            "--no-config",
            "--model",
            "copilot/gpt-4.1",
        ])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(0));
    assert_eq!(String::from_utf8_lossy(&out.stdout), "copilot-reply");
}

#[test]
fn copilot_concurrent_refresh_only_exchanges_token_once() {
    let refresh_calls = Arc::new(AtomicUsize::new(0));
    let refresh_calls_clone = Arc::clone(&refresh_calls);

    let server = MockServer::start_fn(move |req| match (req.method.as_str(), req.path.as_str()) {
        ("GET", "/copilot_internal/v2/token") => {
            let n = refresh_calls_clone.fetch_add(1, Ordering::SeqCst);
            std::thread::sleep(std::time::Duration::from_millis(80));
            if n > 0 {
                return MockResponse::json(401, &json!({"error": "duplicate refresh"}));
            }
            MockResponse::json(
                200,
                &json!({
                    "token": "fresh_copilot_token",
                    "expires_at": 4_100_000_000u64,
                    "endpoints": { "api": "https://api.individual.githubcopilot.com" }
                }),
            )
        }
        ("POST", "/chat/completions") => {
            assert_eq!(
                req.headers.get("authorization").map(String::as_str),
                Some("Bearer fresh_copilot_token")
            );
            MockResponse::sse(&[
                r#"{"choices":[{"delta":{"content":"ok"},"finish_reason":"stop"}]}"#,
            ])
        }
        _ => MockResponse::json(404, &json!({"error": "not found"})),
    });

    let env = TestEnv::new();
    let cfg_dir = env.xdg_config.join("mu-harness");
    std::fs::create_dir_all(&cfg_dir).unwrap();
    std::fs::write(
        cfg_dir.join("auth.json"),
        json!({
            "version": 1,
            "providers": {
                "copilot": {
                    "type": "oauth_copilot",
                    "github_token": "ghu_valid",
                    "copilot_token": "expired_tok",
                    "copilot_expires_at": 1000,
                    "api_base_url": server.base_url
                }
            }
        })
        .to_string(),
    )
    .unwrap();

    // Spawn two mu processes in parallel
    let c1 = env
        .cmd()
        .env("MU_COPILOT_GITHUB_API_URL", &server.base_url)
        .env("MU_COPILOT_BASE_URL", &server.base_url)
        .args([
            "-p",
            "one",
            "--no-tools",
            "--no-session",
            "--no-config",
            "--model",
            "copilot/gpt-4.1",
        ])
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();

    let c2 = env
        .cmd()
        .env("MU_COPILOT_GITHUB_API_URL", &server.base_url)
        .env("MU_COPILOT_BASE_URL", &server.base_url)
        .args([
            "-p",
            "two",
            "--no-tools",
            "--no-session",
            "--no-config",
            "--model",
            "copilot/gpt-4.1",
        ])
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();

    let o1 = c1.wait_with_output().unwrap();
    let o2 = c2.wait_with_output().unwrap();

    assert_eq!(o1.status.code(), Some(0), "c1 stderr: {}", String::from_utf8_lossy(&o1.stderr));
    assert_eq!(o2.status.code(), Some(0), "c2 stderr: {}", String::from_utf8_lossy(&o2.stderr));
    assert_eq!(String::from_utf8_lossy(&o1.stdout), "ok");
    assert_eq!(String::from_utf8_lossy(&o2.stdout), "ok");
    assert_eq!(refresh_calls.load(Ordering::SeqCst), 1);
}
