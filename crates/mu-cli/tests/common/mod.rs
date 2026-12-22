#![allow(dead_code)]

use serde_json::Value;
use std::collections::HashMap;
use std::path::PathBuf;
use std::process::Command;
use std::sync::{Arc, Mutex};
use tempfile::TempDir;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

#[derive(Debug, Clone)]
pub struct RecordedRequest {
    pub method: String,
    pub path: String,
    pub headers: HashMap<String, String>,
    pub body: String,
}

impl RecordedRequest {
    pub fn json_body(&self) -> Value {
        serde_json::from_str(&self.body).expect("request body should be valid JSON")
    }
}

#[derive(Debug, Clone)]
pub struct MockResponse {
    pub status: u16,
    pub content_type: String,
    pub body: String,
    pub delay_ms: u64,
}

impl MockResponse {
    pub fn sse(events: &[&str]) -> Self {
        let mut body = String::new();
        for ev in events {
            body.push_str("data: ");
            body.push_str(ev);
            body.push_str("\n\n");
        }
        body.push_str("data: [DONE]\n\n");
        Self {
            status: 200,
            content_type: "text/event-stream".to_string(),
            body,
            delay_ms: 0,
        }
    }

    pub fn json(status: u16, value: &Value) -> Self {
        Self {
            status,
            content_type: "application/json".to_string(),
            body: value.to_string(),
            delay_ms: 0,
        }
    }

    pub fn with_delay_ms(mut self, delay_ms: u64) -> Self {
        self.delay_ms = delay_ms;
        self
    }
}

type Handler = Arc<dyn Fn(&RecordedRequest) -> MockResponse + Send + Sync>;

pub struct MockServer {
    pub base_url: String,
    pub requests: Arc<Mutex<Vec<RecordedRequest>>>,
}

impl MockServer {
    pub fn start_queue(responses: Vec<MockResponse>) -> Self {
        let queue = Arc::new(Mutex::new(std::collections::VecDeque::from(responses)));
        Self::start_fn(move |_req| {
            queue
                .lock()
                .unwrap()
                .pop_front()
                .unwrap_or_else(|| MockResponse::json(500, &serde_json::json!({"error": {"message": "no mock response left"}})))
        })
    }

    pub fn start_fn<F>(handler: F) -> Self
    where
        F: Fn(&RecordedRequest) -> MockResponse + Send + Sync + 'static,
    {
        let requests = Arc::new(Mutex::new(Vec::new()));
        let reqs_clone = Arc::clone(&requests);
        let handler: Handler = Arc::new(handler);
        let (addr_tx, addr_rx) = std::sync::mpsc::channel();

        std::thread::spawn(move || {
            let rt = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap();
            rt.block_on(async move {
                let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
                let addr = listener.local_addr().unwrap();
                let _ = addr_tx.send(addr);
                loop {
                    let Ok((mut socket, _)) = listener.accept().await else {
                        break;
                    };
                    let reqs = Arc::clone(&reqs_clone);
                    let handler = Arc::clone(&handler);
                    tokio::spawn(async move {
                        if let Some(req) = read_http_request(&mut socket).await {
                            let resp = handler(&req);
                            reqs.lock().unwrap().push(req);
                            if resp.delay_ms > 0 {
                                tokio::time::sleep(std::time::Duration::from_millis(resp.delay_ms))
                                    .await;
                            }
                            let status_text = match resp.status {
                                200 => "OK",
                                400 => "Bad Request",
                                401 => "Unauthorized",
                                403 => "Forbidden",
                                404 => "Not Found",
                                429 => "Too Many Requests",
                                _ => "Error",
                            };
                            let raw = format!(
                                "HTTP/1.1 {} {}\r\nContent-Type: {}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                                resp.status,
                                status_text,
                                resp.content_type,
                                resp.body.len(),
                                resp.body
                            );
                            let _ = socket.write_all(raw.as_bytes()).await;
                            let _ = socket.shutdown().await;
                        }
                    });
                }
            });
        });

        let addr = addr_rx.recv().unwrap();
        Self {
            base_url: format!("http://{addr}"),
            requests,
        }
    }

    pub fn recorded(&self) -> Vec<RecordedRequest> {
        self.requests.lock().unwrap().clone()
    }
}

