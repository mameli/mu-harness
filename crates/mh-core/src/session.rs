use crate::auth::now_unix_secs;
use crate::error::CoreError;
use crate::paths;
use crate::types::{Message, Usage};
use serde::{Deserialize, Serialize};
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

static SESSION_SEQ: AtomicU64 = AtomicU64::new(1);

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
    Usage {
        input_tokens: u64,
        output_tokens: u64,
    },
}

#[derive(Debug, Clone)]
pub struct SessionHandle {
    pub id: String,
    pub path: PathBuf,
}

impl SessionHandle {
    pub fn create_new(cwd: &Path, model: &str) -> Result<Self, CoreError> {
        let dir = paths::sessions_dir()?;
        fs::create_dir_all(&dir)?;

        let ts = now_unix_secs();
        let seq = SESSION_SEQ.fetch_add(1, Ordering::Relaxed);
        let id = format!("{ts}-{}-{seq}", std::process::id());
        let path = dir.join(format!("{id}.jsonl"));

        let handle = Self { id: id.clone(), path };
        handle.append_record(&SessionRecord::Meta {
            id,
            cwd: cwd.to_string_lossy().to_string(),
            model: model.to_string(),
            created_at: ts,
        })?;
        Ok(handle)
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
            if let Some(parent) = candidate.parent()
                && !parent.as_os_str().is_empty()
            {
                fs::create_dir_all(parent)?;
            }
            candidate
        } else {
            let dir = paths::sessions_dir()?;
            fs::create_dir_all(&dir)?;
            dir.join(format!("{id_or_path}.jsonl"))
        };

        let id = path
            .file_stem()
            .map(|s| s.to_string_lossy().to_string())
            .unwrap_or_else(|| id_or_path.to_string());

        let handle = Self {
            id: id.clone(),
            path: path.clone(),
        };

        if path.exists() {
            let messages = load_messages(&path)?;
            Ok((handle, messages))
        } else {
            handle.append_record(&SessionRecord::Meta {
                id,
                cwd: cwd.to_string_lossy().to_string(),
                model: model.to_string(),
                created_at: now_unix_secs(),
            })?;
            Ok((handle, Vec::new()))
        }
    }

    pub fn find_latest_for_cwd(cwd: &Path) -> Result<Option<(Self, Vec<Message>)>, CoreError> {
        let dir = paths::sessions_dir()?;
        if !dir.exists() {
            return Ok(None);
        }
        let target_cwd = cwd.to_string_lossy().to_string();
        let mut best: Option<(u64, PathBuf, String)> = None;

        for entry in fs::read_dir(&dir)? {
            let entry = entry?;
            let path = entry.path();
            if path.extension().and_then(|e| e.to_str()) != Some("jsonl") {
                continue;
            }
            let Ok(raw) = fs::read_to_string(&path) else {
                continue;
            };
            let Some(first_line) = raw.lines().next() else {
                continue;
            };
            let Ok(SessionRecord::Meta {
                id,
                cwd: meta_cwd,
                created_at,
                ..
            }) = serde_json::from_str::<SessionRecord>(first_line)
            else {
                continue;
            };
            if meta_cwd == target_cwd {
                let replace = best
                    .as_ref()
                    .is_none_or(|(best_ts, best_path, _)| (created_at, &path) > (*best_ts, best_path));
                if replace {
                    best = Some((created_at, path, id));
                }
            }
        }

        if let Some((_, path, id)) = best {
            let messages = load_messages(&path)?;
            Ok(Some((Self { id, path }, messages)))
        } else {
            Ok(None)
        }
    }

    pub fn append_messages(&self, messages: &[Message]) -> Result<(), CoreError> {
        for msg in messages {
            self.append_record(&SessionRecord::Message {
                message: msg.clone(),
            })?;
        }
        Ok(())
    }

    pub fn append_usage(&self, usage: &Usage) -> Result<(), CoreError> {
        self.append_record(&SessionRecord::Usage {
            input_tokens: usage.input_tokens,
            output_tokens: usage.output_tokens,
        })
    }

    fn append_record(&self, record: &SessionRecord) -> Result<(), CoreError> {
        let line = serde_json::to_string(record)
            .map_err(|e| CoreError::Io(format!("failed to serialize session record: {e}")))?;
        let mut file = OpenOptions::new()
            .create(true)
            .append(true)
            .open(&self.path)?;
        writeln!(file, "{line}")?;
        Ok(())
    }
}

fn load_messages(path: &Path) -> Result<Vec<Message>, CoreError> {
    let raw = fs::read_to_string(path)?;
    let mut messages = Vec::new();
    for line in raw.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        if let Ok(SessionRecord::Message { message }) = serde_json::from_str::<SessionRecord>(trimmed)
        {
            messages.push(message);
        }
    }
    Ok(messages)
}
