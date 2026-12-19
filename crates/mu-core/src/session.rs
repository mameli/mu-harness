use crate::auth::now_unix_secs;
use crate::error::CoreError;
use crate::paths;
use crate::types::{Message, Role, Usage};
use serde::{Deserialize, Serialize};
use std::fs::{self, File, OpenOptions};
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::UNIX_EPOCH;

#[cfg(unix)]
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};

static SESSION_SEQ: AtomicU64 = AtomicU64::new(1);

#[derive(Debug, Clone)]
pub struct SessionSummary {
    pub id: String,
    pub path: PathBuf,
    pub cwd: String,
    pub model: String,
    pub created_at: u64,
    pub updated_at: u64,
    pub message_count: usize,
    pub preview: String,
}

fn is_zero(v: &u64) -> bool {
    *v == 0
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum SessionRecord {
    Meta {
        id: String,
        cwd: String,
        model: String,
        created_at: u64,
    },
    Message {
        message: Message,
    },
    Compact {
        messages: Vec<Message>,
    },
    Usage {
        input_tokens: u64,
        output_tokens: u64,
        #[serde(default, skip_serializing_if = "is_zero")]
        cached_tokens: u64,
    },
}

#[derive(Debug, Clone)]
pub struct SessionHandle {
    pub id: String,
    pub path: PathBuf,
    pending_meta: Option<SessionRecord>,
}

impl SessionHandle {
    pub fn create_new(cwd: &Path, model: &str) -> Result<Self, CoreError> {
        let dir = paths::sessions_dir()?;
        let ts = now_unix_secs();
        let seq = SESSION_SEQ.fetch_add(1, Ordering::Relaxed);
        let id = format!("{ts}-{}-{seq}", std::process::id());
        let path = dir.join(format!("{id}.jsonl"));

        Ok(Self {
            id: id.clone(),
            path,
            pending_meta: Some(SessionRecord::Meta {
                id,
                cwd: cwd.to_string_lossy().to_string(),
                model: model.to_string(),
                created_at: ts,
            }),
        })
    }

    pub fn open_or_create(
        id_or_path: &str,
        cwd: &Path,
        model: &str,
    ) -> Result<(Self, Vec<Message>), CoreError> {
        let candidate = PathBuf::from(id_or_path);
        let path = if candidate.is_absolute()
            || id_or_path.contains(std::path::MAIN_SEPARATOR)
            || id_or_path.ends_with(".jsonl")
        {
            candidate
        } else {
            let dir = paths::sessions_dir()?;
            dir.join(format!("{id_or_path}.jsonl"))
        };

        let id = path
            .file_stem()
            .map(|s| s.to_string_lossy().to_string())
            .unwrap_or_else(|| id_or_path.to_string());

        if path.exists() {
            let messages = load_messages(&path)?;
            let handle = Self {
                id,
                path,
                pending_meta: None,
            };
            Ok((handle, messages))
        } else {
            let handle = Self {
                id: id.clone(),
                path,
                pending_meta: Some(SessionRecord::Meta {
                    id,
                    cwd: cwd.to_string_lossy().to_string(),
                    model: model.to_string(),
                    created_at: now_unix_secs(),
                }),
            };
            Ok((handle, Vec::new()))
        }
    }

    /// Find the most recently updated non-empty session for `cwd`.
    /// Reads only line 1 (`Meta`) + mtime to rank candidates, then loads messages
    /// only for the newest candidate (falling back if empty).
    pub fn find_latest_for_cwd(cwd: &Path) -> Result<Option<(Self, Vec<Message>)>, CoreError> {
        let dir = paths::sessions_dir()?;
        if !dir.exists() {
            return Ok(None);
        }
        let target_cwd = cwd.to_string_lossy().to_string();
        let mut candidates: Vec<(u64, u64, String, PathBuf)> = Vec::new();
        let mut line = String::new();

        for entry in fs::read_dir(&dir)? {
            let entry = entry?;
            let path = entry.path();
            if path.extension().and_then(|e| e.to_str()) != Some("jsonl") {
                continue;
            }
            let Ok(file) = File::open(&path) else {
                continue;
            };
            let mut reader = BufReader::new(file);
            line.clear();
            let Ok(n) = reader.read_line(&mut line) else {
                continue;
            };
            if n == 0 {
                continue;
            }
            let Ok(SessionRecord::Meta {
                id,
                cwd: meta_cwd,
                created_at,
                ..
            }) = serde_json::from_str::<SessionRecord>(line.trim())
            else {
                continue;
            };
            if meta_cwd != target_cwd {
                continue;
            }
            let updated_at = fs::metadata(&path)
                .ok()
                .and_then(|m| m.modified().ok())
                .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                .map(|d| d.as_secs())
                .unwrap_or(created_at);
            candidates.push((updated_at, created_at, id, path));
        }

        candidates.sort_by(|a, b| (b.0, b.1, &b.2).cmp(&(a.0, a.1, &a.2)));

        for (_, _, id, path) in candidates {
            let Ok(messages) = load_messages(&path) else {
                continue;
            };
            if messages.is_empty() {
                continue;
            }
            return Ok(Some((
                Self {
                    id,
                    path,
                    pending_meta: None,
                },
                messages,
            )));
        }

        Ok(None)
    }

    /// List non-empty sessions belonging to `cwd`, sorted newest-first.
    /// Reads only line 1 (`Meta`) to filter out other directories, then scans matching
    /// files line-by-line with `BufReader` without materializing full message histories.
    pub fn list_for_cwd(cwd: &Path) -> Result<Vec<SessionSummary>, CoreError> {
        let dir = paths::sessions_dir()?;
        if !dir.exists() {
            return Ok(Vec::new());
        }
        let target_cwd = cwd.to_string_lossy().to_string();
        let mut sessions = Vec::new();
        let mut line = String::new();

        for entry in fs::read_dir(&dir)? {
            let entry = entry?;
            let path = entry.path();
            if path.extension().and_then(|e| e.to_str()) != Some("jsonl") {
                continue;
            }
            let Ok(file) = File::open(&path) else {
                continue;
            };
            let mut reader = BufReader::new(file);

            line.clear();
            let Ok(n) = reader.read_line(&mut line) else {
                continue;
            };
            if n == 0 {
                continue;
            }
            let Ok(SessionRecord::Meta {
                id,
                cwd: meta_cwd,
                model,
                created_at,
            }) = serde_json::from_str::<SessionRecord>(line.trim())
            else {
                continue;
            };
            if meta_cwd != target_cwd {
                continue;
            }

            let mut message_count: usize = 0;
            let mut preview: Option<String> = None;

            loop {
                line.clear();
                match reader.read_line(&mut line) {
                    Ok(0) | Err(_) => break,
                    Ok(_) => {
                        let trimmed = line.trim();
                        if trimmed.is_empty() {
                            continue;
                        }
                        match serde_json::from_str::<SessionRecord>(trimmed) {
                            Ok(SessionRecord::Message { message }) => {
                                message_count += 1;
                                if preview.is_none()
                                    && message.role == Role::User
                                    && !message.content.trim().is_empty()
                                {
                                    preview = Some(summarize_preview(&message.content, 60));
                                }
                            }
                            Ok(SessionRecord::Compact { messages }) => {
                                message_count = messages.len();
                                preview = messages
                                    .iter()
                                    .find(|m| m.role == Role::User && !m.content.trim().is_empty())
                                    .map(|m| summarize_preview(&m.content, 60));
                            }
                            _ => {}
                        }
                    }
                }
            }

            if message_count == 0 {
                continue;
            }

            let updated_at = fs::metadata(&path)
                .ok()
                .and_then(|m| m.modified().ok())
                .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                .map(|d| d.as_secs())
                .unwrap_or(created_at);

            sessions.push(SessionSummary {
                id,
                path,
                cwd: meta_cwd,
                model,
                created_at,
                updated_at,
                message_count,
                preview: preview.unwrap_or_else(|| "(empty)".to_string()),
            });
        }

        sessions.sort_by(|a, b| {
            (b.updated_at, b.created_at, &b.id).cmp(&(a.updated_at, a.created_at, &a.id))
        });
        Ok(sessions)
    }

    pub fn append_messages(&mut self, messages: &[Message]) -> Result<(), CoreError> {
        if messages.is_empty() {
            return Ok(());
        }
        self.ensure_initialized()?;
        for msg in messages {
            self.append_record(&SessionRecord::Message {
                message: msg.clone(),
            })?;
        }
        Ok(())
    }

    pub fn append_compaction(&mut self, messages: &[Message]) -> Result<(), CoreError> {
        self.ensure_initialized()?;
        self.append_record(&SessionRecord::Compact {
            messages: messages.to_vec(),
        })
    }

    pub fn append_usage(&mut self, usage: &Usage) -> Result<(), CoreError> {
        self.ensure_initialized()?;
        self.append_record(&SessionRecord::Usage {
            input_tokens: usage.input_tokens,
            output_tokens: usage.output_tokens,
            cached_tokens: usage.cached_tokens,
        })
    }

    fn ensure_initialized(&mut self) -> Result<(), CoreError> {
        if let Some(meta) = self.pending_meta.take() {
            if let Some(parent) = self.path.parent()
                && !parent.as_os_str().is_empty()
            {
                fs::create_dir_all(parent)?;
            }
            self.append_record(&meta)?;
        }
        Ok(())
    }

    fn append_record(&self, record: &SessionRecord) -> Result<(), CoreError> {
        let line = serde_json::to_string(record)
            .map_err(|e| CoreError::Io(format!("failed to serialize session record: {e}")))?;
        let mut opts = OpenOptions::new();
        opts.create(true).append(true);
        #[cfg(unix)]
        opts.mode(0o600);
        let mut file = opts.open(&self.path)?;
        #[cfg(unix)]
        let _ = fs::set_permissions(&self.path, fs::Permissions::from_mode(0o600));
        writeln!(file, "{line}")?;
        Ok(())
    }
}

fn load_messages(path: &Path) -> Result<Vec<Message>, CoreError> {
    let file = File::open(path)?;
    let mut reader = BufReader::new(file);
    let mut line = String::new();
    let mut messages = Vec::new();
    loop {
        line.clear();
        let n = reader.read_line(&mut line)?;
        if n == 0 {
            break;
        }
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        match serde_json::from_str::<SessionRecord>(trimmed) {
            Ok(SessionRecord::Message { message }) => messages.push(message),
            Ok(SessionRecord::Compact {
                messages: compacted,
            }) => messages = compacted,
            _ => {}
        }
    }
    Ok(messages)
}

fn summarize_preview(text: &str, max_chars: usize) -> String {
    let one_line: String = text.split_whitespace().collect::<Vec<_>>().join(" ");
    let count = one_line.chars().count();
    if count <= max_chars {
        one_line
    } else {
        let truncated: String = one_line.chars().take(max_chars.saturating_sub(1)).collect();
        format!("{truncated}…")
    }
}
