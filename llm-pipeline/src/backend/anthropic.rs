//! Backend for the Anthropic Messages API.
//!
//! Endpoint: `/v1/messages` (always chat mode).
//! Streaming: SSE with `data: {"type": "content_block_delta", "delta": {"text": "token"}}`.

use super::sse::SseDecoder;
use super::{Backend, LlmConfig, LlmRequest, LlmResponse, ProviderMeta, Role};
use crate::error::{PipelineError, Result};
use crate::payload::TokenUsage;
use crate::streaming::StreamWatch;
use async_trait::async_trait;
use futures::StreamExt;
use reqwest::Client;
use serde_json::{json, Value};

/// Backend for the Anthropic Messages API.
///
/// # Example
///
/// ```
/// use llm_pipeline::backend::AnthropicBackend;
///
/// let backend = AnthropicBackend::new("sk-ant-...");
/// ```
#[derive(Clone)]
pub struct AnthropicBackend {
    /// Anthropic API key.
    pub(crate) api_key: String,
    /// Optional API version. Defaults to `2023-06-01`.
    pub(crate) api_version: String,
}

impl std::fmt::Debug for AnthropicBackend {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AnthropicBackend")
            .field(
                "api_key",
                &if self.api_key.len() > 6 {
                    format!("{}***", &self.api_key[..6])
                } else {
                    "***".to_string()
                },
            )
            .field("api_version", &self.api_version)
            .finish()
    }
}

impl AnthropicBackend {
    /// Create a new Anthropic backend with the given API key.
    pub fn new(api_key: impl Into<String>) -> Self {
        Self {
            api_key: api_key.into(),
            api_version: "2023-06-01".to_string(),
        }
    }

    /// Set a custom Anthropic API version header.
    pub fn with_api_version(mut self, version: impl Into<String>) -> Self {
        self.api_version = version.into();
        self
    }

    /// Collect system-prompt authority: the explicit system prompt plus any System-role
    /// history messages, in order. Anthropic takes these in the top-level `system` field
    /// rather than as message roles.
    fn build_system(request: &LlmRequest) -> Option<String> {
        let mut parts: Vec<String> = Vec::new();
        if let Some(system) = &request.system_prompt {
            if !system.trim().is_empty() {
                parts.push(system.clone());
            }
        }
        for msg in &request.messages {
            if matches!(msg.role, Role::System) && !msg.content.trim().is_empty() {
                parts.push(msg.content.clone());
            }
        }
        if parts.is_empty() {
            None
        } else {
            Some(parts.join("\n\n"))
        }
    }

    /// Build the messages array for the Anthropic request.
    ///
    /// System-role history is not a valid message role for Anthropic; it is carried in the
    /// top-level `system` field by [`AnthropicBackend::build_system`].
    fn build_messages(request: &LlmRequest) -> Vec<Value> {
        let mut messages = Vec::new();
        for msg in &request.messages {
            let role = match msg.role {
                Role::User => "user",
                Role::Assistant => "assistant",
                Role::System => continue,
            };
            messages.push(json!({"role": role, "content": msg.content}));
        }
        messages.push(json!({"role": "user", "content": request.prompt}));
        messages
    }

    fn validate_temperature(config: &LlmConfig) -> Result<()> {
        if !config.temperature.is_finite() || !(0.0..=1.0).contains(&config.temperature) {
            return Err(PipelineError::InvalidConfig(format!(
                "Anthropic temperature must be finite and within 0.0..=1.0, got {}",
                config.temperature
            )));
        }
        Ok(())
    }

    /// Build the request body for `/v1/messages`.
    fn build_body(request: &LlmRequest, stream: bool, max_tokens_limit: Option<u32>) -> Value {
        let max_tokens = max_tokens_limit
            .map(|limit| request.config.max_tokens.min(limit))
            .unwrap_or(request.config.max_tokens);
        let mut body = json!({
            "model": request.model,
            "messages": Self::build_messages(request),
            "max_tokens": max_tokens,
            "stream": stream,
        });
        // Anthropic accepts an explicit 0.0 temperature; always send the configured value
        // (omitting it lets the provider substitute its own default).
        body["temperature"] = json!(request.config.temperature);
        if let Some(system) = Self::build_system(request) {
            body["system"] = json!(system);
        }
        // Generation constraints are preflighted by `validate_request` before body construction;
        // none are encoded here because Anthropic's Messages API has no direct equivalent.
        body
    }

