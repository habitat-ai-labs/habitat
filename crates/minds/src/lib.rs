//! Minds are the models an agent thinks with.
//!
//! A mind is swappable: the same agent can think with Claude today and with a
//! local model in Ollama tomorrow, because everything it needs to continue is
//! in its history, not in the model.
//!
//! Supported providers, named as `provider/model`:
//!
//! | Spec | Endpoint | Key |
//! | --- | --- | --- |
//! | `anthropic/<model>` | `https://api.anthropic.com` (`ANTHROPIC_BASE_URL`) | `ANTHROPIC_API_KEY` |
//! | `openai/<model>` | `https://api.openai.com/v1` (`OPENAI_BASE_URL`) | `OPENAI_API_KEY` |
//! | `openrouter/<vendor>/<model>` | `https://openrouter.ai/api/v1` (`OPENROUTER_BASE_URL`) | `OPENROUTER_API_KEY` |
//! | `fireworks/<model>` | `https://api.fireworks.ai/inference/v1` (`FIREWORKS_BASE_URL`) | `FIREWORKS_API_KEY` |
//! | `ollama/<model>` | `http://localhost:11434/v1` (`OLLAMA_HOST`) | none |
//!
//! `openai/` works with any other OpenAI-compatible server (vLLM, LM Studio,
//! ...) by setting `OPENAI_BASE_URL`. When a provider reports the cost of a
//! call (OpenRouter does), that cost is used.
//!
//! See `docs/architecture/minds.md`.

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::time::Duration;

/// One piece of a message.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Part {
    /// Plain text.
    Text {
        /// The text.
        text: String,
    },
    /// The model asks to run a tool.
    ToolUse {
        /// Id given by the provider, echoed back in the result.
        id: String,
        /// Tool name.
        name: String,
        /// Tool input, as JSON.
        input: Value,
    },
    /// The model's reasoning before it answered. Sent back on later turns so
    /// reasoning models can continue their chain of thought after a tool call.
    Reasoning {
        /// Plain-text reasoning, when the provider returns it.
        text: String,
        /// Provider-specific reasoning blocks (OpenRouter `reasoning_details`),
        /// passed back exactly as received.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        details: Option<Value>,
    },
    /// The result of a tool, sent back to the model.
    ToolResult {
        /// Id of the [`Part::ToolUse`] this answers.
        tool_use_id: String,
        /// Result, as text (usually JSON).
        content: String,
        /// True if the tool failed.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        is_error: bool,
    },
}

/// A message in a conversation with a model.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Message {
    /// `user` or `assistant`.
    pub role: String,
    /// What the message holds.
    pub content: Vec<Part>,
}

impl Message {
    /// A text message from the user (the agent's runtime).
    pub fn user(text: impl Into<String>) -> Self {
        Self {
            role: "user".into(),
            content: vec![Part::Text { text: text.into() }],
        }
    }

    /// A text message from the model.
    pub fn assistant(text: impl Into<String>) -> Self {
        Self {
            role: "assistant".into(),
            content: vec![Part::Text { text: text.into() }],
        }
    }

    /// The text parts joined.
    pub fn text(&self) -> String {
        self.content
            .iter()
            .filter_map(|p| match p {
                Part::Text { text } => Some(text.as_str()),
                _ => None,
            })
            .collect::<Vec<_>>()
            .join("")
    }
}

/// A tool the model may ask for.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ToolSpec {
    /// Name, for example `web.fetch`. Use letters, digits, `_`, `-` and `.`;
    /// dots are sent as `__` (see [`to_wire`]).
    pub name: String,
    /// What it does and when to use it, for the model.
    pub description: String,
    /// JSON Schema of the input.
    pub input_schema: Value,
}

/// A tool's name as providers accept it. Anthropic and OpenAI allow only
/// letters, digits, `_` and `-` in tool names, so `web.fetch` travels as
/// `web__fetch` and [`from_wire`] turns it back.
pub fn to_wire(name: &str) -> String {
    name.replace('.', "__")
}

/// The tool in `tools` whose wire name is `wire`, or `wire` itself.
pub fn from_wire(wire: &str, tools: &[ToolSpec]) -> String {
    tools
        .iter()
        .find(|t| to_wire(&t.name) == wire || t.name == wire)
        .map(|t| t.name.clone())
        .unwrap_or_else(|| wire.to_owned())
}

/// A tool the model asked for in its answer.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ToolCall {
    /// Id given by the provider.
    pub id: String,
    /// Tool name.
    pub name: String,
    /// Tool input, as JSON.
    pub input: Value,
}

/// What is sent to a model. Its digest is recorded in the log, so a changed
/// prompt is noticed when an agent resumes.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ModelRequest {
    /// Instructions for the model, if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub system: Option<String>,
    /// The conversation so far.
    pub messages: Vec<Message>,
    /// Tools the model may ask for.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tools: Vec<ToolSpec>,
    /// Upper bound on the answer's length.
    pub max_tokens: u32,
}

/// Tokens counted by the provider.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Usage {
    /// Tokens read by the model.
    pub input_tokens: u64,
    /// Tokens written by the model.
    pub output_tokens: u64,
}

/// What a model answered.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ModelResponse {
    /// The answer's text.
    pub text: String,
    /// The exact model that answered, as reported by the provider.
    pub model: String,
    /// Tokens counted by the provider.
    pub usage: Usage,
    /// Cost in US dollars, when a price is known. `None` means unknown, not free.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cost_usd: Option<f64>,
    /// The cost is an estimate at a high default price, because the model's
    /// real price is unknown: counted so the budget still holds.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub cost_estimated: bool,
    /// Tools the model asked for, in order.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tool_calls: Vec<ToolCall>,
    /// Why the model stopped, as reported by the provider.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stop_reason: Option<String>,
    /// The model's reasoning, when the provider returns it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reasoning: Option<String>,
    /// Provider-specific reasoning blocks, kept to pass back on later turns.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reasoning_details: Option<Value>,
    /// Minds of a [`Minds`] chain that failed before this one answered, as
    /// `spec: error`, so the history says why another mind answered.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub failed_over: Vec<String>,
}

/// What a provider answered, before cost is applied.
struct Parsed {
    reasoning: Option<String>,
    reasoning_details: Option<Value>,
    text: String,
    model: String,
    usage: Usage,
    reported_cost: Option<f64>,
    tool_calls: Vec<ToolCall>,
    stop_reason: Option<String>,
}

/// Price of a model in US dollars per million tokens.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Pricing {
    /// Dollars per million input tokens.
    pub input_per_mtok: f64,
    /// Dollars per million output tokens.
    pub output_per_mtok: f64,
}

impl Pricing {
    /// A model that costs nothing per token, such as one running locally.
    pub const FREE: Pricing = Pricing {
        input_per_mtok: 0.0,
        output_per_mtok: 0.0,
    };

