use crate::sandbox::SandboxSession;
use crate::types::ToolDefinition;
use serde_json::json;
use std::collections::VecDeque;
use std::fs::{File, OpenOptions};
use std::io::{BufReader, BufWriter, Read, Write};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};
use tokio::io::AsyncReadExt;

#[cfg(unix)]
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};

pub const SPILL_THRESHOLD_BYTES: usize = 32 * 1024;
const PREVIEW_HALF_BYTES: usize = 8 * 1024;
const READ_CHUNK_BYTES: usize = 64 * 1024;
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
    spill_dir: PathBuf,
    max_output_bytes: Option<usize>,
    capped: bool,
    spilled: bool,
    total_bytes: usize,
    last_byte: Option<u8>,
}

impl BoundedSpillBuffer {
    fn new(spill_dir: PathBuf, max_output_bytes: Option<usize>) -> Self {
        Self {
            inline: Vec::new(),
            head: Vec::new(),
            tail: VecDeque::new(),
            spill_file: None,
            spill_path: None,
            spill_dir,
            max_output_bytes,
            capped: false,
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
        let chunk = if let Some(limit) = self.max_output_bytes {
            if self.total_bytes >= limit {
                self.capped = true;
                return;
            }
            let remaining = limit - self.total_bytes;
            if chunk.len() > remaining {
                self.capped = true;
                &chunk[..remaining]
            } else {
                chunk
            }
        } else {
            chunk
        };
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

    fn append_buffer(&mut self, mut other: BoundedSpillBuffer) {
        if other.is_empty() {
            return;
        }
        if !other.spilled {
            self.push(&other.inline);
            return;
        }
        if let Some(ref mut writer) = other.spill_file {
            let _ = writer.flush();
        }
        drop(other.spill_file.take());
        if let Some(path) = other.spill_path.take() {
            if let Ok(file) = File::open(&path) {
                let mut reader = BufReader::new(file);
                let mut buf = vec![0u8; READ_CHUNK_BYTES];
                loop {
                    match reader.read(&mut buf) {
                        Ok(0) | Err(_) => break,
                        Ok(n) => self.push(&buf[..n]),
                    }
                }
            } else {
                self.append_in_memory_preview(other);
            }
            let _ = std::fs::remove_file(&path);
        } else {
            self.append_in_memory_preview(other);
        }
    }

    fn append_in_memory_preview(&mut self, other: BoundedSpillBuffer) {
        let head = utf8_prefix_lossy(&other.head);
        let tail_bytes: Vec<u8> = other.tail.into_iter().collect();
        let tail = utf8_suffix_lossy(&tail_bytes);
        let notice = format!(
            "\n... [output truncated ({} bytes total; spill file unavailable)] ...\n",
            other.total_bytes
        );
        self.push(head.as_bytes());
        self.push(notice.as_bytes());
        self.push(tail.as_bytes());
    }

    fn transition_to_spill(&mut self) {
        self.spilled = true;

        let seq = SPILL_SEQ.fetch_add(1, Ordering::Relaxed);
        let ts = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_millis())
            .unwrap_or(0);
        let path = self.spill_dir.join(format!(
            "mu-out-{}-{}-{}.log",
            ts,
            std::process::id(),
            seq
        ));

        let mut opts = OpenOptions::new();
        opts.create(true).write(true).truncate(true);
        #[cfg(unix)]
        opts.mode(0o600);

        if let Ok(file) = opts.open(&path) {
            #[cfg(unix)]
            let _ = std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600));
            let mut writer = BufWriter::with_capacity(READ_CHUNK_BYTES, file);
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

        self.inline = Vec::new();
    }