    /// Pass on a successful response. Anything else is an error that transport
    /// retries understand, with the `Retry-After` hint if there is one.
    async fn check_status(response: reqwest::Response) -> Result<reqwest::Response> {
        if response.status().is_success() {
            return Ok(response);
        }
        let status = response.status().as_u16();
        let retry_after = response
            .headers()
            .get("retry-after")
            .and_then(|value| value.to_str().ok())
            .and_then(|value| value.trim().parse().ok())
            .map(std::time::Duration::from_secs);
        Err(PipelineError::HttpError {
            status,
            body: response.text().await.unwrap_or_default(),
            retry_after,
        })
    }

    /// Send a request to the Anthropic Messages API.
    async fn send_request(
        &self,
        client: &Client,
        base_url: &str,
        request: &LlmRequest,
        stream: bool,
    ) -> Result<(Value, u16, ProviderMeta)> {
        self.validate_request(request)?;
        Self::validate_temperature(&request.config)?;
        let url = format!("{}/v1/messages", base_url.trim_end_matches('/'));
        let body = Self::build_body(request, stream, request.max_tokens_limit);
        let timeout = request
            .request_timeout
            .unwrap_or_else(|| std::time::Duration::from_secs(300));

        let mut builder = client
            .post(&url)
            .header("x-api-key", &self.api_key)
            .header("anthropic-version", &self.api_version)
            .header("content-type", "application/json")
            .timeout(timeout);

        if stream {
            builder = builder.header("accept", "text/event-stream");
        }

        let response = builder
            .json(&body)
            .send()
            .await
            .map_err(PipelineError::Request)?;
        let response = Self::check_status(response).await?;

        let status = response.status().as_u16();
        let provider_meta = ProviderMeta::from_headers_and_json(response.headers(), None);

        let text = response.text().await.map_err(PipelineError::Request)?;

        let json_resp: Value = serde_json::from_str(&text).map_err(|e| {
            PipelineError::InvalidConfig(format!(
                "failed to parse anthropic response (status {status}): {e}; body: {text}"
            ))
        })?;

        Ok((json_resp, status, provider_meta))
    }

    /// Extract token usage from an Anthropic response.
    fn extract_token_usage(json: &Value) -> Option<TokenUsage> {
        let usage = json.get("usage")?;
        Some(TokenUsage::new(
            usage
                .get("input_tokens")
                .and_then(|v| v.as_u64())
                .unwrap_or(0) as u32,
            usage
                .get("output_tokens")
                .and_then(|v| v.as_u64())
                .unwrap_or(0) as u32,
        ))
    }

    /// Extract the finish reason from an Anthropic response.
    fn extract_finish_reason(json: &Value) -> Option<String> {
        json.get("stop_reason")
            .and_then(|v| v.as_str())
            .map(|s| s.to_string())
    }

    /// Extract generated text from an Anthropic response.
    fn extract_text(json: &Value) -> String {
        json.get("content")
            .and_then(|c| c.as_array())
            .map(|blocks| {
                blocks
                    .iter()
                    .filter_map(|b| {
                        if b.get("type").and_then(|t| t.as_str()) == Some("text") {
                            b.get("text").and_then(|t| t.as_str())
                        } else {
                            None
                        }
                    })
                    .collect::<Vec<_>>()
                    .join("")
            })
            .unwrap_or_default()
    }
}

#[async_trait]
impl Backend for AnthropicBackend {
    async fn complete(
        &self,
        client: &Client,
        base_url: &str,
        request: &LlmRequest,
    ) -> Result<LlmResponse> {
        let (json_resp, status, provider_meta) =
            self.send_request(client, base_url, request, false).await?;

        let text = Self::extract_text(&json_resp);
        let mut provider_meta = provider_meta;
        provider_meta.raw = Some(json_resp.clone());

        Ok(LlmResponse {
            text,
            status,
            metadata: Some(json_resp.clone()),
            provider_meta,
            token_usage: Self::extract_token_usage(&json_resp),
            finish_reason: Self::extract_finish_reason(&json_resp),
            ttft_ms: None,
            cache_hit: false,
        })
    }