    /// Cost of the given usage.
    pub fn cost(&self, usage: Usage) -> f64 {
        (usage.input_tokens as f64 * self.input_per_mtok
            + usage.output_tokens as f64 * self.output_per_mtok)
            / 1_000_000.0
    }
}

/// Errors from a mind.
#[derive(Debug, thiserror::Error)]
pub enum MindError {
    /// The spec is not `provider/model` or names an unknown provider.
    #[error(
        "invalid mind `{0}`: use anthropic/<model>, openai/<model>, openrouter/<vendor>/<model>, fireworks/<model> or ollama/<model>"
    )]
    InvalidSpec(String),
    /// A required API key is not set.
    #[error("{0} is not set")]
    MissingKey(&'static str),
    /// The provider could not be reached.
    #[error("cannot reach {url}: {message}")]
    Unreachable {
        /// Endpoint called.
        url: String,
        /// Transport error.
        message: String,
    },
    /// The provider answered with an error.
    #[error("{provider} returned HTTP {status}: {message}")]
    Provider {
        /// Provider name.
        provider: &'static str,
        /// HTTP status code.
        status: u16,
        /// Error message from the provider.
        message: String,
    },
    /// Every mind of a [`Minds`] chain failed.
    #[error("every mind failed: {failures}")]
    AllFailed {
        /// Each mind and why it failed.
        failures: String,
        /// At least one failed for a reason that may pass (see [`transient`]).
        transient: bool,
    },
    /// The answer did not have the expected shape.
    #[error("unexpected answer from {provider}: {message}")]
    BadResponse {
        /// Provider name.
        provider: &'static str,
        /// What was wrong.
        message: String,
    },
}

/// Something an agent can think with.
pub trait Mind {
    /// The spec this mind was built from, for example `anthropic/claude-sonnet-5-5`.
    fn spec(&self) -> &str;
    /// Sends a request and waits for the answer.
    fn complete(&self, request: &ModelRequest) -> Result<ModelResponse, MindError>;
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Provider {
    Anthropic,
    OpenAi,
    OpenRouter,
    Fireworks,
    Ollama,
}

impl Provider {
    fn name(self) -> &'static str {
        match self {
            Provider::Anthropic => "anthropic",
            Provider::OpenAi => "openai",
            Provider::OpenRouter => "openrouter",
            Provider::Fireworks => "fireworks",
            Provider::Ollama => "ollama",
        }
    }
}

/// What a provider publishes about a model.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ModelLimits {
    /// Its context window, in tokens.
    pub context: Option<u64>,
    /// The most tokens one answer may have.
    pub max_output: Option<u64>,
}

/// The output limit for each answer when the agent does not set one: what
/// the model allows, up to 16384, or 8192 when the provider does not say.
pub fn default_max_tokens(published: Option<u64>) -> u32 {
    published.map_or(8192, |p| p.clamp(1024, 16384) as u32)
}

/// A mind reached over HTTP.
#[derive(Debug, Clone)]
pub struct HttpMind {
    spec: String,
    provider: Provider,
    model: String,
    base_url: String,
    api_key: Option<String>,
    pricing: Option<Pricing>,
    reasoning_effort: Option<String>,
    provider_preferences: Option<Value>,
    timeout: Duration,
}

impl HttpMind {
    /// Builds a mind from a `provider/model` spec, reading endpoints and keys
    /// from the environment.
    pub fn from_spec(spec: &str) -> Result<Self, MindError> {
        Self::from_spec_with(spec, |name| std::env::var(name).ok())
    }

    /// Like [`HttpMind::from_spec`], with a custom way to read settings.
    pub fn from_spec_with(
        spec: &str,
        env: impl Fn(&str) -> Option<String>,
    ) -> Result<Self, MindError> {
        let (provider, model) = spec
            .split_once('/')
            .filter(|(_, model)| !model.is_empty())
            .ok_or_else(|| MindError::InvalidSpec(spec.to_owned()))?;
        let provider = match provider {
            "anthropic" => Provider::Anthropic,
            "openai" => Provider::OpenAi,
            "openrouter" => Provider::OpenRouter,
            "fireworks" => Provider::Fireworks,
            "ollama" => Provider::Ollama,
            _ => return Err(MindError::InvalidSpec(spec.to_owned())),
        };
        let (base_url, api_key, pricing) = match provider {
            Provider::Anthropic => (
                env("ANTHROPIC_BASE_URL").unwrap_or_else(|| "https://api.anthropic.com".into()),
                Some(env("ANTHROPIC_API_KEY").ok_or(MindError::MissingKey("ANTHROPIC_API_KEY"))?),
                None,
            ),
            Provider::OpenAi => (
                env("OPENAI_BASE_URL").unwrap_or_else(|| "https://api.openai.com/v1".into()),
                env("OPENAI_API_KEY"),
                None,
            ),
            Provider::OpenRouter => (
                env("OPENROUTER_BASE_URL").unwrap_or_else(|| "https://openrouter.ai/api/v1".into()),
                Some(env("OPENROUTER_API_KEY").ok_or(MindError::MissingKey("OPENROUTER_API_KEY"))?),
                None,
            ),
            Provider::Fireworks => (
                env("FIREWORKS_BASE_URL")
                    .unwrap_or_else(|| "https://api.fireworks.ai/inference/v1".into()),
                Some(env("FIREWORKS_API_KEY").ok_or(MindError::MissingKey("FIREWORKS_API_KEY"))?),
                None,
            ),
            Provider::Ollama => {
                let host = env("OLLAMA_HOST").unwrap_or_else(|| "http://localhost:11434".into());
                let host = if host.starts_with("http") {
                    host
                } else {
                    format!("http://{host}")
                };
                (
                    format!("{}/v1", host.trim_end_matches('/')),
                    None,
                    Some(Pricing::FREE),
                )
            }
        };
        // Fireworks names models `accounts/<account>/models/<name>`; accept the
        // short name for its own catalog.
        let model = if provider == Provider::Fireworks && !model.starts_with("accounts/") {
            format!("accounts/fireworks/models/{model}")
        } else {
            model.to_owned()
        };
        Ok(Self {
            spec: spec.to_owned(),
            provider,
            model,
            base_url: base_url.trim_end_matches('/').to_owned(),
            api_key,
            pricing,
            reasoning_effort: None,
            provider_preferences: None,
            timeout: Duration::from_secs(300),
        })
    }

    /// Sets the price used to compute each answer's cost.
    pub fn with_pricing(mut self, pricing: Pricing) -> Self {
        self.pricing = Some(pricing);
        self
    }

    /// Asks the model to reason with this effort (`none`, `minimal`, `low`,
    /// `medium`, `high`, `xhigh`, `max`). Supported by OpenRouter and
    /// OpenAI-style providers; ignored by Anthropic for now.
    pub fn with_reasoning_effort(mut self, effort: impl Into<String>) -> Self {
        self.reasoning_effort = Some(effort.into());
        self
    }

