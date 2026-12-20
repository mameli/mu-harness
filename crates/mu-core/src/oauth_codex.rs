use crate::auth::{AuthEntry, AuthStore, now_unix_secs};
use crate::error::CoreError;
use crate::provider::{EndpointConfig, ReasoningDialect, WireKind};
use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use serde::Deserialize;
use serde_json::Value;
use sha2::{Digest, Sha256};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

const CODEX_CLIENT_ID: &str = "app_EMoamEEZ73f0CkXaXp7hrann";
const DEFAULT_CODEX_AUTH_BASE: &str = "https://auth.openai.com";
const DEFAULT_CODEX_API_BASE: &str = "https://chatgpt.com/backend-api/codex";
const DEFAULT_CALLBACK_PORT: u16 = 1455;
const REFRESH_SAFETY_MARGIN_SECS: u64 = 60;

#[derive(Debug, Deserialize)]
struct OAuthTokenResponse {
    access_token: String,
    #[serde(default)]
    refresh_token: Option<String>,
    #[serde(default = "default_expires_in")]
    expires_in: u64,
}

fn default_expires_in() -> u64 {
    3600
}

fn codex_auth_base() -> String {
    std::env::var("MU_CODEX_AUTH_URL")
        .unwrap_or_else(|_| DEFAULT_CODEX_AUTH_BASE.to_string())
        .trim_end_matches('/')
        .to_string()
}

fn codex_api_base() -> String {
    std::env::var("MU_CODEX_BASE_URL")
        .unwrap_or_else(|_| DEFAULT_CODEX_API_BASE.to_string())
        .trim_end_matches('/')
        .to_string()
}

fn generate_random_b64url(bytes: usize) -> Result<String, CoreError> {
    let mut buf = vec![0u8; bytes];
    getrandom::getrandom(&mut buf)
        .map_err(|e| CoreError::Io(format!("failed to generate random bytes: {e}")))?;
    Ok(URL_SAFE_NO_PAD.encode(buf))
}

fn pkce_challenge(verifier: &str) -> String {
    let digest = Sha256::digest(verifier.as_bytes());
    URL_SAFE_NO_PAD.encode(digest)
}

fn percent_encode(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for b in input.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(b as char);
            }
            _ => {
                out.push_str(&format!("%{:02X}", b));
            }
        }
    }
    out
}

fn build_authorize_url(redirect_uri: &str, challenge: &str, state: &str) -> String {
    let base = codex_auth_base();
    format!(
        "{base}/oauth/authorize?response_type=code&client_id={}&redirect_uri={}&scope={}&code_challenge={}&code_challenge_method=S256&state={}&codex_cli_simplified_flow=true&originator=codex_cli_rs",
        percent_encode(CODEX_CLIENT_ID),
        percent_encode(redirect_uri),
        percent_encode("openid profile email offline_access"),
        percent_encode(challenge),
        percent_encode(state),
    )
}

pub async fn login_codex_pkce<F>(mut on_authorize_url: F) -> Result<(), CoreError>
where
    F: FnMut(&str),
{
    let port: u16 = std::env::var("MU_CODEX_CALLBACK_PORT")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(DEFAULT_CALLBACK_PORT);

    let listener = TcpListener::bind(("127.0.0.1", port))
        .await
        .map_err(|e| {
            CoreError::Network(format!(
                "failed to bind localhost:{port} for OAuth callback (use --device on headless hosts): {e}"
            ))
        })?;
    let actual_port = listener.local_addr()?.port();
    let redirect_uri = format!("http://localhost:{actual_port}/auth/callback");

    let verifier = generate_random_b64url(32)?;
    let challenge = pkce_challenge(&verifier);
    let state = generate_random_b64url(16)?;
    let auth_url = build_authorize_url(&redirect_uri, &challenge, &state);

    on_authorize_url(&auth_url);
    try_open_browser(&auth_url);

    let (mut socket, _) = listener
        .accept()
        .await
        .map_err(|e| CoreError::Network(format!("callback accept failed: {e}")))?;

    let mut buf = [0u8; 4096];
    let n = socket
        .read(&mut buf)
        .await
        .map_err(|e| CoreError::Network(format!("callback read failed: {e}")))?;
    let req_str = String::from_utf8_lossy(&buf[..n]);
    let req_path = req_str
        .lines()
        .next()
        .and_then(|line| line.split_whitespace().nth(1))
        .unwrap_or("");

    let (code, returned_state) = parse_callback_query(req_path)?;
    if let Some(st) = returned_state
        && st != state
    {
        let _ = write_callback_html(&mut socket, 400, "State mismatch.").await;
        return Err(CoreError::Auth("OAuth state mismatch".to_string()));
    }

    let _ = write_callback_html(
        &mut socket,
        200,
        "Signed in to mu-harness. You can close this tab.",
    )
    .await;

    exchange_codex_code(&code, &verifier, &redirect_uri).await
}