    async fn complete_streaming(
        &self,
        client: &Client,
        base_url: &str,
        request: &LlmRequest,
        on_token: &mut (dyn FnMut(String) + Send),
    ) -> Result<LlmResponse> {
        self.validate_request(request)?;
        Self::validate_temperature(&request.config)?;
        let url = format!("{}/v1/messages", base_url.trim_end_matches('/'));
        let body = Self::build_body(request, true, request.max_tokens_limit);
        let timeout = request
            .request_timeout
            .unwrap_or_else(|| std::time::Duration::from_secs(300));

        let builder = client
            .post(&url)
            .header("x-api-key", &self.api_key)
            .header("anthropic-version", &self.api_version)
            .header("content-type", "application/json")
            .header("accept", "text/event-stream")
            .timeout(timeout);

        let response = builder
            .json(&body)
            .send()
            .await
            .map_err(PipelineError::Request)?;
        let response = Self::check_status(response).await?;

        let status = response.status().as_u16();
        let provider_meta = ProviderMeta::from_headers_and_json(response.headers(), None);

        let mut accumulated = String::new();
        let mut stream = response.bytes_stream();
        let mut decoder = SseDecoder::new();
        let mut watch = StreamWatch::default();
        let mut token_usage: Option<TokenUsage> = None;

        let mut take_frame = |parsed: Value| -> Result<()> {
            let kind = parsed.get("type").and_then(|t| t.as_str());
            watch.frame(&parsed, kind == Some("message_stop"))?;
            match kind {
                Some("content_block_delta") => {
                    if let Some(text) = parsed
                        .get("delta")
                        .and_then(|d| d.get("text"))
                        .and_then(|t| t.as_str())
                    {
                        accumulated.push_str(text);
                        on_token(text.to_string());
                    }
                }
                // The prompt is counted at the start, the answer so far in each delta.
                Some("message_start") => {
                    token_usage = parsed.get("message").and_then(Self::extract_token_usage);
                }
                Some("message_delta") => {
                    if let Some(usage) = Self::extract_token_usage(&parsed) {
                        let prompt_tokens = token_usage.as_ref().map_or(0, |u| u.prompt_tokens);
                        token_usage = Some(TokenUsage::new(
                            prompt_tokens.max(usage.prompt_tokens),
                            usage.completion_tokens,
                        ));
                    }
                }
                _ => {}
            }
            Ok(())
        };

        while let Some(chunk_result) = stream.next().await {
            let chunk = chunk_result.map_err(PipelineError::Request)?;
            let batch = decoder.decode_with_diagnostics(&chunk);
            if let Some(frame) = batch.malformed.first() {
                return Err(PipelineError::InvalidConfig(format!(
                    "malformed SSE data frame from Anthropic: {frame}"
                )));
            }
            for parsed in batch.values {
                take_frame(parsed)?;
            }
        }

        // Flush any trailing SSE data.
        let tail = decoder.flush_with_diagnostics();
        if let Some(frame) = tail.malformed.first() {
            return Err(PipelineError::InvalidConfig(format!(
                "malformed trailing SSE data frame from Anthropic: {frame}"
            )));
        }
        for parsed in tail.values {
            take_frame(parsed)?;
        }
        watch.finish()?;

        Ok(LlmResponse {
            text: accumulated,
            status,
            metadata: None,
            provider_meta,
            token_usage,
            finish_reason: None,
            ttft_ms: None,
            cache_hit: false,
        })
    }