    /// Asks the provider to route the call by these preferences: an
    /// OpenRouter `provider` object (`zdr`, `data_collection`, `order`,
    /// `only`, `ignore`, ...). Only OpenRouter takes them; check
    /// [`Self::supports_provider_preferences`].
    pub fn with_provider_preferences(mut self, preferences: Value) -> Self {
        self.provider_preferences = Some(preferences);
        self
    }

    /// True if this provider takes routing preferences.
    pub fn supports_provider_preferences(&self) -> bool {
        self.provider == Provider::OpenRouter
    }

    /// True if the model runs on this machine, so no provider sees the calls.
    pub fn is_local(&self) -> bool {
        self.provider == Provider::Ollama
    }

    /// True if this provider accepts a reasoning effort.
    pub fn supports_reasoning_effort(&self) -> bool {
        self.provider != Provider::Anthropic
    }

    /// The price in use, if known.
    pub fn pricing(&self) -> Option<Pricing> {
        self.pricing
    }

    /// The model's context window in tokens, when the provider publishes it.
    /// Today only OpenRouter does (`GET /models`); other providers return
    /// `None` and the size can be set in the agent's definition.
    pub fn context_window(&self) -> Option<u64> {
        self.limits().context
    }

    /// What the provider publishes about the model: its context window and
    /// the most tokens one answer may have. Today only OpenRouter publishes
    /// them (`GET /models`); for other providers both are `None`.
    pub fn limits(&self) -> ModelLimits {
        if self.provider != Provider::OpenRouter {
            return ModelLimits::default();
        }
        let agent: ureq::Agent = ureq::Agent::config_builder()
            .timeout_global(Some(Duration::from_secs(20)))
            .build()
            .into();
        let mut url = format!("{}/models", self.base_url);
        for _ in 0..20 {
            let mut request = agent.get(&url);
            if let Some(key) = &self.api_key {
                request = request.header("authorization", format!("Bearer {key}"));
            }
            let Some(page) = request
                .call()
                .ok()
                .and_then(|mut r| r.body_mut().read_json::<Value>().ok())
            else {
                return ModelLimits::default();
            };
            let Some(models) = page["data"].as_array() else {
                return ModelLimits::default();
            };
            if let Some(model) = models
                .iter()
                .find(|m| m["id"].as_str() == Some(self.model.as_str()))
            {
                return ModelLimits {
                    context: model["context_length"]
                        .as_u64()
                        .or_else(|| model["top_provider"]["context_length"].as_u64()),
                    max_output: model["top_provider"]["max_completion_tokens"].as_u64(),
                };
            }
            match page["links"]["next"].as_str() {
                Some(next) => url = next.to_owned(),
                None => return ModelLimits::default(),
            }
        }
        ModelLimits::default()
    }

    /// True if the provider reports the cost of each call itself.
    pub fn reports_cost(&self) -> bool {
        self.provider == Provider::OpenRouter
    }

    fn post(
        &self,
        path: &str,
        headers: &[(&str, String)],
        body: &Value,
    ) -> Result<Value, MindError> {
        let url = format!("{}{path}", self.base_url);
        let agent: ureq::Agent = ureq::Agent::config_builder()
            .http_status_as_error(false)
            .timeout_global(Some(self.timeout))
            .build()
            .into();
        let mut request = agent.post(&url).header("content-type", "application/json");
        for (name, value) in headers {
            request = request.header(*name, value);
        }
        let mut response = request
            .send_json(body)
            .map_err(|e| MindError::Unreachable {
                url: url.clone(),
                message: e.to_string(),
            })?;
        let status = response.status().as_u16();
        let text = response
            .body_mut()
            .read_to_string()
            .map_err(|e| MindError::Unreachable {
                url: url.clone(),
                message: e.to_string(),
            })?;
        let value: Value = serde_json::from_str(&text).unwrap_or(Value::String(text));
        if status >= 400 {
            let message = value["error"]["message"]
                .as_str()
                .or_else(|| value["error"].as_str())
                .map(str::to_owned)
                .unwrap_or_else(|| value.to_string());
            return Err(MindError::Provider {
                provider: self.provider.name(),
                status,
                message,
            });
        }
        Ok(value)
    }

    fn bad(&self, message: impl Into<String>) -> MindError {
        MindError::BadResponse {
            provider: self.provider.name(),
            message: message.into(),
        }
    }

    fn complete_anthropic(&self, request: &ModelRequest) -> Result<Parsed, MindError> {
        let messages: Vec<Value> = request
            .messages
            .iter()
            .map(|m| {
                let content: Vec<Value> = m
                    .content
                    .iter()
                    .filter(|part| !matches!(part, Part::Reasoning { .. }))
                    .map(|part| match part {
                        Part::Text { text } => json!({"type": "text", "text": text}),
                        Part::ToolUse { id, name, input } => {
                            json!({"type": "tool_use", "id": id, "name": to_wire(name), "input": input})
                        }
                        Part::ToolResult {
                            tool_use_id,
                            content,
                            is_error,
                        } => json!({
                            "type": "tool_result",
                            "tool_use_id": tool_use_id,
                            "content": content,
                            "is_error": is_error,
                        }),
                        Part::Reasoning { .. } => unreachable!("filtered above"),
                    })
                    .collect();
                json!({"role": m.role, "content": content})
            })
            .collect();
        let mut body = json!({
            "model": self.model,
            "max_tokens": request.max_tokens,
            "messages": messages,
        });
        if let Some(system) = &request.system {
            body["system"] = json!(system);
        }
        if !request.tools.is_empty() {
            body["tools"] = request
                .tools
                .iter()
                .map(|t| json!({"name": to_wire(&t.name), "description": t.description, "input_schema": t.input_schema}))
                .collect();
        }
        let key = self.api_key.clone().unwrap_or_default();
        let answer = self.post(
            "/v1/messages",
            &[
                ("x-api-key", key),
                ("anthropic-version", "2023-06-01".to_owned()),
            ],
            &body,
        )?;
        let blocks = answer["content"]
            .as_array()
            .ok_or_else(|| self.bad("no `content`"))?;
        let text = blocks
            .iter()
            .filter(|block| block["type"] == "text")
            .filter_map(|block| block["text"].as_str())
            .collect::<Vec<_>>()
            .join("");
        let tool_calls = blocks
            .iter()
            .filter(|block| block["type"] == "tool_use")
            .map(|block| ToolCall {
                id: block["id"].as_str().unwrap_or_default().to_owned(),
                name: from_wire(block["name"].as_str().unwrap_or_default(), &request.tools),
                input: block["input"].clone(),
            })
            .collect();
        Ok(Parsed {
            reasoning: None,
            reasoning_details: None,
            text,
            model: answer["model"].as_str().unwrap_or(&self.model).to_owned(),
            usage: Usage {
                input_tokens: answer["usage"]["input_tokens"].as_u64().unwrap_or(0),
                output_tokens: answer["usage"]["output_tokens"].as_u64().unwrap_or(0),
            },
            reported_cost: None,
            tool_calls,
            stop_reason: answer["stop_reason"].as_str().map(str::to_owned),
        })
    }

