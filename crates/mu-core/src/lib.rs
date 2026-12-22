pub mod agent;
pub mod auth;
pub mod config;
pub mod decision;
pub mod error;
pub mod events;
pub mod image;
pub mod models;
pub mod oauth_codex;
mod oauth_common;
pub mod oauth_copilot;
pub mod oauth_subscriptions;
pub mod paths;
pub mod provider;
pub mod sandbox;
pub mod session;
pub mod shell;
pub mod types;

pub use agent::{
    AgentOptions, build_system_prompt, compact_conversation, run_agent_turn,
    run_agent_turn_with_cancel, run_agent_turn_with_images,
};
pub use auth::{AuthEntry, AuthStore, ProviderAuthStatus, now_unix_secs};
pub use config::{
    Config, CustomProviderConfig, DEFAULT_BASH_TIMEOUT_SECS, DEFAULT_MAX_RETRIES,
    DEFAULT_REQUEST_TIMEOUT_SECS, TuiConfig,
};
pub use decision::{
    DecisionAnswer, DecisionOption, DecisionOutput, DecisionQuestion, DecisionRequest,
    DecisionResult, DecisionUsage, build_single_question_map, normalize_openrouter_response,
    parse_questions_json, run_decision,
};
pub use error::CoreError;
pub use events::Event;
pub use models::{
    MODELS_CACHE_TTL_SECS, ModelInfo, list_models, list_models_with_options, resolve_model_fuzzy,
};
pub use oauth_codex::{login_codex_headless, login_codex_pkce, resolve_codex_endpoint};
pub use oauth_copilot::{login_copilot, resolve_copilot_endpoint};
pub use oauth_subscriptions::{
    login_kimi_oauth, login_meta, login_xai, resolve_kimi_oauth_endpoint, resolve_meta_endpoint,
    resolve_xai_endpoint,
};
pub use provider::{
    BUILTIN_CODING_PLANS, BuiltinCodingPlanProvider, EndpointConfig, ReasoningDialect, WireKind,
    attach_opencode_session, find_builtin_coding_plan, generate_opencode_session_id,
    resolve_builtin_coding_plan_endpoint, resolve_builtin_opencode_go_endpoint,
    resolve_builtin_openrouter_endpoint,
};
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
