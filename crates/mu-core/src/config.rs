use crate::error::CoreError;
use crate::paths;
use crate::provider::{EndpointConfig, ReasoningDialect, WireKind};
use crate::sandbox::SandboxConfig;
use crate::types::ReasoningLevel;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

pub const DEFAULT_BASH_TIMEOUT_SECS: u64 = 60;
pub const DEFAULT_REQUEST_TIMEOUT_SECS: u64 = 120;
pub const DEFAULT_MAX_RETRIES: u32 = 2;

fn default_wire() -> WireKind {
    WireKind::OpenaiChatCompletions
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CustomProviderConfig {
    pub base_url: String,
    #[serde(default = "default_wire")]
    pub wire: WireKind,
    #[serde(default)]
    pub api_key_env: Option<String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub headers: BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "ReasoningDialect::is_default")]
    pub reasoning_dialect: ReasoningDialect,
}

fn default_true() -> bool {
    true
}

fn default_accent() -> String {
    "green".to_string()
}

fn default_prompt_symbol() -> String {
    "›".to_string()
}

fn default_placeholder() -> String {
    "Ask anything, @file, !cmd, /help…".to_string()
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TuiConfig {
    #[serde(default = "default_accent")]
    pub accent: String,
    #[serde(default = "default_prompt_symbol")]
    pub prompt_symbol: String,
    #[serde(default = "default_placeholder")]
    pub placeholder: String,
    #[serde(default = "default_true")]
    pub borders: bool,
    #[serde(default = "default_true")]
    pub show_header: bool,
    #[serde(default = "default_true")]
    pub show_git_branch: bool,
    #[serde(default = "default_true")]
    pub show_spinner: bool,
    #[serde(default = "default_true")]
    pub completions: bool,
    #[serde(default = "default_true")]
    pub footer: bool,
    #[serde(default = "default_true")]
    pub show_model: bool,
    #[serde(default = "default_true")]
    pub show_reasoning: bool,
    #[serde(default = "default_true")]
    pub show_tokens: bool,
    #[serde(default = "default_true")]
    pub show_elapsed: bool,
    #[serde(default = "default_true")]
    pub show_hints: bool,
}

impl Default for TuiConfig {
    fn default() -> Self {
        Self {
            accent: default_accent(),
            prompt_symbol: default_prompt_symbol(),
            placeholder: default_placeholder(),
            borders: true,
            show_header: true,
            show_git_branch: true,
            show_spinner: true,
            completions: true,
            footer: true,
            show_model: true,
            show_reasoning: true,
            show_tokens: true,
            show_elapsed: true,
            show_hints: true,
        }
    }
}

impl TuiConfig {
    fn is_default(&self) -> bool {
        *self == Self::default()
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Config {
    #[serde(default)]
    pub default_model: Option<String>,
    #[serde(default)]
    pub default_decision_model: Option<String>,
    #[serde(default)]
    pub default_reasoning: Option<ReasoningLevel>,
    #[serde(default)]
    pub bash_timeout_secs: Option<u64>,
    #[serde(default)]
    pub request_timeout_secs: Option<u64>,
    #[serde(default)]
    pub max_retries: Option<u32>,
    #[serde(default)]
    pub max_turns: Option<u32>,
    #[serde(default)]
    pub max_tokens: Option<u32>,
    #[serde(default)]
    pub temperature: Option<f64>,
    #[serde(default, skip_serializing_if = "SandboxConfig::is_default")]
    pub sandbox: SandboxConfig,
    #[serde(default, skip_serializing_if = "TuiConfig::is_default")]
    pub tui: TuiConfig,
    #[serde(default)]
    pub aliases: BTreeMap<String, String>,
    #[serde(default)]
    pub providers: BTreeMap<String, CustomProviderConfig>,
}

impl Config {
    pub fn load() -> Result<Self, CoreError> {
        let path = paths::config_file_path()?;
        if !path.exists() {
            return Ok(Self::default());
        }
        let raw = std::fs::read_to_string(&path)
            .map_err(|e| CoreError::Usage(format!("failed to read config.toml: {e}")))?;
        toml::from_str(&raw).map_err(|e| {
            let msg = e.message().replace('\n', " ");
            CoreError::Usage(format!("invalid config.toml: {msg}"))
        })
    }

    pub fn bash_timeout_secs(&self) -> u64 {
        self.bash_timeout_secs.unwrap_or(DEFAULT_BASH_TIMEOUT_SECS)
    }

    pub fn request_timeout_secs(&self) -> u64 {
        self.request_timeout_secs
            .unwrap_or(DEFAULT_REQUEST_TIMEOUT_SECS)
    }

    pub fn max_retries(&self) -> u32 {
        self.max_retries.unwrap_or(DEFAULT_MAX_RETRIES)
    }

    /// Resolve a model alias from `[aliases]` if present.
    /// Preserves any trailing `:<reasoning>` suffix provided by the caller,
    /// overriding an alias's own suffix if both are present.
    pub fn resolve_model_alias(&self, spec: &str) -> String {
        let trimmed = spec.trim();
        if let Some(target) = self.aliases.get(trimmed) {
            return target.clone();
        }
        let (base, suffix) = crate::types::ModelRef::split_reasoning_suffix(trimmed);
        if let Some(level) = suffix
            && let Some(target) = self.aliases.get(base)
        {
            let (target_base, _) = crate::types::ModelRef::split_reasoning_suffix(target);
            return format!(
                "{target_base}:{}",
                format!("{level:?}").to_ascii_lowercase()
            );
        }
        trimmed.to_string()
    }

    pub fn save_default_model(&mut self, model: &str) -> Result<(), CoreError> {
        self.default_model = Some(model.to_string());
        let dir = paths::config_dir()?;
        std::fs::create_dir_all(&dir)?;
        let path = paths::config_file_path()?;
        let rendered = toml::to_string_pretty(self)
            .map_err(|e| CoreError::Io(format!("failed to serialize config.toml: {e}")))?;
        std::fs::write(&path, rendered)?;
        Ok(())
    }

    pub fn resolve_custom_provider(
        &self,
        name: &str,
        stored_api_key: Option<String>,
    ) -> Result<Option<EndpointConfig>, CoreError> {
        let Some(p) = self.providers.get(name) else {
            return Ok(None);
        };

        let bearer_token = if let Some(key) = stored_api_key {
            Some(key)
        } else if let Some(env_name) = &p.api_key_env {
            let val = std::env::var(env_name)
                .ok()
                .filter(|s| !s.trim().is_empty())
                .ok_or_else(|| {
                    CoreError::Auth(format!(
                        "missing API key for provider '{name}' (set {env_name} or sign in)"
                    ))
                })?;
            Some(val)
        } else {
            None
        };

        let extra_headers = p.headers.iter().map(|(k, v)| (k.clone(), v.clone())).collect();
        Ok(Some(EndpointConfig {
            provider_name: name.to_string(),
            base_url: p.base_url.clone(),
            wire: p.wire,
            bearer_token,
            extra_headers,
            is_openrouter: p.base_url.contains("openrouter.ai"),
            reasoning_dialect: p.reasoning_dialect,
        }))
    }
}