    fn complete_openai(&self, request: &ModelRequest) -> Result<Parsed, MindError> {
        let mut messages = Vec::new();
        if let Some(system) = &request.system {
            messages.push(json!({"role": "system", "content": system}));
        }
        for message in &request.messages {
            let text = message.text();
            let uses: Vec<Value> = message
                .content
                .iter()
                .filter_map(|p| match p {
                    Part::ToolUse { id, name, input } => Some(json!({
                        "id": id,
                        "type": "function",
                        "function": {"name": to_wire(name), "arguments": input.to_string()},
                    })),
                    _ => None,
                })
                .collect();
            // Tool results become `tool` messages, which must come right after
            // the assistant message that asked for them.
            for part in &message.content {
                if let Part::ToolResult {
                    tool_use_id,
                    content,
                    ..
                } = part
                {
                    messages.push(
                        json!({"role": "tool", "tool_call_id": tool_use_id, "content": content}),
                    );
                }
            }
            if message.role == "assistant" {
                let mut m = json!({"role": "assistant", "content": if text.is_empty() { Value::Null } else { json!(text) }});
                for part in &message.content {
                    if let Part::Reasoning { text, details } = part {
                        m["reasoning"] = json!(text);
                        if let Some(details) = details {
                            m["reasoning_details"] = details.clone();
                        }
                    }
                }
                if !uses.is_empty() {
                    m["tool_calls"] = json!(uses);
                }
                messages.push(m);
            } else if !text.is_empty() {
                messages.push(json!({"role": message.role, "content": text}));
            }
        }
        let mut body = json!({
            "model": self.model,
            "max_tokens": request.max_tokens,
            "messages": messages,
        });
        if !request.tools.is_empty() {
            body["tools"] = request
                .tools
                .iter()
                .map(|t| json!({"type": "function", "function": {"name": to_wire(&t.name), "description": t.description, "parameters": t.input_schema}}))
                .collect();
        }
        if let Some(effort) = &self.reasoning_effort {
            if self.provider == Provider::OpenRouter {
                body["reasoning"] = json!({"effort": effort});
            } else {
                body["reasoning_effort"] = json!(effort);
            }
        }
        if let Some(preferences) = &self.provider_preferences
            && self.provider == Provider::OpenRouter
        {
            body["provider"] = preferences.clone();
        }
        let mut headers: Vec<(&str, String)> = self
            .api_key
            .iter()
            .map(|key| ("authorization", format!("Bearer {key}")))
            .collect();
        if self.provider == Provider::OpenRouter {
            headers.push(("x-title", "Habitat AI".to_owned()));
        }
        let answer = self.post("/chat/completions", &headers, &body)?;
        let choice = &answer["choices"][0];
        if choice.is_null() {
            return Err(self.bad("no `choices[0]`"));
        }
        let message = &choice["message"];
        let text = message["content"].as_str().unwrap_or_default().to_owned();
        let tool_calls = message["tool_calls"]
            .as_array()
            .map(|calls| {
                calls
                    .iter()
                    .enumerate()
                    .map(|(i, call)| {
                        let arguments = &call["function"]["arguments"];
                        let input = match arguments {
                            Value::String(raw) => serde_json::from_str(raw)
                                .unwrap_or_else(|_| json!({"_unparsed_arguments": raw})),
                            Value::Null => json!({}),
                            other => other.clone(),
                        };
                        ToolCall {
                            id: call["id"]
                                .as_str()
                                .map(str::to_owned)
                                .unwrap_or_else(|| format!("call_{i}")),
                            name: from_wire(
                                call["function"]["name"].as_str().unwrap_or_default(),
                                &request.tools,
                            ),
                            input,
                        }
                    })
                    .collect()
            })
            .unwrap_or_default();
        let reasoning = message["reasoning"]
            .as_str()
            .or_else(|| message["reasoning_content"].as_str())
            .filter(|r| !r.is_empty())
            .map(str::to_owned);
        let reasoning_details = message
            .get("reasoning_details")
            .filter(|d| d.as_array().is_some_and(|a| !a.is_empty()))
            .cloned();
        Ok(Parsed {
            reasoning,
            reasoning_details,
            text,
            model: answer["model"].as_str().unwrap_or(&self.model).to_owned(),
            usage: Usage {
                input_tokens: answer["usage"]["prompt_tokens"].as_u64().unwrap_or(0),
                output_tokens: answer["usage"]["completion_tokens"].as_u64().unwrap_or(0),
            },
            // OpenRouter reports what the call cost, in credits (US dollars).
            reported_cost: answer["usage"]["cost"].as_f64(),
            tool_calls,
            stop_reason: choice["finish_reason"].as_str().map(str::to_owned),
        })
    }
}

impl Mind for HttpMind {
    fn spec(&self) -> &str {
        &self.spec
    }

    fn complete(&self, request: &ModelRequest) -> Result<ModelResponse, MindError> {
        let parsed = match self.provider {
            Provider::Anthropic => self.complete_anthropic(request)?,
            _ => self.complete_openai(request)?,
        };
        Ok(ModelResponse {
            text: parsed.text,
            model: parsed.model,
            usage: parsed.usage,
            // A cost reported by the provider beats one computed from prices.
            cost_usd: parsed
                .reported_cost
                .or_else(|| self.pricing.map(|p| p.cost(parsed.usage))),
            cost_estimated: false,
            tool_calls: parsed.tool_calls,
            stop_reason: parsed.stop_reason,
            reasoning: parsed.reasoning,
            reasoning_details: parsed.reasoning_details,
            failed_over: Vec::new(),
        })
    }
}

/// Several minds in order of preference: the first answers, and when it
/// fails (its provider is down, rate-limited or out of credit) the next is
/// asked, and so on. A spec lists them with commas:
/// `openrouter/deepseek/deepseek-v4.1-flash-1017, anthropic/<model>, ollama/qwen3`.
/// A mind whose key is not set on this machine is left out, and said so in
/// [`Minds::left_out`], as long as another one can answer. A mind that fails
/// in a way that does not pass by itself (a rejected key, no credit, an
/// unknown model) is not asked again for the rest of the run.
pub struct Minds {
    spec: String,
    minds: Vec<HttpMind>,
    left_out: Vec<String>,
    /// Why each mind is no longer asked in this run, if it is not.
    benched: std::sync::Mutex<Vec<Option<String>>>,
}

impl Minds {
    /// The minds in `spec`, separated by commas, with keys from the
    /// environment.
    pub fn from_spec(spec: &str) -> Result<Self, MindError> {
        Self::from_spec_with(spec, |name| std::env::var(name).ok())
    }

