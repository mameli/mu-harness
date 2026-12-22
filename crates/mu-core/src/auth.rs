use crate::error::CoreError;
use crate::paths;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::path::PathBuf;

#[cfg(unix)]
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum AuthEntry {
    ApiKey {
        api_key: String,
    },
    Oauth {
        access_token: String,
        refresh_token: String,
        expires_at: u64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        account_id: Option<String>,
    },
    OauthCopilot {
        github_token: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        copilot_token: Option<String>,
        #[serde(default)]
        copilot_expires_at: u64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        api_base_url: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        enterprise_domain: Option<String>,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AuthStore {
    pub version: u32,
    #[serde(default)]
    pub providers: BTreeMap<String, AuthEntry>,
}

impl Default for AuthStore {
    fn default() -> Self {
        Self {
            version: 1,
            providers: BTreeMap::new(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProviderAuthStatus {
    pub provider: String,
    pub signed_in: bool,
    pub auth_type: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub expires_at: Option<u64>,
}

pub struct AuthLockGuard {
    _file: File,
}

impl AuthStore {
    pub fn load() -> Result<Self, CoreError> {
        let path = paths::auth_file_path()?;
        Self::load_from(&path)
    }

    fn load_from(path: &PathBuf) -> Result<Self, CoreError> {
        if !path.exists() {
            return Ok(Self::default());
        }
        let raw = fs::read_to_string(path)
            .map_err(|e| CoreError::Auth(format!("failed to read auth.json: {e}")))?;
        serde_json::from_str(&raw)
            .map_err(|e| CoreError::Auth(format!("invalid auth.json: {e}")))
    }

    pub fn acquire_lock() -> Result<AuthLockGuard, CoreError> {
        let dir = paths::config_dir()?;
        fs::create_dir_all(&dir)?;
        let lock_path = dir.join("auth.json.lock");
        let file = OpenOptions::new()
            .create(true)
            .read(true)
            .write(true)
            .open(&lock_path)?;
        file.lock()
            .map_err(|e| CoreError::Io(format!("failed to lock auth.json.lock: {e}")))?;
        Ok(AuthLockGuard { _file: file })
    }

    pub fn save_locked(&self, _guard: &AuthLockGuard) -> Result<(), CoreError> {
        let dir = paths::config_dir()?;
        fs::create_dir_all(&dir)?;
        let path = paths::auth_file_path()?;
        let tmp_path = dir.join(format!("auth.json.tmp.{}", std::process::id()));

        let data = serde_json::to_string_pretty(self)
            .map_err(|e| CoreError::Io(format!("failed to serialize auth.json: {e}")))?;

        let mut opts = OpenOptions::new();
        opts.create(true).write(true).truncate(true);
        #[cfg(unix)]
        opts.mode(0o600);

        let mut tmp_file = opts.open(&tmp_path)?;
        tmp_file.write_all(data.as_bytes())?;
        tmp_file.sync_all()?;
        drop(tmp_file);

        #[cfg(unix)]
        fs::set_permissions(&tmp_path, fs::Permissions::from_mode(0o600))?;

        fs::rename(&tmp_path, &path)?;
        Ok(())
    }

    pub fn update<F, R>(f: F) -> Result<R, CoreError>
    where
        F: FnOnce(&mut AuthStore) -> Result<R, CoreError>,
    {
        let guard = Self::acquire_lock()?;
        let mut store = Self::load()?;
        let res = f(&mut store)?;
        store.save_locked(&guard)?;
        Ok(res)
    }

    pub fn get_api_key(&self, provider: &str) -> Option<String> {
        match self.providers.get(provider) {
            Some(AuthEntry::ApiKey { api_key }) if !api_key.trim().is_empty() => {
                Some(api_key.clone())
            }
            _ => None,
        }
    }

    pub fn set_api_key(&mut self, provider: impl Into<String>, api_key: impl Into<String>) {
        self.providers.insert(
            provider.into(),
            AuthEntry::ApiKey {
                api_key: api_key.into(),
            },
        );
    }

    pub fn remove(&mut self, provider: &str) -> bool {
        self.providers.remove(provider).is_some()
    }

    pub fn status_list(&self) -> Vec<ProviderAuthStatus> {
        let mut seen = BTreeMap::new();
        for builtin in [
            "codex",
            "copilot",
            "xai",
            "meta",
            "openrouter",
            "opencode-go",
            "zai",
            "minimax",
            "kimi",
        ] {
            let (signed_in, auth_type, expires_at) = match self.providers.get(builtin) {
                Some(AuthEntry::Oauth { expires_at, .. }) => {
                    (true, "oauth".to_string(), Some(*expires_at))
                }
                Some(AuthEntry::OauthCopilot {
                    copilot_expires_at, ..
                }) => (
                    true,
                    "oauth_copilot".to_string(),
                    if *copilot_expires_at > 0 {
                        Some(*copilot_expires_at)
                    } else {
                        None
                    },
                ),
                Some(AuthEntry::ApiKey { .. }) => (true, "api_key".to_string(), None),
                None => {
                    let env_name = match builtin {
                        "openrouter" => Some("OPENROUTER_API_KEY"),
                        "opencode-go" => Some("OPENCODE_API_KEY"),
                        other => crate::provider::find_builtin_coding_plan(other)
                            .map(|spec| spec.api_key_env),
                    };
                    if let Some(env_var) = env_name
                        && std::env::var(env_var)
                            .ok()
                            .is_some_and(|v| !v.trim().is_empty())
                    {
                        (true, "env_api_key".to_string(), None)
                    } else {
                        let expected = match builtin {
                            "codex" | "xai" | "meta" => "oauth",
                            "copilot" => "oauth_copilot",
                            _ => "api_key",
                        };
                        (false, expected.to_string(), None)
                    }
                }
            };
            seen.insert(
                builtin.to_string(),
                ProviderAuthStatus {
                    provider: builtin.to_string(),
                    signed_in,
                    auth_type,
                    expires_at,
                },
            );
        }

        for (name, entry) in &self.providers {
            if seen.contains_key(name) {
                continue;
            }
            let (auth_type, expires_at) = match entry {
                AuthEntry::ApiKey { .. } => ("api_key".to_string(), None),
                AuthEntry::Oauth { expires_at, .. } => ("oauth".to_string(), Some(*expires_at)),
                AuthEntry::OauthCopilot {
                    copilot_expires_at, ..
                } => ("oauth_copilot".to_string(), Some(*copilot_expires_at)),
            };
            seen.insert(
                name.clone(),
                ProviderAuthStatus {
                    provider: name.clone(),
                    signed_in: true,
                    auth_type,
                    expires_at,
                },
            );
        }

        seen.into_values().collect()
    }
}

pub fn now_unix_secs() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}
