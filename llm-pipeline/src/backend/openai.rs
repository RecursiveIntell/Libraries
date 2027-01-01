//! Backend for OpenAI-compatible APIs.
//!
//! [`OpenAiBackend`] covers: OpenAI, Anthropic (compat layer), vLLM,
//! llama.cpp server, LM Studio, Together AI, Groq, Mistral, Fireworks,
//! and Ollama's `/v1/` endpoint.
//!
//! Endpoint: `/v1/chat/completions` (always chat mode).
//! Streaming: SSE with `data: {"choices": [{"delta": {"content": "token"}}]}`.

use super::sse::SseDecoder;
use super::{Backend, LlmRequest, LlmResponse, ProviderMeta, Role};
use crate::constraints::GenerationConstraint;
use crate::error::Result;
use crate::payload::TokenUsage;
use crate::streaming::StreamWatch;
use crate::PipelineError;
use async_trait::async_trait;
use futures::StreamExt;
use reqwest::Client;
use serde_json::{json, Value};

/// Backend for any OpenAI-compatible API.
///
/// Covers: OpenAI, Anthropic (compat), vLLM, llama.cpp, LM Studio,
/// Together AI, Groq, Mistral, Fireworks, Ollama (`/v1/`), and more.
///
/// # Example
///
/// ```
/// use llm_pipeline::backend::OpenAiBackend;
///
/// let backend = OpenAiBackend::new();
/// let with_key = OpenAiBackend::new().with_api_key("sk-...");
/// ```
#[derive(Clone)]
pub struct OpenAiBackend {
    /// Optional API key. If set, sent as `Authorization: Bearer {key}`.
    pub(crate) api_key: Option<String>,
    /// Optional organization ID. If set, sent as `OpenAI-Organization: {org}`.
    pub(crate) organization: Option<String>,
}

impl std::fmt::Debug for OpenAiBackend {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("OpenAiBackend")
            .field(
                "api_key",
                &self.api_key.as_ref().map(|k| {
                    if k.len() > 6 {
                        format!("{}***", &k[..6])
                    } else {
                        "***".to_string()
                    }
                }),
            )
            .field("organization", &self.organization)
            .finish()
    }
}

impl OpenAiBackend {
    /// Create a new OpenAI-compatible backend without authentication.
    pub fn new() -> Self {
        Self {
            api_key: None,
            organization: None,
        }
    }

    /// Set the API key for authentication.
    pub fn with_api_key(mut self, key: impl Into<String>) -> Self {
        self.api_key = Some(key.into());
        self
    }

    /// Set the organization ID header.
    pub fn with_organization(mut self, org: impl Into<String>) -> Self {
        self.organization = Some(org.into());
        self
    }

    /// Returns `true` if an API key has been configured.
    pub fn has_api_key(&self) -> bool {
        self.api_key.is_some()
    }

    /// Returns `true` if an organization ID has been configured.
    pub fn has_organization(&self) -> bool {
        self.organization.is_some()
    }

    /// Build the messages array for the OpenAI request.
    fn build_messages(request: &LlmRequest) -> Vec<Value> {
        let mut messages = Vec::new();

        // System prompt
        if let Some(ref sys) = request.system_prompt {
            if !sys.is_empty() {
                messages.push(json!({"role": "system", "content": sys}));
            }
        }

        // Prior conversation history (for retry)
        for msg in &request.messages {
            let role = match msg.role {
                Role::System => "system",
                Role::User => "user",
                Role::Assistant => "assistant",
            };
            messages.push(json!({"role": role, "content": msg.content}));
        }

        // Current user prompt (only if no messages in history)
        if request.messages.is_empty() {
            messages.push(json!({"role": "user", "content": request.prompt}));
        }

        messages
    }

