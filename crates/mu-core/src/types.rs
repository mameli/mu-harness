use crate::error::CoreError;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::str::FromStr;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ReasoningLevel {
    Off,
    Low,
    Medium,
    High,
}

impl ReasoningLevel {
    pub fn as_wire_effort(self) -> &'static str {
        match self {
            ReasoningLevel::Off => "none",
            ReasoningLevel::Low => "low",
            ReasoningLevel::Medium => "medium",
            ReasoningLevel::High => "high",
        }
    }

    pub fn next_in_cycle(current: Option<Self>) -> Option<Self> {
        match current {
            None => Some(Self::Off),
            Some(Self::Off) => Some(Self::Low),
            Some(Self::Low) => Some(Self::Medium),
            Some(Self::Medium) => Some(Self::High),
            Some(Self::High) => None,
        }
    }
}

impl FromStr for ReasoningLevel {
    type Err = CoreError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.trim().to_ascii_lowercase().as_str() {
            "off" | "none" => Ok(ReasoningLevel::Off),
            "low" => Ok(ReasoningLevel::Low),
            "medium" => Ok(ReasoningLevel::Medium),
            "high" => Ok(ReasoningLevel::High),
            other => Err(CoreError::Usage(format!(
                "invalid reasoning level '{other}' (expected off, low, medium, or high)"
            ))),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModelRef {
    pub provider: String,
    pub model: String,
}

impl ModelRef {
    pub fn parse(spec: &str) -> Result<Self, CoreError> {
        let trimmed = spec.trim();
        let Some((provider, model)) = trimmed.split_once('/') else {
            return Err(CoreError::Usage(format!(
                "invalid model '{spec}' (expected <provider>/<model>)"
            )));
        };
        if provider.is_empty() || model.is_empty() {
            return Err(CoreError::Usage(format!(
                "invalid model '{spec}' (expected <provider>/<model>)"
            )));
        }
        Ok(Self {
            provider: provider.to_string(),
            model: model.to_string(),
        })
    }

    /// Split an optional trailing `:<reasoning>` suffix (only when the suffix is a valid
    /// reasoning level: `off`, `none`, `low`, `medium`, `high`).
    pub fn split_reasoning_suffix(spec: &str) -> (&str, Option<ReasoningLevel>) {
        let trimmed = spec.trim();
        if let Some((base, suffix)) = trimmed.rsplit_once(':')
            && !base.is_empty()
            && let Ok(level) = ReasoningLevel::from_str(suffix)
        {
            return (base, Some(level));
        }
        (trimmed, None)
    }

    pub fn display(&self) -> String {
        format!("{}/{}", self.provider, self.model)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Role {
    System,
    User,
    Assistant,
    Tool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ToolCallData {
    pub id: String,
    pub name: String,
    pub arguments: Value,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ImageAttachment {
    pub mime_type: String,
    pub data_url: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Message {
    pub role: Role,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub content: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub images: Vec<ImageAttachment>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tool_calls: Vec<ToolCallData>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_call_id: Option<String>,
    /// Turn-scoped reasoning text returned by thinking models (e.g. DeepSeek/OpenRouter).
    /// Intentionally skipped during session serialization and cleared on every new user turn.
    #[serde(skip)]
    pub reasoning_content: Option<String>,
}

impl Message {
    pub fn system(content: impl Into<String>) -> Self {
        Self {
            role: Role::System,
            content: content.into(),
            images: Vec::new(),
            tool_calls: Vec::new(),
            tool_call_id: None,
            reasoning_content: None,
        }
    }

    pub fn user(content: impl Into<String>) -> Self {
        Self {
            role: Role::User,
            content: content.into(),
            images: Vec::new(),
            tool_calls: Vec::new(),
            tool_call_id: None,
            reasoning_content: None,
        }
    }

    pub fn user_with_images(content: impl Into<String>, images: Vec<ImageAttachment>) -> Self {
        Self {
            role: Role::User,
            content: content.into(),
            images,
            tool_calls: Vec::new(),
            tool_call_id: None,
            reasoning_content: None,
        }
    }

    pub fn assistant(content: impl Into<String>, tool_calls: Vec<ToolCallData>) -> Self {
        Self {
            role: Role::Assistant,
            content: content.into(),
            images: Vec::new(),
            tool_calls,
            tool_call_id: None,
            reasoning_content: None,
        }
    }

    pub fn with_reasoning_content(mut self, reasoning_content: Option<String>) -> Self {
        self.reasoning_content = reasoning_content.filter(|s| !s.is_empty());
        self
    }

    pub fn tool_result(tool_call_id: impl Into<String>, content: impl Into<String>) -> Self {
        Self {
            role: Role::Tool,
            content: content.into(),
            images: Vec::new(),
            tool_calls: Vec::new(),
            tool_call_id: Some(tool_call_id.into()),
            reasoning_content: None,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ToolDefinition {
    pub name: String,
    pub description: String,
    pub parameters: Value,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct JsonSchemaFormat {
    pub name: String,
    pub schema: Value,
    #[serde(default = "default_strict")]
    pub strict: bool,
}

fn default_strict() -> bool {
    true
}

impl JsonSchemaFormat {
    /// Parse either a raw JSON Schema object or a wrapper object `{ name, schema, strict? }`.
    pub fn from_json_value(val: Value) -> Result<Self, CoreError> {
        let Some(obj) = val.as_object() else {
            return Err(CoreError::Usage(
                "json schema must be a JSON object".to_string(),
            ));
        };
        if let (Some(name), Some(schema)) = (
            obj.get("name").and_then(Value::as_str),
            obj.get("schema").filter(|v| v.is_object()),
        ) && !name.trim().is_empty()
        {
            let strict = obj.get("strict").and_then(Value::as_bool).unwrap_or(true);
            return Ok(Self {
                name: name.trim().to_string(),
                schema: schema.clone(),
                strict,
            });
        }
        Ok(Self {
            name: "response".to_string(),
            schema: val,
            strict: true,
        })
    }
}

fn is_zero(v: &u64) -> bool {
    *v == 0
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Usage {
    pub input_tokens: u64,
    pub output_tokens: u64,
    #[serde(default, skip_serializing_if = "is_zero")]
    pub cached_tokens: u64,
}
