pub mod agent;
pub mod auth;
pub mod config;
pub mod error;
pub mod events;
pub mod image;
pub mod models;
pub mod oauth_codex;
pub mod oauth_copilot;
pub mod paths;
pub mod provider;
pub mod sandbox;
pub mod session;
pub mod shell;
pub mod types;

pub use agent::{AgentOptions, build_system_prompt, compact_conversation, run_agent_turn};
pub use auth::{AuthEntry, AuthStore, ProviderAuthStatus, now_unix_secs};
pub use config::{
    Config, CustomProviderConfig, DEFAULT_BASH_TIMEOUT_SECS, DEFAULT_MAX_RETRIES,
    DEFAULT_REQUEST_TIMEOUT_SECS, TuiConfig,
};
pub use error::CoreError;
pub use events::Event;
pub use models::{ModelInfo, list_models, resolve_model_fuzzy};
pub use oauth_codex::{login_codex_headless, login_codex_pkce, resolve_codex_endpoint};
pub use oauth_copilot::{login_copilot, resolve_copilot_endpoint};
pub use provider::{EndpointConfig, WireKind, resolve_builtin_openrouter_endpoint};
pub use sandbox::{SandboxConfig, SandboxMode, SandboxPolicy, SandboxSession};
pub use session::{SessionHandle, SessionRecord, SessionSummary};
pub use shell::{
    BashResult, SPILL_THRESHOLD_BYTES, bash_tool_definition, run_bash, run_bash_with_sandbox,
};
pub use image::{LoadedImage, MAX_IMAGE_BYTES, load_image_for_model, view_image_tool_definition};
pub use types::{
    ImageAttachment, JsonSchemaFormat, Message, ModelRef, ReasoningLevel, Role, ToolCallData,
    ToolDefinition, Usage,
};
