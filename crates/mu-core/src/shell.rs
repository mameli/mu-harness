use crate::types::ToolDefinition;
use serde_json::json;
use std::path::Path;
use std::process::Stdio;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};
use tokio::io::AsyncReadExt;
use tokio::process::Command;

pub const SPILL_THRESHOLD_BYTES: usize = 32 * 1024;
const PREVIEW_HALF_BYTES: usize = 8 * 1024;
static SPILL_SEQ: AtomicU64 = AtomicU64::new(1);

#[derive(Debug, Clone)]
pub struct BashResult {
    pub exit_code: i32,
    pub duration_ms: u64,
    pub output_for_model: String,
    pub output_preview: String,
    pub spilled_path: Option<String>,
    pub timed_out: bool,
}

pub fn bash_tool_definition() -> ToolDefinition {
    ToolDefinition {
        name: "bash".to_string(),
        description: "Run a shell command in the current working directory using bash -c. Each call is stateless (cd and exported env vars do not persist across calls).".to_string(),
        parameters: json!({
            "type": "object",
            "properties": {
                "command": {
                    "type": "string",
                    "description": "Shell command to execute"
                },
                "timeout_secs": {
                    "type": "integer",
                    "description": "Optional timeout in seconds (overrides default)"
                }
            },
            "required": ["command"]
        }),
    }
}

pub async fn run_bash(command: &str, cwd: &Path, timeout_secs: u64) -> BashResult {
    let started = Instant::now();
    let mut cmd = Command::new("bash");
    cmd.arg("-c")
        .arg(command)
        .current_dir(cwd)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);

    #[cfg(unix)]
    cmd.process_group(0);

    let mut child = match cmd.spawn() {
        Ok(c) => c,
        Err(e) => {
            let msg = format!("failed to spawn bash: {e}");
            return BashResult {
                exit_code: 127,
                duration_ms: started.elapsed().as_millis() as u64,
                output_for_model: msg.clone(),
                output_preview: msg,
                spilled_path: None,
                timed_out: false,
            };
        }
    };

    let child_pid = child.id();
    let mut stdout_pipe = child.stdout.take();
    let mut stderr_pipe = child.stderr.take();

    let stdout_task = tokio::spawn(async move {
        let mut buf = Vec::new();
        if let Some(ref mut out) = stdout_pipe {
            let _ = out.read_to_end(&mut buf).await;
        }
        buf
    });
    let stderr_task = tokio::spawn(async move {
        let mut buf = Vec::new();
        if let Some(ref mut err) = stderr_pipe {
            let _ = err.read_to_end(&mut buf).await;
        }
        buf
    });

    let wait_res = tokio::time::timeout(Duration::from_secs(timeout_secs.max(1)), child.wait()).await;

    let (exit_code, timed_out) = match wait_res {
        Ok(Ok(status)) => (status.code().unwrap_or(-1), false),
        Ok(Err(_)) => (-1, false),
        Err(_) => {
            if let Some(pid) = child_pid {
                kill_process_group(pid);
            }
            let _ = child.kill().await;
            let _ = child.wait().await;
            (124, true)
        }
    };

    let stdout_bytes = stdout_task.await.unwrap_or_default();
    let stderr_bytes = stderr_task.await.unwrap_or_default();
    let duration_ms = started.elapsed().as_millis() as u64;

    let mut combined = String::new();
    let stdout_str = String::from_utf8_lossy(&stdout_bytes);
    let stderr_str = String::from_utf8_lossy(&stderr_bytes);

    if !stdout_str.is_empty() {
        combined.push_str(&stdout_str);
    }
    if !stderr_str.is_empty() {
        if !combined.is_empty() && !combined.ends_with('\n') {
            combined.push('\n');
        }
        combined.push_str("[stderr]\n");
        combined.push_str(&stderr_str);
    }
    if timed_out {
        if !combined.is_empty() && !combined.ends_with('\n') {
            combined.push('\n');
        }
        combined.push_str(&format!("[timed out after {timeout_secs}s]"));
    }

    let (output_for_model, spilled_path) = truncate_or_spill(&combined);
    let output_preview = make_short_preview(&output_for_model, 240);

    BashResult {
        exit_code,
        duration_ms,
        output_for_model,
        output_preview,
        spilled_path,
        timed_out,
    }
}

fn kill_process_group(pid: u32) {
    #[cfg(unix)]
    unsafe {
        libc::kill(-(pid as i32), libc::SIGKILL);
    }
    #[cfg(not(unix))]
    let _ = pid;
}

fn truncate_or_spill(full: &str) -> (String, Option<String>) {
    if full.len() <= SPILL_THRESHOLD_BYTES {
        return (full.to_string(), None);
    }

    let seq = SPILL_SEQ.fetch_add(1, Ordering::Relaxed);
    let ts = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0);
    let spill_path = std::env::temp_dir().join(format!(
        "mu-out-{}-{}-{}.log",
        ts,
        std::process::id(),
        seq
    ));

    let spilled_str = match std::fs::write(&spill_path, full) {
        Ok(()) => Some(spill_path.to_string_lossy().to_string()),
        Err(_) => None,
    };

    let head = floor_char_boundary(full, PREVIEW_HALF_BYTES);
    let tail_start = ceil_char_boundary(full, full.len().saturating_sub(PREVIEW_HALF_BYTES));
    let tail = &full[tail_start..];

    let notice = match &spilled_str {
        Some(p) => format!(
            "\n... [output truncated ({} bytes total); full output saved to {p}] ...\n",
            full.len()
        ),
        None => format!(
            "\n... [output truncated ({} bytes total)] ...\n",
            full.len()
        ),
    };

    (format!("{head}{notice}{tail}"), spilled_str)
}

fn floor_char_boundary(s: &str, max_bytes: usize) -> &str {
    let mut end = max_bytes.min(s.len());
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    &s[..end]
}

fn ceil_char_boundary(s: &str, min_bytes: usize) -> usize {
    let mut idx = min_bytes.min(s.len());
    while idx < s.len() && !s.is_char_boundary(idx) {
        idx += 1;
    }
    idx
}

fn make_short_preview(s: &str, max_chars: usize) -> String {
    let one_line: String = s.split_whitespace().collect::<Vec<_>>().join(" ");
    if one_line.chars().count() <= max_chars {
        one_line
    } else {
        let mut out: String = one_line.chars().take(max_chars).collect();
        out.push_str("...");
        out
    }
}
