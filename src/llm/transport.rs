use std::collections::BTreeMap;
use std::fmt;
use std::time::Duration;

use async_trait::async_trait;
use reqwest::header::{HeaderMap, HeaderName, HeaderValue, AUTHORIZATION, USER_AGENT};

use super::config::LlmConfig;
use super::error::LlmError;
use super::wire::{ChatRequest, ChatResponse};

/// Provider-neutral transport used by [`super::LlmRuntime`].
///
/// Implement this to target a non-HTTP backend, route through a proxy, or
/// script responses in tests.
#[async_trait]
pub trait LlmTransport: Send + Sync {
    async fn complete(&self, request: ChatRequest) -> Result<ChatResponse, LlmError>;
}

/// Built-in OpenAI-compatible HTTP transport.
pub struct OpenAiTransport {
    client: reqwest::Client,
    endpoint: String,
    api_key: Option<String>,
    extra_headers: HeaderMap,
    timeout: Duration,
    max_response_bytes: usize,
}

impl fmt::Debug for OpenAiTransport {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("OpenAiTransport")
            .field("endpoint", &self.endpoint)
            .field("api_key", &self.api_key.as_deref().map(|_| "<redacted>"))
            .field(
                "extra_headers",
                &self
                    .extra_headers
                    .keys()
                    .map(|name| name.as_str())
                    .collect::<Vec<_>>(),
            )
            .field("timeout", &self.timeout)
            .field("max_response_bytes", &self.max_response_bytes)
            .finish()
    }
}

impl OpenAiTransport {
    pub fn new(config: &LlmConfig) -> Result<Self, LlmError> {
        config.validate()?;
        let client = reqwest::Client::builder()
            .timeout(config.timeout)
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .map_err(|error| LlmError::transport(error.to_string()))?;
        Ok(Self {
            client,
            endpoint: resolve_endpoint(&config.base_url)?,
            api_key: config.api_key.clone(),
            extra_headers: build_headers(&config.extra_headers)?,
            timeout: config.timeout,
            max_response_bytes: config.max_response_bytes,
        })
    }

    /// Build the HTTP request without sending it. Useful for inspection and
    /// tests of URL and header construction.
    pub fn build_request(&self, request: &ChatRequest) -> Result<reqwest::Request, LlmError> {
        let mut builder = self.client.post(&self.endpoint).json(request);
        for (name, value) in &self.extra_headers {
            builder = builder.header(name, value);
        }
        if let Some(api_key) = &self.api_key {
            builder = builder.header(AUTHORIZATION, format!("Bearer {api_key}"));
        }
        builder = builder.header(USER_AGENT, concat!("taixu/", env!("CARGO_PKG_VERSION")));
        builder
            .build()
            .map_err(|error| LlmError::transport(error.to_string()))
    }
}

#[async_trait]
impl LlmTransport for OpenAiTransport {
    async fn complete(&self, request: ChatRequest) -> Result<ChatResponse, LlmError> {
        let http_request = self.build_request(&request)?;
        let response = self
            .client
            .execute(http_request)
            .await
            .map_err(|error| map_transport_error(error, self.timeout))?;
        let status = response.status();
        let body = read_body(response, self.max_response_bytes, !status.is_success()).await?;
        if !status.is_success() {
            let body = redact_key(body, self.api_key.as_deref());
            return Err(LlmError::Provider {
                status: status.as_u16(),
                body,
            });
        }
        serde_json::from_str(&body).map_err(|error| {
            LlmError::output(format!("provider response is not valid JSON: {error}"))
        })
    }
}

pub(crate) fn resolve_endpoint(base_url: &str) -> Result<String, LlmError> {
    let trimmed = base_url.trim();
    if !(trimmed.starts_with("http://") || trimmed.starts_with("https://")) {
        return Err(LlmError::config(
            "base_url must start with http:// or https://",
        ));
    }
    let (path, query) = match trimmed.split_once('?') {
        Some((path, query)) => (path, Some(query)),
        None => (trimmed, None),
    };
    let path = path.trim_end_matches('/');
    let path = if path.ends_with("/chat/completions") {
        path.to_owned()
    } else {
        format!("{path}/chat/completions")
    };
    Ok(match query {
        Some(query) => format!("{path}?{query}"),
        None => path,
    })
}

fn build_headers(extra: &BTreeMap<String, String>) -> Result<HeaderMap, LlmError> {
    let mut headers = HeaderMap::new();
    for (name, value) in extra {
        let header_name = HeaderName::from_bytes(name.as_bytes()).map_err(|error| {
            LlmError::config(format!("invalid extra header name {name:?}: {error}"))
        })?;
        let header_value = HeaderValue::from_str(value).map_err(|error| {
            LlmError::config(format!("invalid value for extra header {name:?}: {error}"))
        })?;
        headers.insert(header_name, header_value);
    }
    Ok(headers)
}

