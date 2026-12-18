use crate::types::ToolDefinition;
use serde_json::json;
use std::collections::VecDeque;
use std::fs::File;
use std::io::{BufWriter, Write};
use std::path::Path;
use std::process::Stdio;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};
use tokio::io::AsyncReadExt;
use tokio::process::Command;

pub const SPILL_THRESHOLD_BYTES: usize = 32 * 1024;
const PREVIEW_HALF_BYTES: usize = 8 * 1024;
const READ_CHUNK_BYTES: usize = 8 * 1024;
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

struct BoundedSpillBuffer {
    inline: Vec<u8>,
    head: Vec<u8>,
    tail: VecDeque<u8>,
    spill_file: Option<BufWriter<File>>,
    spill_path: Option<String>,
    spilled: bool,
    total_bytes: usize,
    last_byte: Option<u8>,
}

impl BoundedSpillBuffer {
    fn new() -> Self {
        Self {
            inline: Vec::new(),
            head: Vec::new(),
            tail: VecDeque::new(),
            spill_file: None,
            spill_path: None,
            spilled: false,
            total_bytes: 0,
            last_byte: None,
        }
    }

    fn is_empty(&self) -> bool {
        self.total_bytes == 0
    }

    fn ends_with_newline(&self) -> bool {
        self.last_byte == Some(b'\n')
    }

    fn push(&mut self, chunk: &[u8]) {
        if chunk.is_empty() {
            return;
        }
        self.last_byte = chunk.last().copied();

        if !self.spilled && self.total_bytes + chunk.len() <= SPILL_THRESHOLD_BYTES {
            self.inline.extend_from_slice(chunk);
            self.total_bytes += chunk.len();
            return;
        }

        if !self.spilled {
            self.transition_to_spill();
        }

        if let Some(ref mut writer) = self.spill_file {
            let _ = writer.write_all(chunk);
        }

        if self.head.len() < PREVIEW_HALF_BYTES {
            let need = (PREVIEW_HALF_BYTES - self.head.len()).min(chunk.len());
            self.head.extend_from_slice(&chunk[..need]);
        }

        if chunk.len() >= PREVIEW_HALF_BYTES {
            self.tail.clear();
            self.tail
                .extend(&chunk[chunk.len() - PREVIEW_HALF_BYTES..]);
        } else {
            let overflow = (self.tail.len() + chunk.len()).saturating_sub(PREVIEW_HALF_BYTES);
            if overflow > 0 {
                self.tail.drain(..overflow);
            }
            self.tail.extend(chunk);
        }

        self.total_bytes += chunk.len();
    }

    fn transition_to_spill(&mut self) {
        self.spilled = true;

        let seq = SPILL_SEQ.fetch_add(1, Ordering::Relaxed);
        let ts = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_millis())
            .unwrap_or(0);
        let path = std::env::temp_dir().join(format!(
            "mu-out-{}-{}-{}.log",
            ts,
            std::process::id(),
            seq
        ));

        if let Ok(file) = File::create(&path) {
            let mut writer = BufWriter::new(file);
            if writer.write_all(&self.inline).is_ok() {
                self.spill_path = Some(path.to_string_lossy().to_string());
                self.spill_file = Some(writer);
            }
        }

        let head_len = self.inline.len().min(PREVIEW_HALF_BYTES);
        self.head = self.inline[..head_len].to_vec();

        let tail_start = self.inline.len().saturating_sub(PREVIEW_HALF_BYTES);
        self.tail = VecDeque::with_capacity(PREVIEW_HALF_BYTES);
        self.tail.extend(&self.inline[tail_start..]);

        // Release inline buffer memory immediately.
        self.inline = Vec::new();
    }

    fn finish(mut self) -> (String, Option<String>) {
        if !self.spilled {
            let text = String::from_utf8_lossy(&self.inline).into_owned();
            return (text, None);
        }

        if let Some(ref mut writer) = self.spill_file {
            let _ = writer.flush();
        }
        drop(self.spill_file.take());

        let head_str = utf8_prefix_lossy(&self.head);
        let tail_bytes: Vec<u8> = self.tail.into_iter().collect();
        let tail_str = utf8_suffix_lossy(&tail_bytes);

        let notice = match &self.spill_path {
            Some(p) => format!(
                "\n... [output truncated ({} bytes total); full output saved to {p}] ...\n",
                self.total_bytes
            ),
            None => format!(
                "\n... [output truncated ({} bytes total)] ...\n",
                self.total_bytes
            ),
        };

        (format!("{head_str}{notice}{tail_str}"), self.spill_path)
    }
}

fn utf8_prefix_lossy(bytes: &[u8]) -> String {
    match std::str::from_utf8(bytes) {
        Ok(s) => s.to_string(),
        Err(e) if e.error_len().is_none() => {
            // Incomplete multibyte sequence at the cut boundary: trim trailing partial bytes.
            String::from_utf8_lossy(&bytes[..e.valid_up_to()]).into_owned()
        }
        Err(_) => String::from_utf8_lossy(bytes).into_owned(),
    }
}

fn utf8_suffix_lossy(bytes: &[u8]) -> String {
    // Skip at most 3 leading UTF-8 continuation bytes (0b10xxxxxx) at the cut boundary.
    let mut start = 0;
    while start < bytes.len() && start < 3 && (bytes[start] & 0b1100_0000) == 0b1000_0000 {
        start += 1;
    }
    String::from_utf8_lossy(&bytes[start..]).into_owned()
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

    let (tx, mut rx) = tokio::sync::mpsc::channel::<(bool, Vec<u8>)>(16);

    let tx_out = tx.clone();
    let stdout_task = tokio::spawn(async move {
        if let Some(ref mut out) = stdout_pipe {
            let mut buf = vec![0u8; READ_CHUNK_BYTES];
            loop {
                match out.read(&mut buf).await {
                    Ok(0) | Err(_) => break,
                    Ok(n) => {
                        if tx_out.send((false, buf[..n].to_vec())).await.is_err() {
                            break;
                        }
                    }
                }
            }
        }
    });

    let tx_err = tx;
    let stderr_task = tokio::spawn(async move {
        if let Some(ref mut err) = stderr_pipe {
            let mut buf = vec![0u8; READ_CHUNK_BYTES];
            loop {
                match err.read(&mut buf).await {
                    Ok(0) | Err(_) => break,
                    Ok(n) => {
                        if tx_err.send((true, buf[..n].to_vec())).await.is_err() {
                            break;
                        }
                    }
                }
            }
        }
    });

    let collector_task = tokio::spawn(async move {
        let mut collector = BoundedSpillBuffer::new();
        let mut saw_stderr = false;
        while let Some((is_stderr, chunk)) = rx.recv().await {
            if is_stderr && !saw_stderr {
                saw_stderr = true;
                if !collector.is_empty() && !collector.ends_with_newline() {
                    collector.push(b"\n");
                }
                collector.push(b"[stderr]\n");
            }
            collector.push(&chunk);
        }
        collector
    });

    let wait_res =
        tokio::time::timeout(Duration::from_secs(timeout_secs.max(1)), child.wait()).await;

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

    let _ = stdout_task.await;
    let _ = stderr_task.await;
    let mut collector = collector_task
        .await
        .unwrap_or_else(|_| BoundedSpillBuffer::new());
    let duration_ms = started.elapsed().as_millis() as u64;

    if timed_out {
        if !collector.is_empty() && !collector.ends_with_newline() {
            collector.push(b"\n");
        }
        let msg = format!("[timed out after {timeout_secs}s]");
        collector.push(msg.as_bytes());
    }

    let (output_for_model, spilled_path) = collector.finish();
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