    /// Like [`Minds::from_spec`], with keys and URLs from `env`.
    pub fn from_spec_with(
        spec: &str,
        env: impl Fn(&str) -> Option<String>,
    ) -> Result<Self, MindError> {
        let parts = split_spec(spec);
        if parts.is_empty() {
            return Err(MindError::InvalidSpec(spec.to_owned()));
        }
        let mut minds = Vec::new();
        let mut left_out = Vec::new();
        let mut missing = None;
        for part in &parts {
            match HttpMind::from_spec_with(part, &env) {
                Ok(mind) => minds.push(mind),
                Err(MindError::MissingKey(key)) if parts.len() > 1 => {
                    left_out.push(format!("{part}: {key} is not set"));
                    missing = Some(MindError::MissingKey(key));
                }
                Err(err) => return Err(err),
            }
        }
        if minds.is_empty() {
            return Err(missing.unwrap_or_else(|| MindError::InvalidSpec(spec.to_owned())));
        }
        let benched = std::sync::Mutex::new(vec![None; minds.len()]);
        Ok(Self {
            spec: parts.join(", "),
            minds,
            left_out,
            benched,
        })
    }

    /// Minds of the spec that were left out because their key is not set.
    pub fn left_out(&self) -> &[String] {
        &self.left_out
    }

    /// The minds, first choice first.
    pub fn each(&self) -> &[HttpMind] {
        &self.minds
    }

    /// Applies `f` to every mind, for settings such as prices.
    pub fn map(self, f: impl FnMut(HttpMind) -> HttpMind) -> Self {
        Self {
            spec: self.spec,
            minds: self.minds.into_iter().map(f).collect(),
            left_out: self.left_out,
            benched: self.benched,
        }
    }

    /// What the providers publish, for the smallest of the minds: whichever
    /// mind answers, the conversation and each answer fit it.
    pub fn limits(&self) -> ModelLimits {
        let all: Vec<ModelLimits> = self.minds.iter().map(HttpMind::limits).collect();
        ModelLimits {
            context: all.iter().filter_map(|l| l.context).min(),
            max_output: all.iter().filter_map(|l| l.max_output).min(),
        }
    }
}

/// Whether an error will happen again if the same mind is asked again soon:
/// a missing or rejected key, no credit, no access, an unknown model.
/// Outages and rate limits pass.
/// Whether an error may pass if the same request is sent again later: the
/// provider could not be reached, timed out, was busy or limited the rate
/// (408, 409, 425, 429) or failed on its side (5xx).
pub fn transient(err: &MindError) -> bool {
    match err {
        MindError::Unreachable { .. } => true,
        MindError::Provider { status, .. } => {
            matches!(status, 408 | 409 | 425 | 429 | 500..=599)
        }
        MindError::AllFailed { transient, .. } => *transient,
        _ => false,
    }
}

fn lasting(err: &MindError) -> bool {
    matches!(
        err,
        MindError::MissingKey(_)
            | MindError::Provider {
                status: 401..=404,
                ..
            }
    )
}

/// The minds named in a spec: `a, b, c` or `[a, b, c]`.
pub fn split_spec(spec: &str) -> Vec<String> {
    spec.trim()
        .trim_start_matches('[')
        .trim_end_matches(']')
        .split(',')
        .map(|part| part.trim().trim_matches(['"', '\'']).to_owned())
        .filter(|part| !part.is_empty())
        .collect()
}

impl Mind for Minds {
    fn spec(&self) -> &str {
        &self.spec
    }

