use serde::{Deserialize, Serialize};
use serde_json::Value;

fn is_zero(v: &u64) -> bool {
    *v == 0
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Event {
    TextDelta {
        text: String,
    },
    ReasoningDelta {
        text: String,
    },
    ToolCall {
        id: String,
        name: String,
        arguments: Value,
    },
    ToolResult {
        id: String,
        exit_code: i32,
        duration_ms: u64,
        output_preview: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        spilled_path: Option<String>,
    },
    Meter {
        input_tokens: u64,
        output_tokens: u64,
        #[serde(default, skip_serializing_if = "is_zero")]
        cached_tokens: u64,
        turn: u32,
        elapsed_ms: u64,
    },
    Done {
        finish_reason: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        model: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        upstream_model: Option<String>,
    },
    Error {
        code: String,
        message: String,
    },
}
