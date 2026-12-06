use std::collections::BTreeMap;
use std::fmt;
use std::time::Duration;

use super::error::LlmError;

/// Configuration shared by every NPC handled by one [`super::LlmRuntime`].
///
/// `base_url` points at an OpenAI-compatible API root such as
/// `https://api.deepseek.com/v1`. The runtime appends `/chat/completions`
/// unless the URL already ends with it.
///
/// The API key is never serialized, never appears in snapshots, and is
/// redacted by the manual [`fmt::Debug`] implementation.
#[derive(Clone)]
pub struct LlmConfig {
    pub base_url: String,
    pub api_key: Option<String>,
    pub model: String,
    pub temperature: Option<f32>,
    pub max_tokens: Option<u32>,
    pub timeout: Duration,
    /// Maximum number of tool-execution rounds before the final completion.
    pub max_tool_rounds: u32,
    /// Maximum number of tool calls across one turn.
    pub max_tool_calls: usize,
    pub max_history_messages: usize,
    pub max_history_chars: usize,
    pub max_message_chars: usize,
    pub max_state_chars: usize,
    pub max_tool_result_chars: usize,
    pub max_response_bytes: usize,
    pub max_conversations: usize,
    pub extra_headers: BTreeMap<String, String>,
}

impl LlmConfig {
    pub fn new(base_url: impl Into<String>, model: impl Into<String>) -> Self {
        Self {
            base_url: base_url.into(),
            api_key: None,
            model: model.into(),
            temperature: None,
            max_tokens: None,
            timeout: Duration::from_secs(30),
            max_tool_rounds: 4,
            max_tool_calls: 16,
            max_history_messages: 40,
            max_history_chars: 32_000,
            max_message_chars: 8_000,
            max_state_chars: 32_000,
            max_tool_result_chars: 16_000,
            max_response_bytes: 1_048_576,
            max_conversations: 1_024,
            extra_headers: BTreeMap::new(),
        }
    }

    pub fn with_api_key(mut self, api_key: impl Into<String>) -> Self {
        self.api_key = Some(api_key.into());
        self
    }

    pub fn with_temperature(mut self, temperature: f32) -> Self {
        self.temperature = Some(temperature);
        self
    }

    pub fn with_max_tokens(mut self, max_tokens: u32) -> Self {
        self.max_tokens = Some(max_tokens);
        self
    }

    pub fn with_timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }

    pub fn with_max_tool_rounds(mut self, max_tool_rounds: u32) -> Self {
        self.max_tool_rounds = max_tool_rounds;
        self
    }

    pub fn with_max_tool_calls(mut self, max_tool_calls: usize) -> Self {
        self.max_tool_calls = max_tool_calls;
        self
    }

    pub fn with_history_limits(mut self, max_messages: usize, max_chars: usize) -> Self {
        self.max_history_messages = max_messages;
        self.max_history_chars = max_chars;
        self
    }

    pub fn with_extra_header(mut self, name: impl Into<String>, value: impl Into<String>) -> Self {
        self.extra_headers.insert(name.into(), value.into());
        self
    }

    /// Validate configuration that can be checked without constructing a
    /// transport. Header names are validated again by the built-in transport.
    pub fn validate(&self) -> Result<(), LlmError> {
        let base = self.base_url.trim();
        if base.is_empty() {
            return Err(LlmError::config("base_url must not be empty"));
        }
        if !(base.starts_with("http://") || base.starts_with("https://")) {
            return Err(LlmError::config(
                "base_url must start with http:// or https://",
            ));
        }
        if base.contains('#') {
            return Err(LlmError::config("base_url must not contain a fragment"));
        }
        if url_has_credentials(base) {
            return Err(LlmError::config(
                "base_url must not embed credentials; use api_key instead",
            ));
        }
        if self.model.trim().is_empty() {
            return Err(LlmError::config("model must not be empty"));
        }
        if let Some(key) = &self.api_key {
            if key.trim().is_empty() {
                return Err(LlmError::config("api_key must not be empty when set"));
            }
        }
        if self.timeout.is_zero() {
            return Err(LlmError::config("timeout must be greater than zero"));
        }
        if self.max_tool_rounds == 0 {
            return Err(LlmError::config(
                "max_tool_rounds must be greater than zero",
            ));
        }
        for (field, value) in [
            ("max_tool_calls", self.max_tool_calls),
            ("max_history_messages", self.max_history_messages),
            ("max_history_chars", self.max_history_chars),
            ("max_message_chars", self.max_message_chars),
            ("max_state_chars", self.max_state_chars),
            ("max_tool_result_chars", self.max_tool_result_chars),
            ("max_response_bytes", self.max_response_bytes),
            ("max_conversations", self.max_conversations),
        ] {
            if value == 0 {
                return Err(LlmError::config(format!(
                    "{field} must be greater than zero"
                )));
            }
        }
        if let Some(temperature) = self.temperature {
            if !temperature.is_finite() || temperature < 0.0 {
                return Err(LlmError::config(
                    "temperature must be a finite, non-negative number",
                ));
            }
        }
        if let Some(max_tokens) = self.max_tokens {
            if max_tokens == 0 {
                return Err(LlmError::config("max_tokens must be greater than zero"));
            }
        }
        for (name, value) in &self.extra_headers {
            if name.trim().is_empty() {
                return Err(LlmError::config("extra header names must not be empty"));
            }
            if name.contains(['\r', '\n']) || value.contains(['\r', '\n']) {
                return Err(LlmError::config("extra headers must not contain CR or LF"));
            }
        }
        Ok(())
    }
}

impl fmt::Debug for LlmConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("LlmConfig")
            .field("base_url", &self.base_url)
            .field("api_key", &self.api_key.as_deref().map(|_| "<redacted>"))
            .field("model", &self.model)
            .field("temperature", &self.temperature)
            .field("max_tokens", &self.max_tokens)
            .field("timeout", &self.timeout)
            .field("max_tool_rounds", &self.max_tool_rounds)
            .field("max_tool_calls", &self.max_tool_calls)
            .field("max_history_messages", &self.max_history_messages)
            .field("max_history_chars", &self.max_history_chars)
            .field("max_message_chars", &self.max_message_chars)
            .field("max_state_chars", &self.max_state_chars)
            .field("max_tool_result_chars", &self.max_tool_result_chars)
            .field("max_response_bytes", &self.max_response_bytes)
            .field("max_conversations", &self.max_conversations)
            .field(
                "extra_headers",
                &self.extra_headers.keys().collect::<Vec<_>>(),
            )
            .finish()
    }
}

fn url_has_credentials(url: &str) -> bool {
    let Some((_, rest)) = url.split_once("://") else {
        return false;
    };
    let authority = rest.split('/').next().unwrap_or("");
    authority.contains('@')
}