    /// Build the request body for `/v1/chat/completions`.
    fn build_body(request: &LlmRequest, stream: bool, max_tokens_limit: Option<u32>) -> Value {
        let max_tokens = max_tokens_limit
            .map(|limit| request.config.max_tokens.min(limit))
            .unwrap_or(request.config.max_tokens);
        let mut body = json!({
            "model": request.model,
            "messages": Self::build_messages(request),
            "temperature": request.config.temperature,
            "max_tokens": max_tokens,
            "stream": stream,
        });

        if request.config.json_mode {
            body["response_format"] = json!({"type": "json_object"});
        }

        // Reasoning control for models that think by default (e.g. tencent/hy3,
        // poolside/laguna via Nous Portal). We KEEP reasoning for answer quality
        // — per user directive — but cap it at "medium" so reasoning does not
        // consume the entire token budget and starve `content` (which the daemon
        // then rejects as "no usable assistant result").
        // Verified on hy3:free, max_tokens=500:
        //   reasoning_effort="medium" -> finish=stop, content_len=262, reasoning_len=1231
        //   reasoning_effort="high"   -> finish=length, content_len=0  (FAILS)
        //   reasoning_effort="none"   -> finish=stop, content_len=45  (no reasoning)
        // The "none" branch stays for explicit thinking-disabled callers.
        if request.config.thinking {
            body["reasoning_effort"] = json!("medium");
        } else {
            body["reasoning_effort"] = json!("none");
        }

        match &request.constraint {
            GenerationConstraint::None => {}
            GenerationConstraint::JsonSchema(schema) => {
                body["response_format"] = json!({
                    "type": "json_schema",
                    "json_schema": {
                        "name": "structured_output",
                        "schema": schema,
                        "strict": true,
                    },
                });
            }
            GenerationConstraint::Grammar(_grammar) => {
                // OpenAI does not expose grammar constraints; ignore silently
                // so higher layers can decide to error via preflight.
            }
            GenerationConstraint::Regex(_regex) => {
                // OpenAI does not expose regex constraints; ignore silently.
            }
        }

        body
    }

    /// Parse a `Retry-After` header value as seconds.
    fn parse_retry_after(value: &str) -> Option<std::time::Duration> {
        if let Ok(secs) = value.trim().parse::<u64>() {
            return Some(std::time::Duration::from_secs(secs));
        }
        None
    }

    /// Build the reqwest request with appropriate headers and optional per-request timeout.
    fn build_http_request(
        &self,
        client: &Client,
        url: &str,
        body: &Value,
        request_timeout: Option<std::time::Duration>,
    ) -> reqwest::RequestBuilder {
        let mut req = client.post(url).json(body);

        if let Some(timeout) = request_timeout {
            req = req.timeout(timeout);
        }
        if let Some(ref key) = self.api_key {
            req = req.header("Authorization", format!("Bearer {}", key));
        }
        if let Some(ref org) = self.organization {
            req = req.header("OpenAI-Organization", org.as_str());
        }

        req
    }

    /// Extract metadata from an OpenAI response.
    fn extract_metadata(json_resp: &Value) -> Option<Value> {
        let mut meta = serde_json::Map::new();
        if let Some(v) = json_resp.get("usage") {
            meta.insert("usage".into(), v.clone());
        }
        if let Some(v) = json_resp.get("model") {
            meta.insert("model".into(), v.clone());
        }
        if let Some(v) = json_resp.get("id") {
            meta.insert("id".into(), v.clone());
        }
        if meta.is_empty() {
            None
        } else {
            Some(Value::Object(meta))
        }
    }

    /// Extract normalized token usage from an OpenAI response.
    fn extract_token_usage(json_resp: &Value) -> Option<TokenUsage> {
        let usage = json_resp.get("usage")?;
        let prompt_tokens = usage.get("prompt_tokens").and_then(|v| v.as_u64())? as u32;
        let completion_tokens = usage.get("completion_tokens").and_then(|v| v.as_u64())? as u32;
        let cache_read_tokens = usage.get("prompt_tokens_details").and_then(|d| {
            d.get("cached_tokens")
                .and_then(|v| v.as_u64())
                .map(|n| n as u32)
        });
        Some(TokenUsage {
            prompt_tokens,
            completion_tokens,
            total_tokens: prompt_tokens + completion_tokens,
            cache_read_tokens,
            cache_write_tokens: None,
        })
    }

    /// Extract finish reason from the first OpenAI choice.
    fn extract_finish_reason(json_resp: &Value) -> Option<String> {
        json_resp
            .get("choices")
            .and_then(|c| c.get(0))
            .and_then(|c| c.get("finish_reason"))
            .and_then(|v| v.as_str())
            .map(|s| s.to_string())
    }
}

impl Default for OpenAiBackend {
    fn default() -> Self {
        Self::new()
    }
}