async fn read_http_request(socket: &mut tokio::net::TcpStream) -> Option<RecordedRequest> {
    let mut buf = Vec::new();
    let mut tmp = [0u8; 4096];
    let header_end;
    loop {
        let n = socket.read(&mut tmp).await.ok()?;
        if n == 0 {
            return None;
        }
        buf.extend_from_slice(&tmp[..n]);
        if let Some(pos) = find_header_end(&buf) {
            header_end = pos;
            break;
        }
    }

    let header_str = String::from_utf8_lossy(&buf[..header_end]).to_string();
    let mut lines = header_str.split("\r\n");
    let request_line = lines.next()?;
    let mut parts = request_line.split_whitespace();
    let method = parts.next()?.to_string();
    let path = parts.next()?.to_string();

    let mut headers = HashMap::new();
    for line in lines {
        if let Some((k, v)) = line.split_once(':') {
            headers.insert(k.trim().to_ascii_lowercase(), v.trim().to_string());
        }
    }

    let content_len: usize = headers
        .get("content-length")
        .and_then(|v| v.parse().ok())
        .unwrap_or(0);

    let mut body_bytes = buf[header_end + 4..].to_vec();
    while body_bytes.len() < content_len {
        let n = socket.read(&mut tmp).await.ok()?;
        if n == 0 {
            break;
        }
        body_bytes.extend_from_slice(&tmp[..n]);
    }
    body_bytes.truncate(content_len);

    Some(RecordedRequest {
        method,
        path,
        headers,
        body: String::from_utf8_lossy(&body_bytes).to_string(),
    })
}

fn find_header_end(buf: &[u8]) -> Option<usize> {
    buf.windows(4).position(|w| w == b"\r\n\r\n")
}

pub struct TestEnv {
    _root: TempDir,
    pub home: PathBuf,
    pub xdg_config: PathBuf,
    pub xdg_data: PathBuf,
    pub xdg_cache: PathBuf,
    pub cwd: PathBuf,
}

impl TestEnv {
    pub fn new() -> Self {
        let root = TempDir::new().unwrap();
        let home = root.path().join("home");
        let xdg_config = root.path().join("config");
        let xdg_data = root.path().join("data");
        let xdg_cache = root.path().join("cache");
        let cwd = root.path().join("cwd");
        std::fs::create_dir_all(&home).unwrap();
        std::fs::create_dir_all(&xdg_config).unwrap();
        std::fs::create_dir_all(&xdg_data).unwrap();
        std::fs::create_dir_all(&xdg_cache).unwrap();
        std::fs::create_dir_all(&cwd).unwrap();
        Self {
            _root: root,
            home,
            xdg_config,
            xdg_data,
            xdg_cache,
            cwd,
        }
    }

    pub fn cmd(&self) -> Command {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_mu"));
        cmd.current_dir(&self.cwd)
            .stdin(std::process::Stdio::null())
            .env("HOME", &self.home)
            .env("XDG_CONFIG_HOME", &self.xdg_config)
            .env("XDG_DATA_HOME", &self.xdg_data)
            .env("XDG_CACHE_HOME", &self.xdg_cache)
            .env_remove("OPENROUTER_API_KEY")
            .env_remove("OPENCODE_API_KEY")
            .env_remove("OPENAI_API_KEY")
            .env_remove("GITHUB_TOKEN")
            .env_remove("XAI_API_KEY")
            .env_remove("META_API_KEY")
            .env_remove("ZAI_API_KEY")
            .env_remove("MINIMAX_API_KEY")
            .env_remove("KIMI_API_KEY")
            .env_remove("MU_OPENROUTER_BASE_URL")
            .env_remove("MU_OPENCODE_GO_BASE_URL")
            .env_remove("MU_XAI_BASE_URL")
            .env_remove("MU_XAI_AUTH_URL")
            .env_remove("MU_META_BASE_URL")
            .env_remove("MU_META_AUTH_URL")
            .env_remove("MU_KIMI_BASE_URL")
            .env_remove("MU_KIMI_AUTH_URL")
            .env_remove("MU_ZAI_BASE_URL")
            .env_remove("MU_MINIMAX_BASE_URL");
        cmd
    }
}