fn map_transport_error(error: reqwest::Error, timeout: Duration) -> LlmError {
    if error.is_timeout() {
        LlmError::Timeout(timeout)
    } else {
        LlmError::transport(error.to_string())
    }
}

async fn read_body(
    mut response: reqwest::Response,
    max_bytes: usize,
    truncate: bool,
) -> Result<String, LlmError> {
    let mut output = Vec::new();
    let mut was_truncated = false;
    loop {
        let chunk = response
            .chunk()
            .await
            .map_err(|error| LlmError::transport(error.to_string()))?;
        let Some(chunk) = chunk else {
            break;
        };
        if output.len() + chunk.len() > max_bytes {
            let remaining = max_bytes.saturating_sub(output.len());
            output.extend_from_slice(&chunk[..remaining.min(chunk.len())]);
            was_truncated = true;
            break;
        }
        output.extend_from_slice(&chunk);
    }
    let mut body = String::from_utf8_lossy(&output).into_owned();
    if was_truncated {
        if !truncate {
            return Err(LlmError::TooLarge {
                field: "response body",
                max: max_bytes,
            });
        }
        body.push_str("...<truncated>");
    }
    Ok(body)
}

fn redact_key(mut body: String, api_key: Option<&str>) -> String {
    if let Some(key) = api_key {
        if !key.is_empty() {
            body = body.replace(key, "<redacted>");
        }
    }
    body
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::llm::wire::ResponseFormatWire;
    use serde_json::json;

    #[test]
    fn resolves_openai_style_endpoints() {
        assert_eq!(
            resolve_endpoint("https://api.openai.com/v1").unwrap(),
            "https://api.openai.com/v1/chat/completions"
        );
        assert_eq!(
            resolve_endpoint("https://api.openai.com/v1/").unwrap(),
            "https://api.openai.com/v1/chat/completions"
        );
        assert_eq!(
            resolve_endpoint("https://example.com/chat/completions").unwrap(),
            "https://example.com/chat/completions"
        );
        assert_eq!(
            resolve_endpoint("https://example.com/v1?api-version=1").unwrap(),
            "https://example.com/v1/chat/completions?api-version=1"
        );
    }

    #[test]
    fn rejects_non_http_endpoints() {
        assert!(resolve_endpoint("ftp://example.com").is_err());
    }

    #[test]
    fn rejects_header_injection() {
        let mut headers = BTreeMap::new();
        headers.insert("x-test".into(), "a\r\nb".into());
        assert!(build_headers(&headers).is_err());
    }

    #[test]
    fn builds_request_with_auth_and_extra_headers() {
        let config = LlmConfig::new("https://example.com/v1", "model")
            .with_api_key("sk-secret")
            .with_extra_header("x-app", "taixu");
        let transport = OpenAiTransport::new(&config).unwrap();
        let request = ChatRequest {
            model: "model".into(),
            messages: vec![super::super::wire::RequestMessage::user("hi")],
            tools: None,
            tool_choice: None,
            temperature: None,
            max_tokens: None,
            response_format: None,
        };
        let built = transport.build_request(&request).unwrap();
        assert_eq!(
            built.url().as_str(),
            "https://example.com/v1/chat/completions"
        );
        assert_eq!(
            built
                .headers()
                .get(AUTHORIZATION)
                .and_then(|value| value.to_str().ok()),
            Some("Bearer sk-secret")
        );
        assert_eq!(
            built
                .headers()
                .get("x-app")
                .and_then(|value| value.to_str().ok()),
            Some("taixu")
        );
    }

    #[test]
    fn debug_redacts_api_key() {
        let config = LlmConfig::new("https://example.com/v1", "model")
            .with_api_key("sk-secret")
            .with_extra_header("x-app", "secret-value");
        let transport = OpenAiTransport::new(&config).unwrap();
        let text = format!("{transport:?}");
        assert!(!text.contains("sk-secret"));
        assert!(!text.contains("secret-value"));
    }

    #[test]
    fn serializes_tools_and_response_format() {
        let request = ChatRequest {
            model: "model".into(),
            messages: vec![super::super::wire::RequestMessage::user("hi")],
            tools: Some(vec![super::super::wire::ToolDef::function(
                "equity".into(),
                "compute equity".into(),
                json!({"type": "object"}),
            )]),
            tool_choice: Some("auto".into()),
            temperature: None,
            max_tokens: None,
            response_format: Some(ResponseFormatWire::JsonObject),
        };
        let value = serde_json::to_value(request).unwrap();
        assert_eq!(value["tools"][0]["function"]["name"], "equity");
        assert_eq!(value["response_format"]["type"], "json_object");
    }
}
