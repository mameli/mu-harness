use crate::error::CoreError;
use crate::provider::chat_completions::extract_error_message;
use crate::provider::{AttemptError, EndpointConfig, is_retryable_status, parse_retry_after, retry_backoff};
use crate::types::ImageAttachment;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use std::collections::{BTreeMap, HashSet};
use std::sync::OnceLock;
use std::time::Duration;

const CONNECT_TIMEOUT_SECS: u64 = 15;

fn shared_http_client() -> Result<&'static reqwest::Client, CoreError> {
    static CLIENT: OnceLock<Result<reqwest::Client, String>> = OnceLock::new();
    CLIENT
        .get_or_init(|| {
            reqwest::Client::builder()
                .connect_timeout(Duration::from_secs(CONNECT_TIMEOUT_SECS))
                .build()
                .map_err(|e| format!("failed to initialize HTTP client: {e}"))
        })
        .as_ref()
        .map_err(|e| CoreError::Network(e.clone()))
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DecisionOption {
    pub label: String,
    pub description: Option<String>,
}

impl DecisionOption {
    /// Parse `"label"` or `"label=description"` (splitting on the first `=`).
    pub fn parse(raw: &str) -> Result<Self, CoreError> {
        let trimmed = raw.trim();
        let (label_raw, desc_raw) = match trimmed.split_once('=') {
            Some((l, d)) => (l.trim(), Some(d.trim())),
            None => (trimmed, None),
        };
        if label_raw.is_empty() {
            return Err(CoreError::Usage(format!(
                "invalid empty option/level label in '{raw}'"
            )));
        }
        let description = desc_raw.filter(|d| !d.is_empty()).map(ToString::to_string);
        Ok(Self {
            label: label_raw.to_string(),
            description,
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DecisionQuestion {
    Predicate {
        instructions: String,
        true_criteria: Option<String>,
        false_criteria: Option<String>,
    },
    Choice {
        instructions: String,
        options: Vec<DecisionOption>,
    },
    Score {
        instructions: String,
        levels: Vec<DecisionOption>,
    },
}

impl DecisionQuestion {
    pub fn predicate(instructions: impl Into<String>) -> Result<Self, CoreError> {
        let instructions = instructions.into().trim().to_string();
        if instructions.is_empty() {
            return Err(CoreError::Usage(
                "--predicate text must not be empty".to_string(),
            ));
        }
        Ok(Self::Predicate {
            instructions,
            true_criteria: None,
            false_criteria: None,
        })
    }

    pub fn choice(
        instructions: impl Into<String>,
        raw_options: &[String],
    ) -> Result<Self, CoreError> {
        let instructions = instructions.into().trim().to_string();
        if instructions.is_empty() {
            return Err(CoreError::Usage(
                "--question text must not be empty".to_string(),
            ));
        }
        let options = parse_distinct_options(raw_options, "choice option")?;
        Ok(Self::Choice {
            instructions,
            options,
        })
    }

    pub fn score(
        instructions: impl Into<String>,
        raw_levels: &[String],
    ) -> Result<Self, CoreError> {
        let instructions = instructions.into().trim().to_string();
        if instructions.is_empty() {
            return Err(CoreError::Usage(
                "--question text must not be empty".to_string(),
            ));
        }
        let levels = parse_distinct_options(raw_levels, "score level")?;
        Ok(Self::Score {
            instructions,
            levels,
        })
    }

    fn to_openrouter_json(&self) -> Value {
        match self {
            Self::Predicate {
                instructions,
                true_criteria,
                false_criteria,
            } => {
                let mut obj = Map::new();
                obj.insert("type".to_string(), json!("noul"));
                obj.insert("instructions".to_string(), json!(instructions));
                if true_criteria.is_some() || false_criteria.is_some() {
                    let mut criteria = Map::new();
                    if let Some(t) = true_criteria {
                        criteria.insert("true".to_string(), json!(t));
                    }
                    if let Some(f) = false_criteria {
                        criteria.insert("false".to_string(), json!(f));
                    }
                    obj.insert("criteria".to_string(), Value::Object(criteria));
                }
                Value::Object(obj)
            }
            Self::Choice {
                instructions,
                options,
            } => {
                let mut criteria = Map::new();
                for opt in options {
                    let desc = opt.description.as_deref().unwrap_or(&opt.label);
                    criteria.insert(opt.label.clone(), json!(desc));
                }
                json!({
                    "type": "choice",
                    "instructions": instructions,
                    "criteria": Value::Object(criteria),
                })
            }
            Self::Score {
                instructions,
                levels,
            } => {
                let level_strings: Vec<String> = levels
                    .iter()
                    .map(|l| match &l.description {
                        Some(d) => format!("{}: {d}", l.label),
                        None => l.label.clone(),
                    })
                    .collect();
                json!({
                    "type": "score",
                    "instructions": instructions,
                    "criteria": level_strings,
                })
            }
        }
    }
}

fn parse_distinct_options(raw_items: &[String], kind: &str) -> Result<Vec<DecisionOption>, CoreError> {
    if raw_items.len() < 2 {
        return Err(CoreError::Usage(format!(
            "at least 2 {kind}s are required"
        )));
    }
    let mut seen = HashSet::with_capacity(raw_items.len());
    let mut out = Vec::with_capacity(raw_items.len());
    for raw in raw_items {
        let opt = DecisionOption::parse(raw)?;
        if !seen.insert(opt.label.clone()) {
            return Err(CoreError::Usage(format!(
                "duplicate {kind} label '{}'",
                opt.label
            )));
        }
        out.push(opt);
    }
    Ok(out)
}

/// Parse and validate a `--questions` JSON payload (either friendly or OpenRouter native schema)
/// into a map ready for OpenRouter's `POST /api/v1/decisions`.
pub fn parse_questions_json(raw: &str) -> Result<BTreeMap<String, Value>, CoreError> {
    let val: Value = serde_json::from_str(raw)
        .map_err(|e| CoreError::Usage(format!("invalid --questions JSON: {e}")))?;
    let Some(map) = val.as_object() else {
        return Err(CoreError::Usage(
            "--questions JSON must be an object mapping question names to definitions".to_string(),
        ));
    };
    if map.is_empty() {
        return Err(CoreError::Usage(
            "--questions JSON must define at least one question".to_string(),
        ));
    }

    let mut out = BTreeMap::new();
    for (name, spec) in map {
        if name.trim().is_empty() {
            return Err(CoreError::Usage(
                "--questions contains an empty question name".to_string(),
            ));
        }
        let Some(obj) = spec.as_object() else {
            return Err(CoreError::Usage(format!(
                "question '{name}' must be a JSON object"
            )));
        };
        let qtype = obj
            .get("type")
            .and_then(Value::as_str)
            .map(str::trim)
            .ok_or_else(|| {
                CoreError::Usage(format!("question '{name}' is missing string field 'type'"))
            })?;
        let instructions = obj
            .get("instructions")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| {
                CoreError::Usage(format!(
                    "question '{name}' is missing non-empty string field 'instructions'"
                ))
            })?;

        let question = match qtype {
            "predicate" | "noul" => {
                let criteria = obj.get("criteria").and_then(Value::as_object);
                let true_criteria = criteria
                    .and_then(|c| c.get("true"))
                    .and_then(Value::as_str)
                    .map(ToString::to_string);
                let false_criteria = criteria
                    .and_then(|c| c.get("false"))
                    .and_then(Value::as_str)
                    .map(ToString::to_string);
                DecisionQuestion::Predicate {
                    instructions: instructions.to_string(),
                    true_criteria,
                    false_criteria,
                }
                .to_openrouter_json()
            }
            "choice" => {
                let options = parse_choice_options_from_json(name, obj)?;
                DecisionQuestion::Choice {
                    instructions: instructions.to_string(),
                    options,
                }
                .to_openrouter_json()
            }
            "score" => {
                let levels = parse_score_levels_from_json(name, obj)?;
                DecisionQuestion::Score {
                    instructions: instructions.to_string(),
                    levels,
                }
                .to_openrouter_json()
            }
            other => {
                return Err(CoreError::Usage(format!(
                    "question '{name}' has unsupported type '{other}' (expected predicate, noul, choice, or score)"
                )));
            }
        };
        out.insert(name.clone(), question);
    }
    Ok(out)
}

fn parse_choice_options_from_json(
    name: &str,
    obj: &Map<String, Value>,
) -> Result<Vec<DecisionOption>, CoreError> {
    if let Some(opts_val) = obj.get("options") {
        return parse_option_list_or_map(name, opts_val, "options");
    }
    if let Some(criteria) = obj.get("criteria") {
        if let Some(cmap) = criteria.as_object() {
            if let Some(nested) = cmap.get("options") {
                return parse_option_list_or_map(name, nested, "criteria.options");
            }
            return parse_option_map(name, cmap, "criteria");
        }
        return Err(CoreError::Usage(format!(
            "question '{name}' field 'criteria' must be an object"
        )));
    }
    Err(CoreError::Usage(format!(
        "choice question '{name}' requires 'options' or 'criteria'"
    )))
}

fn parse_score_levels_from_json(
    name: &str,
    obj: &Map<String, Value>,
) -> Result<Vec<DecisionOption>, CoreError> {
    if let Some(levels_val) = obj.get("levels") {
        return parse_option_list_or_map(name, levels_val, "levels");
    }
    if let Some(criteria) = obj.get("criteria") {
        if criteria.is_array() {
            return parse_option_list_or_map(name, criteria, "criteria");
        }
        if let Some(cmap) = criteria.as_object() {
            if let Some(nested) = cmap.get("levels") {
                return parse_option_list_or_map(name, nested, "criteria.levels");
            }
            return Err(CoreError::Usage(format!(
                "score question '{name}' field 'criteria' must be an array of levels"
            )));
        }
        return Err(CoreError::Usage(format!(
            "question '{name}' field 'criteria' must be an array or object"
        )));
    }
    Err(CoreError::Usage(format!(
        "score question '{name}' requires 'levels' or 'criteria.levels'"
    )))
}

fn parse_option_list_or_map(
    name: &str,
    val: &Value,
    field: &str,
) -> Result<Vec<DecisionOption>, CoreError> {
    if let Some(arr) = val.as_array() {
        let mut seen = HashSet::with_capacity(arr.len());
        let mut out = Vec::with_capacity(arr.len());
        for item in arr {
            let opt = if let Some(s) = item.as_str() {
                let label = s.trim();
                if label.is_empty() {
                    return Err(CoreError::Usage(format!(
                        "question '{name}' has an empty entry in '{field}'"
                    )));
                }
                DecisionOption {
                    label: label.to_string(),
                    description: None,
                }
            } else if let Some(item_obj) = item.as_object() {
                let label = item_obj
                    .get("value")
                    .or_else(|| item_obj.get("label"))
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .ok_or_else(|| {
                        CoreError::Usage(format!(
                            "question '{name}' entry in '{field}' requires non-empty 'value' or 'label'"
                        ))
                    })?;
                let description = item_obj
                    .get("description")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(ToString::to_string);
                DecisionOption {
                    label: label.to_string(),
                    description,
                }
            } else {
                return Err(CoreError::Usage(format!(
                    "question '{name}' entries in '{field}' must be strings or objects"
                )));
            };
            if !seen.insert(opt.label.clone()) {
                return Err(CoreError::Usage(format!(
                    "question '{name}' has duplicate entry '{}' in '{field}'",
                    opt.label
                )));
            }
            out.push(opt);
        }
        if out.len() < 2 {
            return Err(CoreError::Usage(format!(
                "question '{name}' requires at least 2 entries in '{field}'"
            )));
        }
        return Ok(out);
    }
    if let Some(map) = val.as_object() {
        return parse_option_map(name, map, field);
    }
    Err(CoreError::Usage(format!(
        "question '{name}' field '{field}' must be an array or object"
    )))
}

fn parse_option_map(
    name: &str,
    map: &Map<String, Value>,
    field: &str,
) -> Result<Vec<DecisionOption>, CoreError> {
    if map.len() < 2 {
        return Err(CoreError::Usage(format!(
            "question '{name}' requires at least 2 entries in '{field}'"
        )));
    }
    let mut out = Vec::with_capacity(map.len());
    for (k, v) in map {
        let label = k.trim();
        if label.is_empty() {
            return Err(CoreError::Usage(format!(
                "question '{name}' has an empty key in '{field}'"
            )));
        }
        let description = v
            .as_str()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string);
        out.push(DecisionOption {
            label: label.to_string(),
            description,
        });
    }
    Ok(out)
}

pub fn build_single_question_map(
    name: &str,
    question: &DecisionQuestion,
) -> Result<BTreeMap<String, Value>, CoreError> {
    let trimmed = name.trim();
    if trimmed.is_empty() {
        return Err(CoreError::Usage("--name must not be empty".to_string()));
    }
    let mut map = BTreeMap::new();
    map.insert(trimmed.to_string(), question.to_openrouter_json());
    Ok(map)
}

#[derive(Debug, Clone)]
pub struct DecisionRequest<'a> {
    pub model: &'a str,
    pub state_text: Option<&'a str>,
    pub images: &'a [ImageAttachment],
    pub questions: &'a BTreeMap<String, Value>,
    pub request_timeout: Duration,
    pub max_retries: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct DecisionOutput {
    pub model: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub upstream_model: Option<String>,
    pub answers: BTreeMap<String, DecisionAnswer>,
    pub usage: DecisionUsage,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum DecisionAnswer {
    Predicate {
        probability: f64,
        #[serde(skip_serializing_if = "Option::is_none")]
        confidence: Option<f64>,
    },
    Choice {
        value: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        probabilities: Option<BTreeMap<String, f64>>,
        #[serde(skip_serializing_if = "Option::is_none")]
        confidence: Option<f64>,
    },
    Score {
        #[serde(skip_serializing_if = "Option::is_none")]
        value: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        expected_value: Option<f64>,
        #[serde(skip_serializing_if = "Option::is_none")]
        probabilities: Option<BTreeMap<String, f64>>,
        #[serde(skip_serializing_if = "Option::is_none")]
        legend: Option<BTreeMap<String, String>>,
        #[serde(skip_serializing_if = "Option::is_none")]
        confidence: Option<f64>,
    },
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct DecisionUsage {
    pub input_tokens: u64,
    pub cached_tokens: u64,
    pub output_tokens: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cost: Option<f64>,
}

#[derive(Debug, Clone)]
pub struct DecisionResult {
    pub output: DecisionOutput,
    pub raw: Value,
}

pub async fn run_decision(
    endpoint: &EndpointConfig,
    request: &DecisionRequest<'_>,
) -> Result<DecisionResult, CoreError> {
    if request.state_text.is_none_or(|s| s.trim().is_empty()) && request.images.is_empty() {
        return Err(CoreError::Usage(
            "no input provided (pipe text to stdin, pass --state, or attach --image)".to_string(),
        ));
    }
    if request.questions.is_empty() {
        return Err(CoreError::Usage(
            "at least one question is required".to_string(),
        ));
    }

    let client = shared_http_client()?;
    let url = format!("{}/decisions", endpoint.base_url.trim_end_matches('/'));
    let state = build_state_value(request.state_text, request.images);
    let body = json!({
        "model": request.model,
        "state": state,
        "questions": request.questions,
    });

    let mut attempt: u32 = 0;
    loop {
        match send_decision_attempt(client, &url, endpoint, &body, request).await {
            Ok(res) => return Ok(res),
            Err(err) if err.retryable && attempt < request.max_retries => {
                let delay = retry_backoff(attempt, err.retry_after);
                if !delay.is_zero() {
                    tokio::time::sleep(delay).await;
                }
                attempt += 1;
            }
            Err(err) => return Err(err.error),
        }
    }
}

fn build_state_value(state_text: Option<&str>, images: &[ImageAttachment]) -> Value {
    let text = state_text.filter(|s| !s.is_empty());
    if images.is_empty() {
        return json!(text.unwrap_or(""));
    }
    let mut parts = Vec::with_capacity(images.len() + usize::from(text.is_some()));
    if let Some(t) = text {
        parts.push(json!(t));
    }
    for img in images {
        parts.push(json!({
            "type": "image_url",
            "image_url": {
                "url": img.data_url,
            }
        }));
    }
    Value::Array(parts)
}

async fn send_decision_attempt(
    client: &reqwest::Client,
    url: &str,
    endpoint: &EndpointConfig,
    body: &Value,
    request: &DecisionRequest<'_>,
) -> Result<DecisionResult, AttemptError> {
    let mut req = client
        .post(url)
        .header("content-type", "application/json")
        .json(body);

    if let Some(token) = &endpoint.bearer_token {
        req = req.bearer_auth(token);
    }
    for (k, v) in &endpoint.extra_headers {
        req = req.header(k.as_str(), v.as_str());
    }

    let response = match tokio::time::timeout(request.request_timeout, req.send()).await {
        Ok(Ok(resp)) => resp,
        Ok(Err(e)) => {
            return Err(AttemptError::retryable(
                CoreError::Network(format!("request failed: {e}")),
                None,
            ));
        }
        Err(_) => {
            return Err(AttemptError::retryable(
                CoreError::Network(format!(
                    "request timed out after {}s",
                    request.request_timeout.as_secs()
                )),
                None,
            ));
        }
    };

    let status = response.status();
    let retry_after = parse_retry_after(response.headers());
    let raw_text = match tokio::time::timeout(request.request_timeout, response.text()).await {
        Ok(Ok(t)) => t,
        Ok(Err(e)) => {
            return Err(AttemptError::retryable(
                CoreError::Network(format!("failed to read response body: {e}")),
                None,
            ));
        }
        Err(_) => {
            return Err(AttemptError::retryable(
                CoreError::Network(format!(
                    "response timed out after {}s",
                    request.request_timeout.as_secs()
                )),
                None,
            ));
        }
    };

    if !status.is_success() {
        let code = status.as_u16();
        let reason = extract_error_message(&raw_text)
            .unwrap_or_else(|| format!("HTTP {} from {}", code, endpoint.provider_name));
        let err = if code == 401 || code == 403 {
            CoreError::Auth(reason)
        } else {
            CoreError::Provider(reason)
        };
        return if is_retryable_status(code) {
            Err(AttemptError::retryable(err, retry_after))
        } else {
            Err(AttemptError::fatal(err))
        };
    }

    let raw: Value = serde_json::from_str(&raw_text).map_err(|e| {
        AttemptError::fatal(CoreError::Provider(format!(
            "invalid JSON response from {}: {e}",
            endpoint.provider_name
        )))
    })?;

    let output = normalize_openrouter_response(&endpoint.provider_name, request.model, &raw)
        .map_err(AttemptError::fatal)?;

    Ok(DecisionResult { output, raw })
}

pub fn normalize_openrouter_response(
    provider: &str,
    requested_model: &str,
    raw: &Value,
) -> Result<DecisionOutput, CoreError> {
    let answers_obj = raw
        .get("answers")
        .or_else(|| raw.get("choices"))
        .and_then(Value::as_object)
        .ok_or_else(|| {
            CoreError::Provider(format!(
                "missing 'answers' object in decisions response from {provider}"
            ))
        })?;

    let mut answers = BTreeMap::new();
    for (name, item) in answers_obj {
        let Some(obj) = item.as_object() else {
            return Err(CoreError::Provider(format!(
                "decision answer '{name}' is not an object"
            )));
        };
        let normalized = normalize_answer(name, obj)?;
        answers.insert(name.clone(), normalized);
    }

    let usage = parse_usage(raw.get("usage"));
    let upstream_model = raw
        .get("model")
        .and_then(Value::as_str)
        .map(ToString::to_string);

    Ok(DecisionOutput {
        model: format!("{provider}/{requested_model}"),
        upstream_model,
        answers,
        usage,
    })
}

fn normalize_answer(name: &str, obj: &Map<String, Value>) -> Result<DecisionAnswer, CoreError> {
    let declared = obj.get("type").and_then(Value::as_str);
    let confidence = obj.get("confidence").and_then(Value::as_f64);
    let probabilities = parse_probabilities(obj.get("probabilities"));

    if matches!(declared, Some("noul" | "predicate"))
        || (declared.is_none() && (obj.contains_key("noul") || obj.contains_key("probability")))
    {
        let probability = obj
            .get("noul")
            .or_else(|| obj.get("probability"))
            .and_then(Value::as_f64)
            .ok_or_else(|| {
                CoreError::Provider(format!(
                    "predicate answer '{name}' is missing numeric probability"
                ))
            })?;
        return Ok(DecisionAnswer::Predicate {
            probability,
            confidence,
        });
    }

    if declared == Some("choice") || (declared.is_none() && obj.contains_key("choice")) {
        let value = obj
            .get("choice")
            .or_else(|| obj.get("answer"))
            .and_then(Value::as_str)
            .map(ToString::to_string)
            .ok_or_else(|| {
                CoreError::Provider(format!("choice answer '{name}' is missing string value"))
            })?;
        return Ok(DecisionAnswer::Choice {
            value,
            probabilities,
            confidence,
        });
    }

    if declared == Some("score") || (declared.is_none() && obj.contains_key("score")) {
        let (value, expected_value) = match obj.get("score") {
            Some(Value::String(s)) => (
                Some(s.clone()),
                obj.get("expected_value").and_then(Value::as_f64),
            ),
            Some(Value::Number(n)) => (
                obj.get("label")
                    .or_else(|| obj.get("answer"))
                    .and_then(Value::as_str)
                    .map(ToString::to_string),
                n.as_f64().or_else(|| obj.get("expected_value").and_then(Value::as_f64)),
            ),
            _ => (
                obj.get("answer").and_then(Value::as_str).map(ToString::to_string),
                obj.get("expected_value").and_then(Value::as_f64),
            ),
        };
        if value.is_none() && expected_value.is_none() {
            return Err(CoreError::Provider(format!(
                "score answer '{name}' is missing score value"
            )));
        }
        let legend = parse_legend(obj.get("legend"));
        return Ok(DecisionAnswer::Score {
            value,
            expected_value,
            probabilities,
            legend,
            confidence,
        });
    }

    Err(CoreError::Provider(format!(
        "unsupported decision answer shape for '{name}' (use --raw to inspect)"
    )))
}

fn parse_probabilities(val: Option<&Value>) -> Option<BTreeMap<String, f64>> {
    let map = val?.as_object()?;
    let mut out = BTreeMap::new();
    for (k, v) in map {
        if let Some(p) = v.as_f64() {
            out.insert(k.clone(), p);
        }
    }
    if out.is_empty() { None } else { Some(out) }
}

fn parse_legend(val: Option<&Value>) -> Option<BTreeMap<String, String>> {
    let map = val?.as_object()?;
    let mut out = BTreeMap::new();
    for (k, v) in map {
        if let Some(s) = v.as_str() {
            out.insert(k.clone(), s.to_string());
        }
    }
    if out.is_empty() { None } else { Some(out) }
}

fn parse_usage(val: Option<&Value>) -> DecisionUsage {
    let Some(obj) = val.and_then(Value::as_object) else {
        return DecisionUsage::default();
    };
    let input_tokens = obj
        .get("prompt_tokens")
        .or_else(|| obj.get("input_tokens"))
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let cached_tokens = obj
        .get("prompt_tokens_details")
        .or_else(|| obj.get("input_tokens_details"))
        .and_then(|d| d.get("cached_tokens"))
        .or_else(|| obj.get("cached_tokens"))
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let output_tokens = obj
        .get("completion_tokens")
        .or_else(|| obj.get("output_tokens"))
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let cost = obj.get("cost").and_then(Value::as_f64);
    DecisionUsage {
        input_tokens,
        cached_tokens,
        output_tokens,
        cost,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_option_with_and_without_description() {
        let bare = DecisionOption::parse("billing").unwrap();
        assert_eq!(bare.label, "billing");
        assert_eq!(bare.description, None);

        let desc = DecisionOption::parse("billing = Invoices, a=b, refunds").unwrap();
        assert_eq!(desc.label, "billing");
        assert_eq!(desc.description.as_deref(), Some("Invoices, a=b, refunds"));

        assert!(DecisionOption::parse("=only desc").is_err());
        assert!(DecisionOption::parse("   ").is_err());
    }

    #[test]
    fn question_builders_validate_and_serialize_openrouter() {
        let pred = DecisionQuestion::predicate("Urgent?").unwrap();
        assert_eq!(
            pred.to_openrouter_json(),
            json!({
                "type": "noul",
                "instructions": "Urgent?"
            })
        );

        let choice = DecisionQuestion::choice(
            "Route",
            &[
                "billing=Invoices".to_string(),
                "technical".to_string(),
            ],
        )
        .unwrap();
        assert_eq!(
            choice.to_openrouter_json(),
            json!({
                "type": "choice",
                "instructions": "Route",
                "criteria": {
                    "billing": "Invoices",
                    "technical": "technical"
                }
            })
        );

        let score = DecisionQuestion::score(
            "Impact",
            &["low=Minor".to_string(), "high".to_string()],
        )
        .unwrap();
        assert_eq!(
            score.to_openrouter_json(),
            json!({
                "type": "score",
                "instructions": "Impact",
                "criteria": ["low: Minor", "high"]
            })
        );

        assert!(DecisionQuestion::choice("Route", &["only_one".to_string()]).is_err());
        assert!(DecisionQuestion::choice("Route", &["a".to_string(), "a".to_string()]).is_err());
    }

    #[test]
    fn parse_questions_json_accepts_friendly_and_native_shapes() {
        let raw = r#"{
            "is_urgent": { "type": "predicate", "instructions": "Action today?" },
            "is_refund": {
                "type": "noul",
                "instructions": "Asking for refund?",
                "criteria": { "true": "Explicit refund", "false": "No refund" }
            },
            "category": {
                "type": "choice",
                "instructions": "Pick one",
                "options": ["bug", "feature"]
            },
            "priority": {
                "type": "score",
                "instructions": "Severity",
                "criteria": { "levels": ["low", "high"] }
            }
        }"#;
        let parsed = parse_questions_json(raw).unwrap();
        assert_eq!(parsed.len(), 4);
        assert_eq!(parsed["is_urgent"]["type"], "noul");
        assert_eq!(parsed["is_refund"]["criteria"]["true"], "Explicit refund");
        assert_eq!(parsed["category"]["criteria"]["bug"], "bug");
        assert_eq!(parsed["priority"]["criteria"], json!(["low", "high"]));
    }

    #[test]
    fn normalize_response_handles_predicate_choice_and_numeric_score() {
        let raw = json!({
            "model": "liquid/d1.2",
            "answers": {
                "urgent": { "noul": 0.91 },
                "cat": {
                    "choice": "billing",
                    "probabilities": { "billing": 0.85, "tech": 0.15 },
                    "confidence": 0.72
                },
                "sev": {
                    "type": "score",
                    "score": 2.15,
                    "probabilities": { "low": 0.05, "med": 0.75, "high": 0.20 },
                    "legend": { "0": "low", "1": "med", "2": "high" },
                    "confidence": 0.81
                },
                "tier": {
                    "type": "score",
                    "score": "high",
                    "expected_value": 2.8
                }
            },
            "usage": {
                "prompt_tokens": 120,
                "prompt_tokens_details": { "cached_tokens": 40 },
                "completion_tokens": 0,
                "cost": 0.00001
            }
        });

        let out = normalize_openrouter_response("openrouter", "liquid/d1.2", &raw).unwrap();
        assert_eq!(out.model, "openrouter/liquid/d1.2");
        assert_eq!(out.upstream_model.as_deref(), Some("liquid/d1.2"));
        assert_eq!(
            out.answers["urgent"],
            DecisionAnswer::Predicate {
                probability: 0.91,
                confidence: None,
            }
        );
        assert_eq!(
            out.answers["cat"],
            DecisionAnswer::Choice {
                value: "billing".to_string(),
                probabilities: Some(BTreeMap::from([
                    ("billing".to_string(), 0.85),
                    ("tech".to_string(), 0.15),
                ])),
                confidence: Some(0.72),
            }
        );
        assert_eq!(
            out.answers["sev"],
            DecisionAnswer::Score {
                value: None,
                expected_value: Some(2.15),
                probabilities: Some(BTreeMap::from([
                    ("low".to_string(), 0.05),
                    ("med".to_string(), 0.75),
                    ("high".to_string(), 0.20),
                ])),
                legend: Some(BTreeMap::from([
                    ("0".to_string(), "low".to_string()),
                    ("1".to_string(), "med".to_string()),
                    ("2".to_string(), "high".to_string()),
                ])),
                confidence: Some(0.81),
            }
        );
        assert_eq!(
            out.answers["tier"],
            DecisionAnswer::Score {
                value: Some("high".to_string()),
                expected_value: Some(2.8),
                probabilities: None,
                legend: None,
                confidence: None,
            }
        );
        assert_eq!(
            out.usage,
            DecisionUsage {
                input_tokens: 120,
                cached_tokens: 40,
                output_tokens: 0,
                cost: Some(0.00001),
            }
        );
    }
}
