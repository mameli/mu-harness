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

    pub fn parse_with_reasoning(spec: &str) -> Result<(Self, Option<ReasoningLevel>), CoreError> {
        let (base, reasoning) = Self::split_reasoning_suffix(spec);
        let model_ref = Self::parse(base)?;
        Ok((model_ref, reasoning))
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

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Message {
    pub role: Role,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub content: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tool_calls: Vec<ToolCallData>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_call_id: Option<String>,
}

impl Message {
    pub fn system(content: impl Into<String>) -> Self {
        Self {
            role: Role::System,
            content: content.into(),
            tool_calls: Vec::new(),
            tool_call_id: None,
        }
    }

    pub fn user(content: impl Into<String>) -> Self {
        Self {
            role: Role::User,
            content: content.into(),
            tool_calls: Vec::new(),
            tool_call_id: None,
        }
    }

    pub fn assistant(content: impl Into<String>, tool_calls: Vec<ToolCallData>) -> Self {
        Self {
            role: Role::Assistant,
            content: content.into(),
            tool_calls,
            tool_call_id: None,
        }
    }

    pub fn tool_result(tool_call_id: impl Into<String>, content: impl Into<String>) -> Self {
        Self {
            role: Role::Tool,
            content: content.into(),
            tool_calls: Vec::new(),
            tool_call_id: Some(tool_call_id.into()),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ToolDefinition {
    pub name: String,
    pub description: String,
    pub parameters: Value,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Usage {
    pub input_tokens: u64,
    pub output_tokens: u64,
}
