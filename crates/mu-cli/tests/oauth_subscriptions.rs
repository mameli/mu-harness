mod common;

use common::{MockResponse, MockServer, TestEnv};
use serde_json::{Value, json};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

#[test]
fn xai_device_flow_login_refresh_isolation_and_responses() {
    let poll_count = Arc::new(AtomicUsize::new(0));
    let poll_clone = Arc::clone(&poll_count);
    let refresh_count = Arc::new(AtomicUsize::new(0));
    let refresh_clone = Arc::clone(&refresh_count);

    let server = MockServer::start_fn(move |req| match (req.method.as_str(), req.path.as_str()) {
        ("POST", "/oauth2/device/code") => {
            assert!(req.body.contains("client_id=b1a00492-073a-47ea-816f-4c329264a828"));
            MockResponse::json(
                200,
                &json!({
                    "device_code": "xai-dev-1",
                    "user_code": "XAI-1234",
                    "verification_uri": "https://auth.x.ai/device",
                    "verification_uri_complete": "https://auth.x.ai/device?code=XAI-1234",
                    "expires_in": 900,
                    "interval": 1
                }),
            )
        }
        ("POST", "/oauth2/token") => {
            if req.body.contains("grant_type=refresh_token") {
                refresh_clone.fetch_add(1, Ordering::SeqCst);
                assert!(req.body.contains("refresh_token=xai-ref-1"));
                MockResponse::json(
                    200,
                    &json!({
                        "access_token": "xai-acc-2",
                        "expires_in": 3600
                    }),
                )
            } else {
                let n = poll_clone.fetch_add(1, Ordering::SeqCst);
                if n == 0 {
                    MockResponse::json(400, &json!({"error": "authorization_pending"}))
                } else {
                    MockResponse::json(
                        200,
                        &json!({
                            "access_token": "xai-acc-1",
                            "refresh_token": "xai-ref-1",
                            "expires_in": 3600
                        }),
                    )
                }
            }
        }
        ("POST", "/responses") => {
            let auth = req.headers.get("authorization").map(String::as_str);
            let reply = if auth == Some("Bearer xai-acc-2") {
                "xai-refreshed"
            } else if auth == Some("Bearer xai-acc-1") {
                "xai-ok"
            } else {
                return MockResponse::json(401, &json!({"error": "bad token"}));
            };
            MockResponse::sse(&[
                &format!(r#"{{"type":"response.output_text.delta","delta":"{reply}"}}"#),
                r#"{"type":"response.completed","response":{"status":"completed","usage":{"input_tokens":1,"output_tokens":1}}}"#,
            ])
        }
        ("GET", "/models") => MockResponse::json(
            200,
            &json!({"data": [{"id": "grok-4.7"}, {"id": "grok-4.5"}]}),
        ),
        _ => MockResponse::json(404, &json!({"error": "not found"})),
    });

    let env = TestEnv::new();

    // Never falls back to ambient XAI_API_KEY
    let out = env
        .cmd()
        .env("XAI_API_KEY", "xai-ambient")
        .env("MU_XAI_BASE_URL", &server.base_url)
        .args(["--pipe", "-p", "hi", "--model", "xai/grok-4.7"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(3));

    // Device login
    let out = env
        .cmd()
        .env("MU_XAI_AUTH_URL", &server.base_url)
        .env("MU_OAUTH_POLL_MS", "10")
        .args(["auth", "login", "xai"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(0));
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("XAI-1234"));
    assert!(stderr.contains("https://auth.x.ai/device?code=XAI-1234"));

    // Status reports oauth
    let out = env.cmd().args(["auth", "status", "--json"]).output().unwrap();
    let statuses: Vec<Value> = serde_json::from_slice(&out.stdout).unwrap();
    let xai = statuses.iter().find(|s| s["provider"] == "xai").unwrap();
    assert_eq!(xai["signed_in"], true);
    assert_eq!(xai["auth_type"], "oauth");

    // Inference uses stored OAuth token on /responses
    let out = env
        .cmd()
        .env("MU_XAI_BASE_URL", &server.base_url)
        .args(["--pipe", "-p", "hi", "--model", "xai/grok-4.7"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(0));
    assert_eq!(String::from_utf8_lossy(&out.stdout), "xai-ok");

    // Model discovery
    let out = env
        .cmd()
        .env("MU_XAI_BASE_URL", &server.base_url)
        .args(["models", "--provider", "xai", "--json"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(0));
    let models: Vec<Value> = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(models[0]["id"], "xai/grok-4.7");

    // Force expiry and verify refresh preserves previous refresh_token when omitted
    let auth_path = env.xdg_config.join("mu-harness").join("auth.json");
    let mut auth_json: Value = serde_json::from_str(&std::fs::read_to_string(&auth_path).unwrap()).unwrap();
    auth_json["providers"]["xai"]["expires_at"] = json!(1);
    std::fs::write(&auth_path, serde_json::to_string_pretty(&auth_json).unwrap()).unwrap();

    let out = env
        .cmd()
        .env("MU_XAI_AUTH_URL", &server.base_url)
        .env("MU_XAI_BASE_URL", &server.base_url)
        .args(["--pipe", "-p", "hi", "--model", "xai/grok-4.7"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(0));
    assert_eq!(String::from_utf8_lossy(&out.stdout), "xai-refreshed");
    assert_eq!(refresh_count.load(Ordering::SeqCst), 1);

    let updated: Value = serde_json::from_str(&std::fs::read_to_string(&auth_path).unwrap()).unwrap();
    assert_eq!(updated["providers"]["xai"]["access_token"], "xai-acc-2");
    assert_eq!(updated["providers"]["xai"]["refresh_token"], "xai-ref-1");
}

#[test]
fn meta_device_flow_mint_remint_isolation_and_responses() {
    let mint_count = Arc::new(AtomicUsize::new(0));
    let mint_clone = Arc::clone(&mint_count);

    let server = MockServer::start_fn(move |req| match (req.method.as_str(), req.path.as_str()) {
        ("POST", "/oidc/device/authorization/") => {
            assert!(req.body.contains("client_id=1031625952748946"));
            MockResponse::json(
                200,
                &json!({
                    "device_code": "meta-dev-1",
                    "user_code": "META-5678",
                    "verification_uri": "https://auth.meta.com/device",
                    "expires_in": 900,
                    "interval": 1
                }),
            )
        }
        ("POST", "/oidc/device/token/") => MockResponse::json(
            200,
            &json!({ "access_token": "meta-identity-tok" }),
        ),
        ("POST", "/muse-code/key") => {
            assert_eq!(
                req.headers.get("authorization").map(String::as_str),
                Some("Bearer meta-identity-tok")
            );
            assert_eq!(
                req.headers.get("x-api-version").map(String::as_str),
                Some("1.0.0")
            );
            let n = mint_clone.fetch_add(1, Ordering::SeqCst);
            let key = if n == 0 { "meta-key-1" } else { "meta-key-2" };
            MockResponse::json(200, &json!({ "api_key": key }))
        }
        ("POST", "/v1/responses") => {
            let auth = req.headers.get("authorization").map(String::as_str);
            let reply = if auth == Some("Bearer meta-key-2") {
                "meta-reminted"
            } else if auth == Some("Bearer meta-key-1") {
                "meta-ok"
            } else {
                return MockResponse::json(401, &json!({"error": "bad key"}));
            };
            MockResponse::sse(&[
                &format!(r#"{{"type":"response.output_text.delta","delta":"{reply}"}}"#),
                r#"{"type":"response.completed","response":{"status":"completed","usage":{"input_tokens":1,"output_tokens":1}}}"#,
            ])
        }
        _ => MockResponse::json(404, &json!({"error": "not found"})),
    });

    let env = TestEnv::new();

    // Never falls back to ambient META_API_KEY
    let out = env
        .cmd()
        .env("META_API_KEY", "meta-ambient")
        .env("MU_META_BASE_URL", &server.base_url)
        .args(["--pipe", "-p", "hi", "--model", "meta/muse-spark-1.3"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(3));

    // Device login + initial key mint
    let out = env
        .cmd()
        .env("MU_META_AUTH_URL", &server.base_url)
        .env("MU_META_BASE_URL", &server.base_url)
        .env("MU_OAUTH_POLL_MS", "10")
        .args(["auth", "login", "meta"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(0));
    assert!(String::from_utf8_lossy(&out.stderr).contains("META-5678"));

    let out = env
        .cmd()
        .env("MU_META_BASE_URL", &server.base_url)
        .args(["--pipe", "-p", "hi", "--model", "meta/muse-spark-1.3"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(0));
    assert_eq!(String::from_utf8_lossy(&out.stdout), "meta-ok");

    // Force expiry -> re-mints using stored identity token
    let auth_path = env.xdg_config.join("mu-harness").join("auth.json");
    let mut auth_json: Value = serde_json::from_str(&std::fs::read_to_string(&auth_path).unwrap()).unwrap();
    auth_json["providers"]["meta"]["expires_at"] = json!(1);
    std::fs::write(&auth_path, serde_json::to_string_pretty(&auth_json).unwrap()).unwrap();

    let out = env
        .cmd()
        .env("MU_META_BASE_URL", &server.base_url)
        .args(["--pipe", "-p", "hi", "--model", "meta/muse-spark-1.3"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(0));
    assert_eq!(String::from_utf8_lossy(&out.stdout), "meta-reminted");
    assert_eq!(mint_count.load(Ordering::SeqCst), 2);
}

#[test]
fn kimi_oauth_device_flow_uses_openai_completions_while_api_key_keeps_anthropic() {
    let server = MockServer::start_fn(|req| match (req.method.as_str(), req.path.as_str()) {
        ("POST", "/api/oauth/device_authorization") => {
            assert!(req.body.contains("client_id=17e5f671-d194-4dfb-9706-5516cb48c098"));
            MockResponse::json(
                200,
                &json!({
                    "device_code": "kimi-dev-1",
                    "user_code": "KIMI-9999",
                    "verification_uri": "https://auth.kimi.com/device",
                    "verification_uri_complete": "https://auth.kimi.com/device?code=KIMI-9999",
                    "expires_in": 900,
                    "interval": 1
                }),
            )
        }
        ("POST", "/api/oauth/token") => MockResponse::json(
            200,
            &json!({
                "access_token": "kimi-oauth-acc",
                "refresh_token": "kimi-oauth-ref",
                "expires_in": 3600
            }),
        ),
        ("POST", "/v1/chat/completions") => {
            assert_eq!(
                req.headers.get("authorization").map(String::as_str),
                Some("Bearer kimi-oauth-acc")
            );
            MockResponse::sse(&[
                r#"{"choices":[{"delta":{"content":"kimi-oauth-ok"},"finish_reason":"stop"}]}"#,
            ])
        }
        ("POST", "/v1/messages") => {
            assert_eq!(
                req.headers.get("authorization").map(String::as_str),
                Some("Bearer kimi-api-key")
            );
            MockResponse::sse(&[
                r#"{"type":"content_block_start","index":0,"content_block":{"type":"text","text":""}}"#,
                r#"{"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"kimi-key-ok"}}"#,
                r#"{"type":"message_delta","delta":{"stop_reason":"end_turn"},"usage":{"output_tokens":1}}"#,
                r#"{"type":"message_stop"}"#,
            ])
        }
        _ => MockResponse::json(404, &json!({"error": "not found"})),
    });

    let env = TestEnv::new();

    // 1. Existing API-key path keeps anthropic-messages wire
    let out = env
        .cmd()
        .env("KIMI_API_KEY", "kimi-api-key")
        .env("MU_KIMI_BASE_URL", &server.base_url)
        .args(["--pipe", "-p", "hi", "--model", "kimi/kimi-for-coding"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(0));
    assert_eq!(String::from_utf8_lossy(&out.stdout), "kimi-key-ok");

    // 2. OAuth device login switches kimi to OAuth + openai-chat-completions on /v1/chat/completions
    let out = env
        .cmd()
        .env("MU_KIMI_AUTH_URL", &server.base_url)
        .env("MU_OAUTH_POLL_MS", "10")
        .args(["auth", "login", "kimi"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(0));
    assert!(String::from_utf8_lossy(&out.stderr).contains("KIMI-9999"));

    let out = env.cmd().args(["auth", "status", "--json"]).output().unwrap();
    let statuses: Vec<Value> = serde_json::from_slice(&out.stdout).unwrap();
    let kimi = statuses.iter().find(|s| s["provider"] == "kimi").unwrap();
    assert_eq!(kimi["signed_in"], true);
    assert_eq!(kimi["auth_type"], "oauth");

    let out = env
        .cmd()
        .env("KIMI_API_KEY", "kimi-api-key")
        .env("MU_KIMI_BASE_URL", &server.base_url)
        .args(["--pipe", "-p", "hi", "--model", "kimi/kimi-for-coding"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(0));
    assert_eq!(String::from_utf8_lossy(&out.stdout), "kimi-oauth-ok");
}