pub async fn login_codex_headless<F, R>(
    mut on_authorize_url: F,
    mut read_pasted_input: R,
) -> Result<(), CoreError>
where
    F: FnMut(&str),
    R: FnMut() -> Result<String, CoreError>,
{
    let redirect_uri = format!("http://localhost:{DEFAULT_CALLBACK_PORT}/auth/callback");
    let verifier = generate_random_b64url(32)?;
    let challenge = pkce_challenge(&verifier);
    let state = generate_random_b64url(16)?;
    let auth_url = build_authorize_url(&redirect_uri, &challenge, &state);

    on_authorize_url(&auth_url);

    let pasted = read_pasted_input()?;
    let trimmed = pasted.trim();
    if trimmed.is_empty() {
        return Err(CoreError::Auth("empty authorization code/URL".to_string()));
    }

    let code = if trimmed.contains("code=") {
        let (c, st) = parse_callback_query(trimmed)?;
        if let Some(returned_state) = st
            && returned_state != state
        {
            return Err(CoreError::Auth("OAuth state mismatch".to_string()));
        }
        c
    } else {
        trimmed.to_string()
    };

    exchange_codex_code(&code, &verifier, &redirect_uri).await
}

async fn exchange_codex_code(
    code: &str,
    verifier: &str,
    redirect_uri: &str,
) -> Result<(), CoreError> {
    let client = reqwest::Client::builder()
        .build()
        .map_err(|e| CoreError::Network(format!("failed to initialize HTTP client: {e}")))?;

    let token_url = format!("{}/oauth/token", codex_auth_base());
    let resp = client
        .post(&token_url)
        .form(&[
            ("grant_type", "authorization_code"),
            ("client_id", CODEX_CLIENT_ID),
            ("code", code),
            ("code_verifier", verifier),
            ("redirect_uri", redirect_uri),
        ])
        .send()
        .await
        .map_err(|e| CoreError::Network(format!("codex token exchange failed: {e}")))?;

    if !resp.status().is_success() {
        return Err(CoreError::Auth(format!(
            "codex token exchange rejected (HTTP {})",
            resp.status().as_u16()
        )));
    }

    let tok: OAuthTokenResponse = resp
        .json()
        .await
        .map_err(|e| CoreError::Auth(format!("invalid codex token response: {e}")))?;

    let refresh_token = tok
        .refresh_token
        .ok_or_else(|| CoreError::Auth("codex token response missing refresh_token".to_string()))?;
    let account_id = extract_chatgpt_account_id(&tok.access_token);
    let expires_at = now_unix_secs() + tok.expires_in;

    AuthStore::update(|store| {
        store.providers.insert(
            "codex".to_string(),
            AuthEntry::Oauth {
                access_token: tok.access_token,
                refresh_token,
                expires_at,
                account_id,
            },
        );
        Ok(())
    })?;

    Ok(())
}