    fn finish(mut self) -> (String, Option<String>) {
        let cap_suffix = if self.capped {
            format!(
                "\n[output capped at {} bytes by sandbox policy]",
                self.max_output_bytes.unwrap_or(self.total_bytes)
            )
        } else {
            String::new()
        };

        if !self.spilled {
            let mut text = String::from_utf8_lossy(&self.inline).into_owned();
            text.push_str(&cap_suffix);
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

        (format!("{head_str}{notice}{tail_str}{cap_suffix}"), self.spill_path)
    }
}

fn utf8_prefix_lossy(bytes: &[u8]) -> String {
    match std::str::from_utf8(bytes) {
        Ok(s) => s.to_string(),
        Err(e) if e.error_len().is_none() => {
            String::from_utf8_lossy(&bytes[..e.valid_up_to()]).into_owned()
        }
        Err(_) => String::from_utf8_lossy(bytes).into_owned(),
    }
}

fn utf8_suffix_lossy(bytes: &[u8]) -> String {
    let mut start = 0;
    while start < bytes.len() && start < 3 && (bytes[start] & 0b1100_0000) == 0b1000_0000 {
        start += 1;
    }
    String::from_utf8_lossy(&bytes[start..]).into_owned()
}

async fn drain_pipe<R: AsyncReadExt + Unpin>(
    mut pipe: Option<R>,
    spill_dir: PathBuf,
    max_output_bytes: Option<usize>,
) -> BoundedSpillBuffer {
    let mut collector = BoundedSpillBuffer::new(spill_dir, max_output_bytes);
    if let Some(ref mut reader) = pipe {
        let mut buf = vec![0u8; READ_CHUNK_BYTES];
        loop {
            match reader.read(&mut buf).await {
                Ok(0) | Err(_) => break,
                Ok(n) => collector.push(&buf[..n]),
            }
        }
    }
    collector
}

pub async fn run_bash(command: &str, cwd: &Path, timeout_secs: u64) -> BashResult {
    let sandbox = SandboxSession::unrestricted(cwd);
    run_bash_with_sandbox(command, cwd, timeout_secs, &sandbox).await
}

pub async fn run_bash_with_sandbox(
    command: &str,
    cwd: &Path,
    timeout_secs: u64,
    sandbox: &SandboxSession,
) -> BashResult {
    let started = Instant::now();
    let mut cmd = match sandbox.build_bash_command(command, cwd) {
        Ok(c) => c,
        Err(e) => {
            let msg = format!("sandbox error: {e}");
            return BashResult {
                exit_code: 126,
                duration_ms: started.elapsed().as_millis() as u64,
                output_for_model: msg.clone(),
                output_preview: msg,
                spilled_path: None,
                timed_out: false,
            };
        }
    };
    cmd.stdin(Stdio::null())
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

    let spill_dir = sandbox
        .temp_dir()
        .map(Path::to_path_buf)
        .unwrap_or_else(std::env::temp_dir);
    let max_output_bytes = sandbox.policy().max_output_bytes;

    let child_pid = child.id();
    let mut stdout_task = tokio::spawn(drain_pipe(
        child.stdout.take(),
        spill_dir.clone(),
        max_output_bytes,
    ));
    let mut stderr_task = tokio::spawn(drain_pipe(
        child.stderr.take(),
        spill_dir.clone(),
        max_output_bytes,
    ));

    let deadline = tokio::time::Instant::now() + Duration::from_secs(timeout_secs.max(1));

    let (exit_code, timed_out, mut out_buf, err_buf) = match tokio::time::timeout_at(
        deadline,
        async {
            let status = child.wait().await;
            let out_buf = (&mut stdout_task)
                .await
                .unwrap_or_else(|_| BoundedSpillBuffer::new(spill_dir.clone(), max_output_bytes));
            let err_buf = (&mut stderr_task)
                .await
                .unwrap_or_else(|_| BoundedSpillBuffer::new(spill_dir.clone(), max_output_bytes));
            (status, out_buf, err_buf)
        },
    )
    .await
    {
        Ok((Ok(status), out_buf, err_buf)) => {
            (status.code().unwrap_or(-1), false, out_buf, err_buf)
        }
        Ok((Err(_), out_buf, err_buf)) => (-1, false, out_buf, err_buf),
        Err(_) => {
            if let Some(pid) = child_pid {
                kill_process_group(pid);
            }
            let _ = child.kill().await;
            let _ = child.wait().await;

            // Killing the process group closes inherited pipe FDs; bound the final drain
            // in case a grandchild detached into a separate process group.
            let drain_limit = Duration::from_millis(200);
            let out_buf = match tokio::time::timeout(drain_limit, &mut stdout_task).await {
                Ok(Ok(buf)) => buf,
                _ => {
                    stdout_task.abort();
                    BoundedSpillBuffer::new(spill_dir.clone(), max_output_bytes)
                }
            };
            let err_buf = match tokio::time::timeout(drain_limit, &mut stderr_task).await {
                Ok(Ok(buf)) => buf,
                _ => {
                    stderr_task.abort();
                    BoundedSpillBuffer::new(spill_dir.clone(), max_output_bytes)
                }
            };
            (124, true, out_buf, err_buf)
        }
    };

    let duration_ms = started.elapsed().as_millis() as u64;

    if !err_buf.is_empty() {
        if !out_buf.is_empty() && !out_buf.ends_with_newline() {
            out_buf.push(b"\n");
        }
        out_buf.push(b"[stderr]\n");
        out_buf.append_buffer(err_buf);
    }

    if timed_out {
        if !out_buf.is_empty() && !out_buf.ends_with_newline() {
            out_buf.push(b"\n");
        }
        let msg = format!("[timed out after {timeout_secs}s]");
        out_buf.push(msg.as_bytes());
    }

    let (output_for_model, spilled_path) = out_buf.finish();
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