    fn complete(&self, request: &ModelRequest) -> Result<ModelResponse, MindError> {
        if let [only] = self.minds.as_slice() {
            return only.complete(request);
        }
        let mut passing = false;
        let benched = |i: usize| {
            self.benched
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .get(i)
                .cloned()
                .flatten()
        };
        let mut failed = Vec::new();
        let mut skipped = Vec::new();
        for (i, mind) in self.minds.iter().enumerate() {
            if let Some(reason) = benched(i) {
                skipped.push(format!("{}: not asked, {reason}", mind.spec()));
                continue;
            }
            match mind.complete(request) {
                Ok(mut answer) => {
                    answer.failed_over = failed;
                    return Ok(answer);
                }
                Err(err) if lasting(&err) => {
                    failed.push(format!(
                        "{}: {err} (not asked again in this run)",
                        mind.spec()
                    ));
                    if let Some(slot) = self
                        .benched
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .get_mut(i)
                    {
                        *slot = Some(format!("it failed earlier in this run: {err}"));
                    }
                }
                Err(err) => {
                    passing |= transient(&err);
                    failed.push(format!("{}: {err}", mind.spec()));
                }
            }
        }
        failed.extend(skipped);
        Err(MindError::AllFailed {
            failures: failed.join("; "),
            transient: passing,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{BufRead, BufReader, Read, Write};
    use std::net::TcpListener;
    use std::thread;

    /// Serves one HTTP request with a canned answer and returns what it received.
    fn fake_server(status: u16, answer: Value) -> (String, thread::JoinHandle<String>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let handle = thread::spawn(move || {
            let (stream, _) = listener.accept().unwrap();
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let mut head = String::new();
            let mut length = 0;
            let mut chunked = false;
            loop {
                let mut line = String::new();
                reader.read_line(&mut line).unwrap();
                let lower = line.to_ascii_lowercase();
                if let Some(v) = lower.strip_prefix("content-length:") {
                    length = v.trim().parse().unwrap();
                }
                if lower.starts_with("transfer-encoding:") && lower.contains("chunked") {
                    chunked = true;
                }
                if line == "\r\n" {
                    break;
                }
                head.push_str(&line);
            }
            let mut body = Vec::new();
            if chunked {
                loop {
                    let mut size = String::new();
                    reader.read_line(&mut size).unwrap();
                    let size = usize::from_str_radix(size.trim(), 16).unwrap();
                    let mut chunk = vec![0; size + 2];
                    reader.read_exact(&mut chunk).unwrap();
                    if size == 0 {
                        break;
                    }
                    body.extend_from_slice(&chunk[..size]);
                }
            } else {
                body.resize(length, 0);
                reader.read_exact(&mut body).unwrap();
            }
            let payload = answer.to_string();
            let mut stream = stream;
            write!(
                stream,
                "HTTP/1.1 {status} X\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{payload}",
                payload.len()
            )
            .unwrap();
            // Compact the JSON body so tests can match on it.
            let body: Value = serde_json::from_slice(&body).unwrap();
            format!("{head}\n{body}")
        });
        (url, handle)
    }

    fn request() -> ModelRequest {
        ModelRequest {
            system: Some("Be brief.".into()),
            messages: vec![Message::user("Say hi")],
            tools: Vec::new(),
            max_tokens: 50,
        }
    }

    #[test]
    fn specs_are_parsed_and_checked() {
        let env = |name: &str| (name == "ANTHROPIC_API_KEY").then(|| "k".to_owned());
        assert!(HttpMind::from_spec_with("anthropic/claude-sonnet-5-5", env).is_ok());
        assert!(HttpMind::from_spec_with("ollama/qwen3", env).is_ok());
        assert!(matches!(
            HttpMind::from_spec_with("anthropic/x", |_| None),
            Err(MindError::MissingKey("ANTHROPIC_API_KEY"))
        ));
        for bad in ["claude", "anthropic/", "acme/model"] {
            assert!(matches!(
                HttpMind::from_spec_with(bad, env),
                Err(MindError::InvalidSpec(_))
            ));
        }
        let ollama = HttpMind::from_spec_with("ollama/qwen3", |n| {
            (n == "OLLAMA_HOST").then(|| "0.0.0.0:11434".to_owned())
        })
        .unwrap();
        assert_eq!(ollama.base_url, "http://0.0.0.0:11434/v1");
        assert_eq!(ollama.pricing(), Some(Pricing::FREE));
    }

    #[test]
    fn anthropic_requests_and_answers() {
        let (url, server) = fake_server(
            200,
            json!({
                "model": "claude-sonnet-5-5",
                "content": [{"type": "text", "text": "Hi!"}],
                "usage": {"input_tokens": 1000, "output_tokens": 2000}
            }),
        );
        let mind = HttpMind::from_spec_with("anthropic/claude-sonnet-5-5", |name| match name {
            "ANTHROPIC_API_KEY" => Some("secret".into()),
            "ANTHROPIC_BASE_URL" => Some(url.clone()),
            _ => None,
        })
        .unwrap()
        .with_pricing(Pricing {
            input_per_mtok: 3.0,
            output_per_mtok: 15.0,
        });
        let answer = mind.complete(&request()).unwrap();
        assert_eq!(answer.text, "Hi!");
        assert_eq!(answer.usage.output_tokens, 2000);
        assert!((answer.cost_usd.unwrap() - 0.033).abs() < 1e-9);

        let sent = server.join().unwrap();
        assert!(sent.starts_with("POST /v1/messages"));
        assert!(sent.contains("x-api-key: secret"));
        assert!(sent.contains("\"system\":\"Be brief.\""));
    }

    #[test]
    fn openai_compatible_requests_and_answers() {
        let (url, server) = fake_server(
            200,
            json!({
                "model": "qwen3",
                "choices": [{"message": {"role": "assistant", "content": "Hello"}}],
                "usage": {"prompt_tokens": 7, "completion_tokens": 2}
            }),
        );
        let mind = HttpMind::from_spec_with("ollama/qwen3", |name| {
            (name == "OLLAMA_HOST").then(|| url.clone())
        })
        .unwrap();
        let answer = mind.complete(&request()).unwrap();
        assert_eq!(answer.text, "Hello");
        assert_eq!(answer.usage.input_tokens, 7);
        assert_eq!(answer.cost_usd, Some(0.0));

        let sent = server.join().unwrap();
        assert!(sent.starts_with("POST /v1/chat/completions"));
        assert!(sent.contains("\"role\":\"system\""));
        assert!(!sent.to_ascii_lowercase().contains("authorization"));
    }

    #[test]
    fn openrouter_uses_the_cost_it_reports() {
        let (url, server) = fake_server(
            200,
            json!({
                "model": "moonshotai/kimi-k2",
                "choices": [{"message": {"role": "assistant", "content": "Hola"}}],
                "usage": {"prompt_tokens": 100, "completion_tokens": 50, "cost": 0.00042}
            }),
        );
        let mind = HttpMind::from_spec_with("openrouter/moonshotai/kimi-k2", |name| match name {
            "OPENROUTER_API_KEY" => Some("or-key".into()),
            "OPENROUTER_BASE_URL" => Some(url.clone()),
            _ => None,
        })
        .unwrap();
        assert!(mind.reports_cost());
        let answer = mind.complete(&request()).unwrap();
        assert_eq!(answer.cost_usd, Some(0.00042));

        let sent = server.join().unwrap();
        assert!(sent.contains("authorization: Bearer or-key"));
        assert!(sent.contains("\"model\":\"moonshotai/kimi-k2\""));
    }

    #[test]
    fn fireworks_accepts_short_model_names() {
        let env = |name: &str| (name == "FIREWORKS_API_KEY").then(|| "fw".to_owned());
        let short = HttpMind::from_spec_with("fireworks/glm-5p3-flash", env).unwrap();
        assert_eq!(short.model, "accounts/fireworks/models/glm-5p3-flash");
        assert_eq!(short.base_url, "https://api.fireworks.ai/inference/v1");
        let full = HttpMind::from_spec_with("fireworks/accounts/me/models/custom", env).unwrap();
        assert_eq!(full.model, "accounts/me/models/custom");
        assert!(matches!(
            HttpMind::from_spec_with("fireworks/x", |_| None),
            Err(MindError::MissingKey("FIREWORKS_API_KEY"))
        ));
    }

    #[test]
    fn provider_errors_are_reported() {
        let (url, _server) = fake_server(
            401,
            json!({"type": "error", "error": {"type": "authentication_error", "message": "invalid x-api-key"}}),
        );
        let mind = HttpMind::from_spec_with("anthropic/claude-sonnet-5-5", |name| match name {
            "ANTHROPIC_API_KEY" => Some("bad".into()),
            "ANTHROPIC_BASE_URL" => Some(url.clone()),
            _ => None,
        })
        .unwrap();
        let err = mind.complete(&request()).unwrap_err();
        assert!(matches!(err, MindError::Provider { status: 401, .. }));
        assert!(err.to_string().contains("invalid x-api-key"));
    }

    fn tool_request() -> ModelRequest {
        ModelRequest {
            system: Some("You are an agent.".into()),
            messages: vec![
                Message::user("Get the page"),
                Message {
                    role: "assistant".into(),
                    content: vec![
                        Part::Text {
                            text: "Fetching.".into(),
                        },
                        Part::ToolUse {
                            id: "t1".into(),
                            name: "web.fetch".into(),
                            input: json!({"url": "https://example.com"}),
                        },
                    ],
                },
                Message {
                    role: "user".into(),
                    content: vec![Part::ToolResult {
                        tool_use_id: "t1".into(),
                        content: "{\"status\":200}".into(),
                        is_error: false,
                    }],
                },
            ],
            tools: vec![ToolSpec {
                name: "finish".into(),
                description: "Stop.".into(),
                input_schema: json!({"type": "object", "properties": {"summary": {"type": "string"}}}),
            }],
            max_tokens: 100,
        }
    }

    #[test]
    fn anthropic_tool_use_round_trip() {
        let (url, server) = fake_server(
            200,
            json!({
                "model": "m",
                "stop_reason": "tool_use",
                "content": [
                    {"type": "text", "text": "Done."},
                    {"type": "tool_use", "id": "t2", "name": "finish", "input": {"summary": "ok"}}
                ],
                "usage": {"input_tokens": 1, "output_tokens": 1}
            }),
        );
        let mind = HttpMind::from_spec_with("anthropic/m", |name| match name {
            "ANTHROPIC_API_KEY" => Some("k".into()),
            "ANTHROPIC_BASE_URL" => Some(url.clone()),
            _ => None,
        })
        .unwrap();
        let answer = mind.complete(&tool_request()).unwrap();
        assert_eq!(answer.tool_calls.len(), 1);
        assert_eq!(answer.tool_calls[0].name, "finish");
        assert_eq!(answer.tool_calls[0].input["summary"], "ok");
        assert_eq!(answer.stop_reason.as_deref(), Some("tool_use"));

        let sent = server.join().unwrap();
        assert!(sent.contains("\"type\":\"tool_use\""));
        assert!(sent.contains("\"type\":\"tool_result\""));
        assert!(sent.contains("\"input_schema\""));
    }

    #[test]
    fn dotted_tool_names_travel_with_underscores() {
        let tools = [ToolSpec {
            name: "mcp.github.create_issue".into(),
            description: String::new(),
            input_schema: json!({}),
        }];
        assert_eq!(
            to_wire("mcp.github.create_issue"),
            "mcp__github__create_issue"
        );
        assert_eq!(
            from_wire("mcp__github__create_issue", &tools),
            "mcp.github.create_issue"
        );
        assert_eq!(
            from_wire("mcp.github.create_issue", &tools),
            "mcp.github.create_issue"
        );
        assert_eq!(from_wire("unknown__tool", &tools), "unknown__tool");
    }

    #[test]
    fn openai_tool_use_round_trip() {
        let (url, server) = fake_server(
            200,
            json!({
                "model": "m",
                "choices": [{
                    "finish_reason": "tool_calls",
                    "message": {
                        "role": "assistant",
                        "content": null,
                        "tool_calls": [{
                            "id": "c9", "type": "function",
                            "function": {"name": "finish", "arguments": "{\"summary\":\"ok\"}"}
                        }]
                    }
                }],
                "usage": {"prompt_tokens": 1, "completion_tokens": 1}
            }),
        );
        let mind = HttpMind::from_spec_with("ollama/m", |name| {
            (name == "OLLAMA_HOST").then(|| url.clone())
        })
        .unwrap();
        let answer = mind.complete(&tool_request()).unwrap();
        assert_eq!(answer.text, "");
        assert_eq!(answer.tool_calls[0].id, "c9");
        assert_eq!(answer.tool_calls[0].input["summary"], "ok");
        assert_eq!(answer.tool_calls[0].name, "finish");

        let sent = server.join().unwrap();
        let body: Value = serde_json::from_str(
            sent.split_once("\n{")
                .map(|(_, b)| format!("{{{b}"))
                .unwrap()
                .as_str(),
        )
        .unwrap();
        let roles: Vec<&str> = body["messages"]
            .as_array()
            .unwrap()
            .iter()
            .map(|m| m["role"].as_str().unwrap())
            .collect();
        assert_eq!(roles, ["system", "user", "assistant", "tool"]);
        assert_eq!(
            body["messages"][2]["tool_calls"][0]["function"]["name"], "web__fetch",
            "providers only accept letters, digits, _ and - in tool names"
        );
        assert_eq!(body["messages"][3]["tool_call_id"], "t1");
        assert_eq!(body["tools"][0]["type"], "function");
    }

    #[test]
    fn openrouter_reasoning_is_requested_kept_and_sent_back() {
        let details = json!([{"type": "reasoning.text", "text": "Check the page first."}]);
        let (url, server) = fake_server(
            200,
            json!({
                "model": "deepseek",
                "choices": [{"message": {
                    "role": "assistant", "content": "",
                    "reasoning": "Check the page first.",
                    "reasoning_details": details,
                    "tool_calls": [{"id": "c1", "type": "function", "function": {"name": "web.fetch", "arguments": "{}"}}]
                }}],
                "usage": {"prompt_tokens": 1, "completion_tokens": 1, "cost": 0.0001}
            }),
        );
        let mind = HttpMind::from_spec_with("openrouter/deepseek/flash", |name| match name {
            "OPENROUTER_API_KEY" => Some("k".into()),
            "OPENROUTER_BASE_URL" => Some(url.clone()),
            _ => None,
        })
        .unwrap()
        .with_reasoning_effort("medium");
        let mut request = tool_request();
        request.messages[1].content.insert(
            0,
            Part::Reasoning {
                text: "Earlier thought.".into(),
                details: Some(json!([{"type": "reasoning.text", "text": "Earlier thought."}])),
            },
        );
        let answer = mind.complete(&request).unwrap();
        assert_eq!(answer.reasoning.as_deref(), Some("Check the page first."));
        assert_eq!(answer.reasoning_details, Some(details));

        let sent = server.join().unwrap();
        let body: Value = serde_json::from_str(
            sent.split_once("\n{")
                .map(|(_, b)| format!("{{{b}"))
                .unwrap()
                .as_str(),
        )
        .unwrap();
        assert_eq!(body["reasoning"]["effort"], "medium");
        assert_eq!(body["messages"][2]["reasoning"], "Earlier thought.");
        assert_eq!(
            body["messages"][2]["reasoning_details"][0]["text"],
            "Earlier thought."
        );
    }

    #[test]
    fn openrouter_is_asked_to_route_by_the_preferences() {
        let (url, server) = fake_server(
            200,
            json!({
                "model": "m",
                "choices": [{"message": {"role": "assistant", "content": "ok"}}],
                "usage": {"prompt_tokens": 1, "completion_tokens": 1, "cost": 0.0001}
            }),
        );
        let preferences = json!({"zdr": true, "data_collection": "deny", "order": ["deepinfra"]});
        let mind = HttpMind::from_spec_with("openrouter/a/b", |name| match name {
            "OPENROUTER_API_KEY" => Some("k".into()),
            "OPENROUTER_BASE_URL" => Some(url.clone()),
            _ => None,
        })
        .unwrap()
        .with_provider_preferences(preferences.clone());
        assert!(mind.supports_provider_preferences());
        mind.complete(&tool_request()).unwrap();
        let sent = server.join().unwrap();
        let body: Value = serde_json::from_str(
            sent.split_once("\n{")
                .map(|(_, b)| format!("{{{b}"))
                .unwrap()
                .as_str(),
        )
        .unwrap();
        assert_eq!(body["provider"], preferences);

        let direct = HttpMind::from_spec_with("fireworks/m", |_| Some("k".into())).unwrap();
        assert!(!direct.supports_provider_preferences());
        assert!(
            HttpMind::from_spec_with("ollama/qwen3", |_| None)
                .unwrap()
                .is_local()
        );
    }

    /// Serves a sequence of canned pages, one per request.
    fn fake_pages(pages: Vec<Value>) -> String {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        thread::spawn(move || {
            for page in pages {
                let (stream, _) = listener.accept().unwrap();
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                loop {
                    let mut line = String::new();
                    reader.read_line(&mut line).unwrap();
                    if line == "\r\n" || line.is_empty() {
                        break;
                    }
                }
                let body = page.to_string();
                let mut stream = stream;
                write!(
                    stream,
                    "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                    body.len()
                )
                .unwrap();
            }
        });
        url
    }

    #[test]
    fn openrouter_publishes_the_context_window_across_pages() {
        let base = fake_pages(vec![
            json!({"data": [{"id": "other/model", "context_length": 8192}], "links": {"next": null}}),
        ]);
        let next = format!("{base}/models?offset=1");
        let url = fake_pages(vec![
            json!({"data": [{"id": "a/b", "context_length": 1000}], "links": {"next": next}}),
        ]);
        // The first page points to the second, served by the other server.
        let mind = HttpMind::from_spec_with("openrouter/other/model", |name| match name {
            "OPENROUTER_API_KEY" => Some("k".into()),
            "OPENROUTER_BASE_URL" => Some(url.clone()),
            _ => None,
        })
        .unwrap();
        // Each fake page answers once, so ask once.
        assert_eq!(
            mind.limits(),
            ModelLimits {
                context: Some(8192),
                max_output: None
            }
        );

        let ollama = HttpMind::from_spec_with("ollama/qwen3", |_| None).unwrap();
        assert_eq!(ollama.context_window(), None);
    }

    #[test]
    fn answers_get_room_for_what_the_model_allows() {
        assert_eq!(default_max_tokens(None), 8192);
        assert_eq!(default_max_tokens(Some(65536)), 16384);
        assert_eq!(default_max_tokens(Some(8000)), 8000);
        assert_eq!(default_max_tokens(Some(10)), 1024);
        let url = fake_pages(vec![json!({
            "data": [{"id": "a/b", "context_length": 163840,
                      "top_provider": {"context_length": 163840, "max_completion_tokens": 65536}}],
            "links": {"next": null}
        })]);
        let mind = HttpMind::from_spec_with("openrouter/a/b", |name| match name {
            "OPENROUTER_API_KEY" => Some("k".into()),
            "OPENROUTER_BASE_URL" => Some(url.clone()),
            _ => None,
        })
        .unwrap();
        assert_eq!(mind.limits().max_output, Some(65536));
    }

    #[test]
    fn a_failing_mind_hands_over_to_the_next() {
        let (down, _a) = fake_server(
            503,
            json!({"type": "error", "error": {"type": "overloaded_error", "message": "overloaded"}}),
        );
        let (up, _b) = fake_server(
            200,
            json!({
                "model": "qwen3",
                "choices": [{"message": {"role": "assistant", "content": "Hello"}}],
                "usage": {"prompt_tokens": 7, "completion_tokens": 2}
            }),
        );
        let env = |name: &str| match name {
            "ANTHROPIC_API_KEY" => Some("k".into()),
            "ANTHROPIC_BASE_URL" => Some(down.clone()),
            "OLLAMA_HOST" => Some(up.clone()),
            _ => None,
        };
        let minds = Minds::from_spec_with("[anthropic/claude-x, 'ollama/qwen3']", env).unwrap();
        assert_eq!(minds.spec(), "anthropic/claude-x, ollama/qwen3");
        assert_eq!(minds.each().len(), 2);
        let answer = minds.complete(&request()).unwrap();
        assert_eq!(answer.text, "Hello");
        assert_eq!(answer.failed_over.len(), 1);
        assert!(answer.failed_over[0].starts_with("anthropic/claude-x: "));
        assert!(answer.failed_over[0].contains("503"));
        assert!(
            !answer.failed_over[0].contains("not asked again"),
            "an outage passes: it is asked again next time"
        );

        // One mind fails as itself; a chain says every mind failed.
        let (down, _c) = fake_server(500, json!({"error": {"message": "boom"}}));
        let one = Minds::from_spec_with("ollama/qwen3", |name| {
            (name == "OLLAMA_HOST").then(|| down.clone())
        })
        .unwrap();
        assert!(matches!(
            one.complete(&request()).unwrap_err(),
            MindError::Provider { status: 500, .. }
        ));
        let none = Minds::from_spec_with("ollama/a, ollama/b", |name| {
            (name == "OLLAMA_HOST").then(|| "http://127.0.0.1:9".to_owned())
        })
        .unwrap();
        let err = none.complete(&request()).unwrap_err();
        assert!(matches!(err, MindError::AllFailed { .. }));
        assert!(err.to_string().contains("ollama/a") && err.to_string().contains("ollama/b"));
        assert!(Minds::from_spec(" , ").is_err());

        // Without its key, a mind is left out while another can answer.
        let keyless = Minds::from_spec_with("anthropic/claude-x, ollama/qwen3", |_| None).unwrap();
        assert_eq!(keyless.each().len(), 1);
        assert_eq!(
            keyless.left_out(),
            ["anthropic/claude-x: ANTHROPIC_API_KEY is not set"]
        );
        assert!(matches!(
            Minds::from_spec_with("anthropic/a, anthropic/b", |_| None),
            Err(MindError::MissingKey("ANTHROPIC_API_KEY"))
        ));
    }

    #[test]
    fn a_rejected_key_is_not_tried_again_in_the_run() {
        let (rejected, _a) = fake_server(
            401,
            json!({"type": "error", "error": {"type": "authentication_error", "message": "invalid x-api-key"}}),
        );
        let (up, _b) = fake_server(
            200,
            json!({
                "model": "qwen3",
                "choices": [{"message": {"role": "assistant", "content": "Hi"}}],
                "usage": {"prompt_tokens": 1, "completion_tokens": 1}
            }),
        );
        let minds = Minds::from_spec_with("anthropic/claude-x, ollama/qwen3", |name| match name {
            "ANTHROPIC_API_KEY" => Some("bad".into()),
            "ANTHROPIC_BASE_URL" => Some(rejected.clone()),
            "OLLAMA_HOST" => Some(up.clone()),
            _ => None,
        })
        .unwrap();
        let first = minds.complete(&request()).unwrap();
        assert!(first.failed_over[0].contains("not asked again in this run"));
        // Both fake servers are gone now. Anthropic is not asked again, so the
        // only new failure is Ollama's, and Anthropic is said to be benched.
        let err = minds.complete(&request()).unwrap_err().to_string();
        assert!(err.contains("ollama/qwen3: cannot reach"), "{err}");
        assert!(
            err.contains("anthropic/claude-x: not asked, it failed earlier in this run"),
            "{err}"
        );
        assert!(!err.contains("anthropic/claude-x: cannot reach"), "{err}");
    }
}