pub async fn resolve_codex_endpoint() -> Result<EndpointConfig, CoreError> {
    let store = AuthStore::load()?;
    let now = now_unix_secs();

    if let Some(AuthEntry::Oauth {
        access_token,
        expires_at,
        account_id,
        ..
    }) = store.providers.get("codex")
        && now + REFRESH_SAFETY_MARGIN_SECS < *expires_at
    {
        return Ok(build_codex_endpoint(
            access_token.clone(),
            account_id.clone(),
        ));
    }

    // Double-checked file-locked refresh
    let guard = AuthStore::acquire_lock()?;
    let mut store = AuthStore::load()?;
    let now = now_unix_secs();

    let (refresh_token, prev_account_id) = match store.providers.get("codex") {
        Some(AuthEntry::Oauth {
            access_token,
            expires_at,
            account_id,
            ..
        }) if now + REFRESH_SAFETY_MARGIN_SECS < *expires_at => {
            return Ok(build_codex_endpoint(
                access_token.clone(),
                account_id.clone(),
            ));
        }
        Some(AuthEntry::Oauth {
            refresh_token,
            account_id,
            ..
        }) => (refresh_token.clone(), account_id.clone()),
        _ => {
            return Err(CoreError::Auth(
                "not signed in to codex (run `mu auth login codex`)".to_string(),
            ));
        }
    };

    let client = reqwest::Client::builder()
        .build()
        .map_err(|e| CoreError::Network(format!("failed to initialize HTTP client: {e}")))?;

    let token_url = format!("{}/oauth/token", codex_auth_base());
    let resp = client
        .post(&token_url)
        .form(&[
            ("grant_type", "refresh_token"),
            ("client_id", CODEX_CLIENT_ID),
            ("refresh_token", refresh_token.as_str()),
        ])
        .send()
        .await
        .map_err(|e| CoreError::Network(format!("codex token refresh failed: {e}")))?;

    if !resp.status().is_success() {
        return Err(CoreError::Auth(format!(
            "codex token refresh rejected (HTTP {}); run `mu auth login codex`",
            resp.status().as_u16()
        )));
    }

    let tok: OAuthTokenResponse = resp
        .json()
        .await
        .map_err(|e| CoreError::Auth(format!("invalid codex refresh response: {e}")))?;

    let new_refresh = tok.refresh_token.unwrap_or(refresh_token);
    let account_id = extract_chatgpt_account_id(&tok.access_token).or(prev_account_id);
    let expires_at = now_unix_secs() + tok.expires_in;

    store.providers.insert(
        "codex".to_string(),
        AuthEntry::Oauth {
            access_token: tok.access_token.clone(),
            refresh_token: new_refresh,
            expires_at,
            account_id: account_id.clone(),
        },
    );
    store.save_locked(&guard)?;

    Ok(build_codex_endpoint(tok.access_token, account_id))
}

fn build_codex_endpoint(access_token: String, account_id: Option<String>) -> EndpointConfig {
    let mut extra_headers = vec![
        ("originator".to_string(), "codex_cli_rs".to_string()),
        (
            "User-Agent".to_string(),
            format!(
                "codex_cli_rs/0.177.4 ({}; {})",
                std::env::consts::OS,
                std::env::consts::ARCH
            ),
        ),
        ("OpenAI-Beta".to_string(), "responses=experimental".to_string()),
    ];
    if let Some(aid) = account_id {
        extra_headers.push(("chatgpt-account-id".to_string(), aid));
    }

    EndpointConfig {
        provider_name: "codex".to_string(),
        base_url: codex_api_base(),
        wire: WireKind::OpenaiResponses,
        bearer_token: Some(access_token),
        extra_headers,
        is_openrouter: false,
        reasoning_dialect: ReasoningDialect::Auto,
    }
}

fn extract_chatgpt_account_id(jwt: &str) -> Option<String> {
    let payload_b64 = jwt.split('.').nth(1)?;
    let decoded = URL_SAFE_NO_PAD.decode(payload_b64).ok()?;
    let val: Value = serde_json::from_slice(&decoded).ok()?;
    val.get("https://api.openai.com/auth")
        .and_then(|v| v.get("chatgpt_account_id"))
        .and_then(Value::as_str)
        .map(String::from)
}

fn parse_callback_query(input: &str) -> Result<(String, Option<String>), CoreError> {
    let query = input.split_once('?').map(|(_, q)| q).unwrap_or(input);
    let mut code = None;
    let mut state = None;
    for pair in query.split('&') {
        if let Some((k, v)) = pair.split_once('=') {
            match k {
                "code" => code = Some(v.to_string()),
                "state" => state = Some(v.to_string()),
                _ => {}
            }
        }
    }
    let code = code.ok_or_else(|| CoreError::Auth("callback missing 'code' parameter".to_string()))?;
    Ok((code, state))
}

async fn write_callback_html(
    socket: &mut tokio::net::TcpStream,
    status: u16,
    msg: &str,
) -> std::io::Result<()> {
    let body = format!("<!doctype html><html><body><p>{msg}</p></body></html>");
    let resp = format!(
        "HTTP/1.1 {status} OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    socket.write_all(resp.as_bytes()).await?;
    socket.shutdown().await
}

fn try_open_browser(url: &str) {
    if std::env::var("MU_NO_BROWSER").ok().as_deref() == Some("1") {
        return;
    }
    #[cfg(target_os = "macos")]
    let _ = std::process::Command::new("open").arg(url).spawn();
    #[cfg(target_os = "linux")]
    let _ = std::process::Command::new("xdg-open").arg(url).spawn();
}
