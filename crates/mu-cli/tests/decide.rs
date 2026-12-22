mod common;

use common::{MockResponse, MockServer, TestEnv};
use serde_json::{Value, json};
use std::io::Write;
use std::process::Stdio;

#[test]
fn decide_predicate_from_stdin_normalizes_output() {
    let server = MockServer::start_queue(vec![MockResponse::json(
        200,
        &json!({
            "id": "dec-1",
            "model": "liquid/d1.2",
            "answers": {
                "result": {
                    "noul": 0.89
                }
            },
            "usage": {
                "prompt_tokens": 55,
                "prompt_tokens_details": { "cached_tokens": 10 },
                "completion_tokens": 0,
                "cost": 0.00001
            }
        }),
    )]);

    let env = TestEnv::new();
    let mut child = env
        .cmd()
        .env("OPENROUTER_API_KEY", "sk-decide-test")
        .env("MU_OPENROUTER_BASE_URL", &server.base_url)
        .args([
            "decide",
            "--no-config",
            "--model",
            "openrouter/liquid/d1.2",
            "--predicate",
            "Needs a reply today?",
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
        .write_all(b"URGENT: production database is down")
        .unwrap();
    let output = child.wait_with_output().unwrap();

    assert_eq!(
        output.status.code(),
        Some(0),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(String::from_utf8_lossy(&output.stderr), "");

    let stdout: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(stdout["model"], "openrouter/liquid/d1.2");
    assert_eq!(stdout["upstream_model"], "liquid/d1.2");
    assert_eq!(stdout["answers"]["result"]["type"], "predicate");
    assert_eq!(stdout["answers"]["result"]["probability"], 0.89);
    assert!(stdout["answers"]["result"].get("confidence").is_none());
    assert_eq!(stdout["usage"]["input_tokens"], 55);
    assert_eq!(stdout["usage"]["cached_tokens"], 10);
    assert_eq!(stdout["usage"]["output_tokens"], 0);
    assert_eq!(stdout["usage"]["cost"], 0.00001);

    let reqs = server.recorded();
    assert_eq!(reqs.len(), 1);
    assert_eq!(reqs[0].path, "/decisions");
    assert_eq!(
        reqs[0].headers.get("authorization").map(String::as_str),
        Some("Bearer sk-decide-test")
    );
    let body = reqs[0].json_body();
    assert_eq!(body["model"], "liquid/d1.2");
    assert_eq!(body["state"], "URGENT: production database is down");
    assert_eq!(body["questions"]["result"]["type"], "noul");
    assert_eq!(body["questions"]["result"]["instructions"], "Needs a reply today?");
}

#[test]
fn decide_choice_variadic_with_descriptions_and_custom_name() {
    let server = MockServer::start_queue(vec![MockResponse::json(
        200,
        &json!({
            "model": "typesafe/jev-1.16",
            "answers": {
                "intent": {
                    "type": "choice",
                    "choice": "billing",
                    "probabilities": {
                        "billing": 0.85,
                        "technical": 0.10,
                        "spam": 0.05
                    },
                    "confidence": 0.78
                }
            },
            "usage": {
                "prompt_tokens": 80,
                "completion_tokens": 0
            }
        }),
    )]);

    let env = TestEnv::new();
    let output = env
        .cmd()
        .env("OPENROUTER_API_KEY", "sk-decide-test")
        .env("MU_OPENROUTER_BASE_URL", &server.base_url)
        .args([
            "decide",
            "--model",
            "openrouter/typesafe/jev-1.16",
            "--state",
            "Please refund invoice #42",
            "--name",
            "intent",
            "-q",
            "Classify the ticket",
            "--choice",
            "billing=Invoices, payments, refunds",
            "technical=Bugs and crashes",
            "spam",
        ])
        .output()
        .unwrap();

    assert_eq!(
        output.status.code(),
        Some(0),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(stdout["answers"]["intent"]["type"], "choice");
    assert_eq!(stdout["answers"]["intent"]["value"], "billing");
    assert_eq!(stdout["answers"]["intent"]["confidence"], 0.78);
    assert_eq!(stdout["answers"]["intent"]["probabilities"]["billing"], 0.85);
    assert!(stdout["usage"].get("cost").is_none());

    let req_body = server.recorded()[0].json_body();
    assert_eq!(
        req_body["questions"]["intent"]["criteria"]["billing"],
        "Invoices, payments, refunds"
    );
    assert_eq!(
        req_body["questions"]["intent"]["criteria"]["technical"],
        "Bugs and crashes"
    );
    assert_eq!(
        req_body["questions"]["intent"]["criteria"]["spam"],
        "spam"
    );
}

#[test]
fn decide_score_preserves_order_and_handles_numeric_score() {
    let server = MockServer::start_queue(vec![MockResponse::json(
        200,
        &json!({
            "model": "liquid/d1.2",
            "answers": {
                "result": {
                    "type": "score",
                    "score": 2.4,
                    "probabilities": { "low": 0.0, "medium": 0.1, "high": 0.4, "critical": 0.5 },
                    "confidence": 0.71
                }
            },
            "usage": { "prompt_tokens": 42, "completion_tokens": 0 }
        }),
    )]);

    let env = TestEnv::new();
    let output = env
        .cmd()
        .env("OPENROUTER_API_KEY", "sk-decide-test")
        .env("MU_OPENROUTER_BASE_URL", &server.base_url)
        .args([
            "decide",
            "-m",
            "openrouter/liquid/d1.2",
            "--state",
            "Checkout API throws 500 for all users",
            "-q",
            "Rate business impact",
            "--score",
            "low=Minor inconvenience",
            "medium",
            "high",
            "critical=Total outage",
        ])
        .output()
        .unwrap();

    assert_eq!(output.status.code(), Some(0));
    let stdout: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(stdout["answers"]["result"]["type"], "score");
    assert_eq!(stdout["answers"]["result"]["expected_value"], 2.4);
    assert!(stdout["answers"]["result"].get("value").is_none());

    let req_body = server.recorded()[0].json_body();
    assert_eq!(
        req_body["questions"]["result"]["criteria"],
        json!(["low: Minor inconvenience", "medium", "high", "critical: Total outage"])
    );
}

#[test]
fn decide_questions_file_and_raw_mode() {
    let raw_response = json!({
        "id": "dec-raw",
        "model": "typesafe/jev-1.16",
        "extra_vendor_field": { "kept": true },
        "answers": {
            "is_urgent": { "noul": 0.91 },
            "category": { "choice": "bug", "probabilities": { "bug": 0.9, "noise": 0.1 } }
        },
        "usage": { "prompt_tokens": 60, "completion_tokens": 0 }
    });
    let server = MockServer::start_queue(vec![MockResponse::json(200, &raw_response)]);

    let env = TestEnv::new();
    let q_path = env.cwd.join("triage.json");
    std::fs::write(
        &q_path,
        r#"{
            "is_urgent": { "type": "predicate", "instructions": "Action today?" },
            "category": { "type": "choice", "instructions": "Kind", "options": ["bug", "noise"] }
        }"#,
    )
    .unwrap();

    let output = env
        .cmd()
        .env("OPENROUTER_API_KEY", "sk-decide-test")
        .env("MU_OPENROUTER_BASE_URL", &server.base_url)
        .args([
            "decide",
            "-m",
            "openrouter/typesafe/jev-1.16",
            "--state",
            "App crashes on launch",
            "--questions",
            &format!("@{}", q_path.display()),
            "--raw",
        ])
        .output()
        .unwrap();

    assert_eq!(output.status.code(), Some(0));
    let stdout: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(stdout, raw_response);

    let req_body = server.recorded()[0].json_body();
    assert_eq!(req_body["questions"]["is_urgent"]["type"], "noul");
    assert_eq!(req_body["questions"]["category"]["criteria"]["bug"], "bug");
}

#[test]
fn decide_attaches_image_in_state_array() {
    let server = MockServer::start_queue(vec![MockResponse::json(
        200,
        &json!({
            "model": "typesafe/jev-1.16",
            "answers": { "result": { "noul": 0.95 } },
            "usage": { "prompt_tokens": 200, "completion_tokens": 0 }
        }),
    )]);

    let env = TestEnv::new();
    let img_path = env.cwd.join("shot.png");
    std::fs::write(&img_path, b"\x89PNG\r\n\x1a\n\x00\x00\x00\rIHDR").unwrap();

    let output = env
        .cmd()
        .env("OPENROUTER_API_KEY", "sk-decide-test")
        .env("MU_OPENROUTER_BASE_URL", &server.base_url)
        .args([
            "decide",
            "-m",
            "openrouter/typesafe/jev-1.16",
            "--image",
            &img_path.display().to_string(),
            "--predicate",
            "Does this show an error dialog?",
        ])
        .output()
        .unwrap();

    assert_eq!(
        output.status.code(),
        Some(0),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let req_body = server.recorded()[0].json_body();
    assert!(req_body["state"].is_array());
    assert_eq!(req_body["state"][0]["type"], "image_url");
    assert!(
        req_body["state"][0]["image_url"]["url"]
            .as_str()
            .unwrap()
            .starts_with("data:image/png;base64,")
    );
}

#[test]
fn decide_uses_default_decision_model_and_never_falls_back_to_default_model() {
    let server = MockServer::start_queue(vec![MockResponse::json(
        200,
        &json!({
            "model": "liquid/d1.2",
            "answers": { "result": { "noul": 0.7 } },
            "usage": { "prompt_tokens": 10, "completion_tokens": 0 }
        }),
    )]);

    let env = TestEnv::new();
    let cfg_dir = env.xdg_config.join("mu-harness");
    std::fs::create_dir_all(&cfg_dir).unwrap();

    // Only default_model set -> must fail with exit 2 (no fallback).
    std::fs::write(
        cfg_dir.join("config.toml"),
        "default_model = \"openrouter/openai/gpt-4.1-mini\"\n",
    )
    .unwrap();

    let fail_out = env
        .cmd()
        .env("OPENROUTER_API_KEY", "sk-decide-test")
        .env("MU_OPENROUTER_BASE_URL", &server.base_url)
        .args(["decide", "--state", "hi", "--predicate", "Urgent?"])
        .output()
        .unwrap();
    assert_eq!(fail_out.status.code(), Some(2));
    assert!(
        String::from_utf8_lossy(&fail_out.stderr).contains("default_decision_model"),
        "stderr: {}",
        String::from_utf8_lossy(&fail_out.stderr)
    );
    assert!(server.recorded().is_empty());

    // Now set default_decision_model -> succeeds.
    std::fs::write(
        cfg_dir.join("config.toml"),
        "default_model = \"openrouter/openai/gpt-4.1-mini\"\ndefault_decision_model = \"openrouter/liquid/d1.2\"\n",
    )
    .unwrap();

    let ok_out = env
        .cmd()
        .env("OPENROUTER_API_KEY", "sk-decide-test")
        .env("MU_OPENROUTER_BASE_URL", &server.base_url)
        .args(["decide", "--state", "hi", "--predicate", "Urgent?"])
        .output()
        .unwrap();
    assert_eq!(
        ok_out.status.code(),
        Some(0),
        "stderr: {}",
        String::from_utf8_lossy(&ok_out.stderr)
    );
    assert_eq!(server.recorded().len(), 1);
    assert_eq!(server.recorded()[0].json_body()["model"], "liquid/d1.2");

    // --no-config ignores default_decision_model -> exit 2.
    let no_cfg = env
        .cmd()
        .env("OPENROUTER_API_KEY", "sk-decide-test")
        .env("MU_OPENROUTER_BASE_URL", &server.base_url)
        .args([
            "decide",
            "--no-config",
            "--state",
            "hi",
            "--predicate",
            "Urgent?",
        ])
        .output()
        .unwrap();
    assert_eq!(no_cfg.status.code(), Some(2));
    assert_eq!(server.recorded().len(), 1);
}

#[test]
fn decide_validates_errors_locally_and_maps_auth_and_retries() {
    let env = TestEnv::new();

    // Non-openrouter provider -> exit 2.
    let out = env
        .cmd()
        .args([
            "decide",
            "--no-config",
            "--model",
            "copilot/gpt-5.6-luna",
            "--state",
            "hello",
            "--predicate",
            "Urgent?",
        ])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(2));

    // --choice without -q -> exit 2.
    let out = env
        .cmd()
        .args([
            "decide",
            "--no-config",
            "--model",
            "openrouter/liquid/d1.2",
            "--state",
            "hello",
            "--choice",
            "a",
            "b",
        ])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(2));

    // Duplicate labels -> exit 2.
    let out = env
        .cmd()
        .args([
            "decide",
            "--no-config",
            "--model",
            "openrouter/liquid/d1.2",
            "--state",
            "hello",
            "-q",
            "Pick",
            "--choice",
            "dup=one",
            "dup=two",
        ])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(2));

    // Reasoning suffix rejected -> exit 2.
    let out = env
        .cmd()
        .args([
            "decide",
            "--no-config",
            "--model",
            "openrouter/liquid/d1.2:low",
            "--state",
            "hello",
            "--predicate",
            "Urgent?",
        ])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(2));

    // Both --state and piped stdin -> exit 2.
    let mut child = env
        .cmd()
        .args([
            "decide",
            "--no-config",
            "--model",
            "openrouter/liquid/d1.2",
            "--state",
            "hello",
            "--predicate",
            "Urgent?",
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child.stdin.as_mut().unwrap().write_all(b"piped").unwrap();
    let out = child.wait_with_output().unwrap();
    assert_eq!(out.status.code(), Some(2));

    // HTTP 401 -> exit 3.
    let auth_server = MockServer::start_queue(vec![MockResponse::json(
        401,
        &json!({ "error": { "message": "invalid api key" } }),
    )]);
    let out = env
        .cmd()
        .env("OPENROUTER_API_KEY", "bad-key")
        .env("MU_OPENROUTER_BASE_URL", &auth_server.base_url)
        .args([
            "decide",
            "--no-config",
            "--model",
            "openrouter/liquid/d1.2",
            "--state",
            "hello",
            "--predicate",
            "Urgent?",
        ])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(3));
    assert!(String::from_utf8_lossy(&out.stderr).contains("invalid api key"));

    // HTTP 429 retries and succeeds.
    let retry_server = MockServer::start_queue(vec![
        MockResponse::json(429, &json!({ "error": { "message": "rate limited" } })),
        MockResponse::json(
            200,
            &json!({
                "model": "liquid/d1.2",
                "answers": { "result": { "noul": 0.42 } },
                "usage": { "prompt_tokens": 12, "completion_tokens": 0 }
            }),
        ),
    ]);
    let out = env
        .cmd()
        .env("OPENROUTER_API_KEY", "sk-decide-test")
        .env("MU_OPENROUTER_BASE_URL", &retry_server.base_url)
        .env("MU_RETRY_BASE_MS", "0")
        .args([
            "decide",
            "--no-config",
            "--model",
            "openrouter/liquid/d1.2",
            "--retries",
            "2",
            "--state",
            "hello",
            "--predicate",
            "Urgent?",
        ])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(0));
    assert_eq!(retry_server.recorded().len(), 2);
}