    fn name(&self) -> &'static str {
        "anthropic"
    }

    fn supports_streaming(&self) -> bool {
        true
    }

    fn supports_json_schema(&self) -> bool {
        false
    }

    fn supports_grammar(&self) -> bool {
        false
    }

    fn supports_regex(&self) -> bool {
        false
    }

    fn max_context_tokens(&self) -> Option<u32> {
        Some(200_000)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::backend::ChatMessage;
    use crate::backend::LlmConfig;
    use crate::constraints::GenerationConstraint;

    #[test]
    fn test_anthropic_build_messages_preserves_history() {
        let request = LlmRequest {
            model: "claude-3-haiku".into(),
            system_prompt: Some("You are helpful".into()),
            prompt: "hello".into(),
            messages: vec![
                ChatMessage {
                    role: Role::User,
                    content: "prior".into(),
                },
                ChatMessage {
                    role: Role::Assistant,
                    content: "answer".into(),
                },
            ],
            config: LlmConfig::default(),
            max_tokens_limit: None,
            stream: false,
            request_timeout: None,
            constraint: GenerationConstraint::None,
        };

        let messages = AnthropicBackend::build_messages(&request);
        assert_eq!(messages.len(), 3);
        assert_eq!(messages[0]["role"], "user");
        assert_eq!(messages[1]["role"], "assistant");
        assert_eq!(messages[2]["role"], "user");
        assert_eq!(messages[2]["content"], "hello");
    }

    #[test]
    fn test_anthropic_extract_text_and_usage() {
        let json = json!({
            "content": [
                {"type": "text", "text": "Hello, world!"}
            ],
            "usage": {
                "input_tokens": 10,
                "output_tokens": 5
            },
            "stop_reason": "end_turn"
        });

        assert_eq!(AnthropicBackend::extract_text(&json), "Hello, world!");
        let usage = AnthropicBackend::extract_token_usage(&json).unwrap();
        assert_eq!(usage.prompt_tokens, 10);
        assert_eq!(usage.completion_tokens, 5);
        assert_eq!(
            AnthropicBackend::extract_finish_reason(&json),
            Some("end_turn".to_string())
        );
    }

    #[test]
    fn system_prompt_and_system_history_are_sent_in_top_level_system_field() {
        let request = LlmRequest {
            model: "claude-3-haiku".into(),
            system_prompt: Some("Top-level instruction".into()),
            prompt: "hello".into(),
            messages: vec![ChatMessage {
                role: Role::System,
                content: "History instruction".into(),
            }],
            config: LlmConfig::default(),
            max_tokens_limit: None,
            stream: false,
            request_timeout: None,
            constraint: GenerationConstraint::None,
        };

        let messages = AnthropicBackend::build_messages(&request);
        assert!(messages.iter().all(|m| m["role"] != "system"));
        assert_eq!(messages.len(), 1);
        assert_eq!(messages[0]["content"], "hello");

        let body = AnthropicBackend::build_body(&request, false, None);
        let Some(system) = body["system"].as_str() else {
            panic!("top-level system field missing");
        };
        assert!(system.contains("Top-level instruction"));
        assert!(system.contains("History instruction"));
    }

    #[test]
    fn explicit_zero_temperature_is_sent() {
        let request = LlmRequest {
            model: "claude-3-haiku".into(),
            system_prompt: None,
            prompt: "hello".into(),
            messages: Vec::new(),
            config: LlmConfig::default().with_temperature(0.0),
            max_tokens_limit: None,
            stream: false,
            request_timeout: None,
            constraint: GenerationConstraint::None,
        };
        let body = AnthropicBackend::build_body(&request, false, None);
        assert_eq!(body["temperature"], 0.0);
        assert!(AnthropicBackend::validate_temperature(&request.config).is_ok());
    }

    #[test]
    fn nonfinite_or_out_of_range_temperature_is_rejected() {
        let config = LlmConfig {
            temperature: f64::NAN,
            ..LlmConfig::default()
        };
        assert!(AnthropicBackend::validate_temperature(&config).is_err());
        let config = LlmConfig {
            temperature: 1.5,
            ..LlmConfig::default()
        };
        assert!(AnthropicBackend::validate_temperature(&config).is_err());
    }

    #[test]
    fn unsupported_constraints_are_rejected_by_preflight() {
        let backend = AnthropicBackend::new("test-key");
        let mut request = LlmRequest {
            model: "claude-3-haiku".into(),
            system_prompt: None,
            prompt: "hello".into(),
            messages: Vec::new(),
            config: LlmConfig::default(),
            max_tokens_limit: None,
            stream: false,
            request_timeout: None,
            constraint: GenerationConstraint::None,
        };
        request.constraint =
            GenerationConstraint::JsonSchema(serde_json::json!({"type": "object"}));
        let Err(error) = backend.validate_request(&request) else {
            panic!("anthropic must reject json-schema constraints");
        };
        assert!(matches!(error, PipelineError::UnsupportedConstraint { .. }));
    }
}