#[async_trait]
impl Backend for OpenAiBackend {
    async fn complete(
        &self,
        client: &Client,
        base_url: &str,
        request: &LlmRequest,
    ) -> Result<LlmResponse> {
        self.validate_request(request)?;
        let base = base_url.trim_end_matches('/');
        let url = format!("{}/v1/chat/completions", base);
        let body = Self::build_body(request, false, request.max_tokens_limit);

        let resp = self
            .build_http_request(client, &url, &body, request.request_timeout)
            .send()
            .await
            .map_err(PipelineError::Request)?;

        let status = resp.status().as_u16();

        if !resp.status().is_success() {
            let retry_after = resp
                .headers()
                .get("retry-after")
                .and_then(|v| v.to_str().ok())
                .and_then(Self::parse_retry_after);
            let text = resp.text().await.unwrap_or_default();
            return Err(PipelineError::HttpError {
                status,
                body: text,
                retry_after,
            });
        }

        let json_resp: Value = resp.json().await?;

        // Extract the assistant message object once so we can fall back to
        // reasoning/thinking content when `content` is empty or null.
        let message = json_resp
            .get("choices")
            .and_then(|c| c.get(0))
            .and_then(|c| c.get("message"));

        let content_text = message
            .and_then(|m| m.get("content"))
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();

        // Some providers (e.g. tencent/hy3, Qwen thinking mode)emit their
        // answer in a `reasoning` / `reasoning_details` field and leave
        // `content` null or empty when the token budget is consumed by
        // reasoning first. Without this fallback the node receives an empty
        // string and the daemon rejects it as "no usable assistant result".
        let reasoning_text = message
            .and_then(|m| m.get("reasoning"))
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();

        let text = if content_text.trim().is_empty() && !reasoning_text.trim().is_empty() {
            reasoning_text
        } else {
            content_text
        };

        Ok(LlmResponse {
            text,
            status,
            metadata: Self::extract_metadata(&json_resp),
            provider_meta: ProviderMeta::default(),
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
        let base = base_url.trim_end_matches('/');
        let url = format!("{}/v1/chat/completions", base);
        let mut body = Self::build_body(request, true, request.max_tokens_limit);
        // Without this a streamed answer comes without its token usage.
        body["stream_options"] = json!({"include_usage": true});

        let resp = loop {
            let resp = self
                .build_http_request(client, &url, &body, request.request_timeout)
                .send()
                .await
                .map_err(PipelineError::Request)?;
            if resp.status().is_success() {
                break resp;
            }

            let status = resp.status().as_u16();
            let retry_after = resp
                .headers()
                .get("retry-after")
                .and_then(|v| v.to_str().ok())
                .and_then(Self::parse_retry_after);
            let text = resp.text().await.unwrap_or_default();
            // Some compatible servers refuse fields that they don't know.
            let refused = text.contains("stream_options")
                && body
                    .as_object_mut()
                    .is_some_and(|body| body.remove("stream_options").is_some());
            if !refused {
                return Err(PipelineError::HttpError {
                    status,
                    body: text,
                    retry_after,
                });
            }
        };
        let status = resp.status().as_u16();

        let mut stream = resp.bytes_stream();
        let mut decoder = SseDecoder::new();
        let mut accumulated = String::new();
        let mut reasoning = String::new();
        let mut token_usage = None;
        let mut watch = StreamWatch::default();

        let mut take_frame = |json_val: Value| -> Result<()> {
            watch.frame(&json_val, Self::extract_finish_reason(&json_val).is_some())?;
            if let Some(usage) = Self::extract_token_usage(&json_val) {
                token_usage = Some(usage);
            }
            let choice = json_val.get("choices").and_then(|c| c.get(0));

            // Capture reasoning chunks from the delta (reasoning models like
            // tencent/hy3 emit their answer under delta.reasoning, not delta.content).
            if let Some(reasoning_text) = choice
                .and_then(|c| c.get("delta"))
                .and_then(|d| d.get("reasoning"))
                .and_then(|v| v.as_str())
            {
                if !reasoning_text.is_empty() {
                    reasoning.push_str(reasoning_text);
                    on_token(reasoning_text.to_string());
                }
            }

            // Capture the final message-level reasoning as a fallback.
            if let Some(final_reasoning) = choice
                .and_then(|c| c.get("reasoning"))
                .and_then(|v| v.as_str())
            {
                if !final_reasoning.is_empty() && reasoning.is_empty() {
                    reasoning = final_reasoning.to_string();
                }
            }

            // Content chunk (existing behavior).
            if let Some(content) = choice
                .and_then(|c| c.get("delta"))
                .and_then(|d| d.get("content"))
                .and_then(|v| v.as_str())
            {
                if !content.is_empty() {
                    accumulated.push_str(content);
                    on_token(content.to_string());
                }
            }
            Ok(())
        };

        while let Some(chunk) = stream.next().await {
            let chunk = chunk.map_err(PipelineError::Request)?;
            let batch = decoder.decode_with_diagnostics(&chunk);
            if let Some(frame) = batch.malformed.first() {
                return Err(PipelineError::InvalidConfig(format!(
                    "malformed SSE data frame from OpenAI-compatible provider: {frame}"
                )));
            }
            for json_val in batch.values {
                take_frame(json_val)?;
            }
        }

        // Flush remaining SSE buffer
        let tail = decoder.flush_with_diagnostics();
        if let Some(frame) = tail.malformed.first() {
            return Err(PipelineError::InvalidConfig(format!(
                "malformed trailing SSE data frame from OpenAI-compatible provider: {frame}"
            )));
        }
        for json_val in tail.values {
            take_frame(json_val)?;
        }
        // Some compatible servers leave out the `[DONE]` line, others the finish
        // reason. Either one will do.
        if !decoder.is_done() {
            watch.finish()?;
        }

        // When reasoning consumed the entire token budget (hy3 behavior), content
        // is empty/None and the full answer lives in the reasoning stream. Use it
        // so the node receives usable text instead of an empty string.
        let text = if accumulated.is_empty() && !reasoning.is_empty() {
            reasoning
        } else {
            accumulated
        };

        Ok(LlmResponse {
            text,
            status,
            metadata: None,
            provider_meta: ProviderMeta::default(),
            token_usage,
            finish_reason: None,
            ttft_ms: None,
            cache_hit: false,
        })
    }

    fn name(&self) -> &'static str {
        "openai"
    }

    fn supports_streaming(&self) -> bool {
        true
    }

    fn supports_json_schema(&self) -> bool {
        true
    }

    fn supports_tools(&self) -> bool {
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::backend::{ChatMessage, Role};
    use crate::client::LlmConfig;

    fn test_request() -> LlmRequest {
        LlmRequest {
            model: "gpt-4o".into(),
            system_prompt: None,
            prompt: "Why is the sky blue?".into(),
            messages: Vec::new(),
            config: LlmConfig::default(),
            constraint: crate::GenerationConstraint::default(),
            max_tokens_limit: None,
            stream: false,
            request_timeout: None,
        }
    }

    #[test]
    fn test_openai_backend_chat_payload() {
        let mut request = test_request();
        request.system_prompt = Some("You are a helpful assistant.".into());

        let body = OpenAiBackend::build_body(&request, false, None);

        assert_eq!(body["model"], "gpt-4o");
        assert_eq!(body["temperature"], 0.7);
        assert_eq!(body["max_tokens"], 2048);
        assert_eq!(body["stream"], false);

        let messages = match body["messages"].as_array() {
            Some(messages) => messages,
            None => panic!("messages"),
        };
        assert_eq!(messages.len(), 2);
        assert_eq!(messages[0]["role"], "system");
        assert_eq!(messages[0]["content"], "You are a helpful assistant.");
        assert_eq!(messages[1]["role"], "user");
        assert_eq!(messages[1]["content"], "Why is the sky blue?");

        // No response_format when json_mode is false
        assert!(body.get("response_format").is_none());
    }

    #[test]
    fn test_openai_backend_json_mode() {
        let mut request = test_request();
        request.config.json_mode = true;

        let body = OpenAiBackend::build_body(&request, false, None);
        let rf = match body.get("response_format") {
            Some(rf) => rf,
            None => panic!("response_format"),
        };
        assert_eq!(rf["type"], "json_object");
    }

    #[test]
    fn test_openai_backend_no_system() {
        let request = test_request();
        let body = OpenAiBackend::build_body(&request, false, None);

        let messages = match body["messages"].as_array() {
            Some(messages) => messages,
            None => panic!("messages"),
        };
        assert_eq!(messages.len(), 1);
        assert_eq!(messages[0]["role"], "user");
    }

    #[test]
    fn test_openai_backend_thinking_skipped() {
        let mut request = test_request();
        request.config.thinking = true;

        let body = OpenAiBackend::build_body(&request, false, None);
        // thinking/extended_thinking should NOT appear in the body
        assert!(body.get("thinking").is_none());
        assert!(body.get("extended_thinking").is_none());
    }

    #[test]
    fn test_openai_backend_custom_options_skipped() {
        let mut request = test_request();
        request.config.options = Some(json!({"top_p": 0.9}));

        let body = OpenAiBackend::build_body(&request, false, None);
        // Custom Ollama options should not appear
        assert!(body.get("options").is_none());
        assert!(body.get("top_p").is_none());
    }

    #[test]
    fn test_openai_backend_auth_header() {
        let backend = OpenAiBackend::new()
            .with_api_key("sk-test123")
            .with_organization("org-abc");

        let client = Client::new();
        let body = json!({"test": true});
        let req = match backend
            .build_http_request(
                &client,
                "https://api.openai.com/v1/chat/completions",
                &body,
                None,
            )
            .build()
        {
            Ok(req) => req,
            Err(err) => panic!("build request: {err}"),
        };

        let auth = match req.headers().get("Authorization") {
            Some(auth) => auth,
            None => panic!("auth header"),
        };
        assert_eq!(auth, "Bearer sk-test123");

        let org = match req.headers().get("OpenAI-Organization") {
            Some(org) => org,
            None => panic!("org header"),
        };
        assert_eq!(org, "org-abc");
    }

    #[test]
    fn test_openai_backend_no_auth() {
        let backend = OpenAiBackend::new();

        let client = Client::new();
        let body = json!({"test": true});
        let req = match backend
            .build_http_request(
                &client,
                "https://api.openai.com/v1/chat/completions",
                &body,
                None,
            )
            .build()
        {
            Ok(req) => req,
            Err(err) => panic!("build request: {err}"),
        };

        assert!(req.headers().get("Authorization").is_none());
        assert!(req.headers().get("OpenAI-Organization").is_none());
    }

    #[test]
    fn test_openai_backend_streaming_body() {
        let request = test_request();
        let body = OpenAiBackend::build_body(&request, true, None);
        assert_eq!(body["stream"], true);
    }

    #[test]
    fn test_openai_backend_with_history() {
        let mut request = test_request();
        request.system_prompt = Some("Be helpful.".into());
        request.messages = vec![
            ChatMessage {
                role: Role::User,
                content: "What is 2+2?".into(),
            },
            ChatMessage {
                role: Role::Assistant,
                content: "4".into(),
            },
            ChatMessage {
                role: Role::User,
                content: "And 3+3?".into(),
            },
        ];

        let body = OpenAiBackend::build_body(&request, false, None);
        let messages = match body["messages"].as_array() {
            Some(messages) => messages,
            None => panic!("messages"),
        };
        // system + 3 history messages
        assert_eq!(messages.len(), 4);
        assert_eq!(messages[0]["role"], "system");
        assert_eq!(messages[1]["content"], "What is 2+2?");
        assert_eq!(messages[2]["content"], "4");
        assert_eq!(messages[3]["content"], "And 3+3?");
    }

    #[test]
    fn test_debug_redacts_api_key() {
        let backend = OpenAiBackend::new().with_api_key("sk-1234567890abcdef");
        let debug_output = format!("{:?}", backend);
        assert!(
            !debug_output.contains("1234567890abcdef"),
            "API key must not appear in Debug output"
        );
        assert!(
            debug_output.contains("sk-123"),
            "Prefix should be visible for identification"
        );
        assert!(
            debug_output.contains("***"),
            "Redaction marker must be present"
        );
    }

    #[test]
    fn test_debug_no_key() {
        let backend = OpenAiBackend::new();
        let debug_output = format!("{:?}", backend);
        assert!(
            debug_output.contains("None"),
            "No-key case should show None"
        );
    }

    #[test]
    fn test_has_api_key() {
        let without = OpenAiBackend::new();
        assert!(!without.has_api_key());
        let with = OpenAiBackend::new().with_api_key("sk-test");
        assert!(with.has_api_key());
    }

    #[test]
    fn test_has_organization() {
        let without = OpenAiBackend::new();
        assert!(!without.has_organization());
        let with = OpenAiBackend::new().with_organization("org-abc");
        assert!(with.has_organization());
    }

    #[test]
    fn grammar_and_regex_constraints_are_rejected_not_ignored() {
        let backend = OpenAiBackend::new();
        let mut request = test_request();
        request.constraint = GenerationConstraint::Grammar("start: \"yes\" | \"no\"".into());
        let Err(error) = backend.validate_request(&request) else {
            panic!("grammar constraint must be rejected");
        };
        assert!(matches!(error, PipelineError::UnsupportedConstraint { .. }));

        request.constraint = GenerationConstraint::Regex("^[a-z]+$".into());
        assert!(backend.validate_request(&request).is_err());

        request.constraint =
            GenerationConstraint::JsonSchema(serde_json::json!({"type": "object"}));
        assert!(backend.validate_request(&request).is_ok());
    }
}
