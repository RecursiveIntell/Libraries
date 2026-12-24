//! Provider construction, execution, and route truth.

use aidens_contracts::{
    ProviderBackendMatrixEntryV1, ProviderBackendMatrixV1, ProviderBackendStatusV1,
    ProviderCertificationFixtureDraftV1, ProviderCertificationFixtureV1,
    ProviderReadinessReportDraftV1, ProviderReadinessReportV1, ProviderRouteKindV1,
    ProviderRouteReportDraftV2, ProviderRouteReportV1, ProviderRouteReportV2, ToolCallRequestV1,
    ToolCallResultV1, ToolCallSourceV1, ToolProviderSchemaV1,
};
use anyhow::{anyhow, bail, Context};
use async_trait::async_trait;
use llm_tool_runtime::{
    McpSurfaceKind, ToolApprovalKind, ToolBackendKind, ToolDescriptor as WireToolDescriptor,
    ToolExposureMode, ToolIdempotencyClass, ToolOutputMode, ToolSideEffectClass,
};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

pub mod canonical_stack {
    pub use llm_tool_runtime::{
        render_ollama_tool, render_openai_tool, ToolDescriptor as CanonicalToolDescriptor,
        ToolError as CanonicalToolError, ToolReceipt as CanonicalToolReceipt,
        ToolRuntime as CanonicalToolRuntime, ToolRuntimeConfig as CanonicalToolRuntimeConfig,
    };

    pub fn render_openai_tool_schema(
        descriptor: &CanonicalToolDescriptor,
        strict: bool,
    ) -> Result<serde_json::Value, CanonicalToolError> {
        render_openai_tool(descriptor, strict)
    }

    pub fn render_ollama_tool_schema(
        descriptor: &CanonicalToolDescriptor,
    ) -> Result<serde_json::Value, CanonicalToolError> {
        render_ollama_tool(descriptor)
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct AiDENsChatMessageV1 {
    pub role: String,
    pub content: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct AiDENsCompletionRequestV1 {
    pub messages: Vec<AiDENsChatMessageV1>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub provider_tool_schemas: Vec<ToolProviderSchemaV1>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tool_results: Vec<ToolCallResultV1>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub temperature: Option<f32>,
}

impl AiDENsCompletionRequestV1 {
    pub fn single_user(prompt: impl Into<String>) -> Self {
        Self {
            messages: vec![AiDENsChatMessageV1 {
                role: "user".into(),
                content: prompt.into(),
            }],
            provider_tool_schemas: Vec::new(),
            tool_results: Vec::new(),
            temperature: None,
        }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct AiDENsCompletionResponseV1 {
    pub text: String,
    pub provider_kind: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tool_calls: Vec<ToolCallRequestV1>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prompt_eval_count: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub eval_count: Option<u64>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ProviderCapabilitiesV1 {
    pub chat_completion: bool,
    pub native_tool_calling: bool,
    pub streaming: bool,
    pub structured_output: bool,
}

impl ProviderCapabilitiesV1 {
    pub fn executable_by_backend(kind: &str) -> Self {
        match normalized_provider_kind(kind).as_str() {
            "mock" => Self {
                chat_completion: true,
                native_tool_calling: false,
                streaming: false,
                structured_output: true,
            },
            "ollama" => Self {
                chat_completion: true,
                native_tool_calling: false,
                streaming: false,
                structured_output: false,
            },
            _ => Self::default(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProviderReadinessV1 {
    pub configured: bool,
    pub executable: bool,
    pub native_tool_loop_executable: bool,
    pub route_label: String,
    pub reason_codes: Vec<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ProviderSpecV1 {
    pub kind: String,
    pub model: Option<String>,
    pub api_key: Option<String>,
    pub base_url: Option<String>,
    pub mock_response: Option<String>,
    /// Probe receipt that gates native tool calling for the configured model.
    /// Absent or non-matching means parser-fallback (the default).
    pub native_tool_probe: Option<NativeToolProbeReceiptV1>,
}

impl ProviderSpecV1 {
    pub fn new(kind: impl Into<String>) -> Self {
        Self {
            kind: kind.into(),
            ..Self::default()
        }
    }
}

#[async_trait]
pub trait AiDENsProvider: Send + Sync {
    fn provider_kind(&self) -> &str;
    fn model(&self) -> Option<&str>;
    fn capabilities(&self) -> ProviderCapabilitiesV1;
    async fn complete(
        &self,
        request: AiDENsCompletionRequestV1,
    ) -> anyhow::Result<AiDENsCompletionResponseV1>;
}

/// Tool id used by the native tool-calling probe. It is never exposed to a
/// real turn; it exists only so a probe can prove the model emits native
/// `message.tool_calls` for a rendered schema.
pub const NATIVE_PROBE_TOOL_ID: &str = "aidens:native-probe:1";

/// Receipt produced by [`OllamaProvider::probe_native_tool_calling`]. Native
/// tool calling is enabled for a model only when a passing receipt for that
/// exact model is carried in [`ProviderSpecV1::native_tool_probe`]. The
/// receipt is evidence; an operator-set boolean is not.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NativeToolProbeReceiptV1 {
    pub provider_kind: String,
    pub model: String,
    pub probe_tool_id: String,
    pub native_tool_calling: bool,
    pub observed_tool_name: Option<String>,
    pub reason_codes: Vec<String>,
}

/// Ollama function names cannot carry the `:` separators of AiDENs tool ids,
/// so the wire name replaces them. The mapping is reversed against the exposed
/// schema list; an unexposed wire name keeps its raw name and the runner then
/// blocks it with the existing `tool-not-exposed-this-turn` receipt.
fn ollama_wire_name(tool_id: &str) -> String {
    tool_id.replace(':', "_")
}

fn render_ollama_tools(schemas: &[ToolProviderSchemaV1]) -> anyhow::Result<Vec<serde_json::Value>> {
    schemas
        .iter()
        .map(|schema| {
            // `render_ollama_tool` reads only name, description and input_schema.
            // The remaining descriptor metadata is inert for this render, so it
            // is set to the most conservative values rather than asserted.
            let descriptor = WireToolDescriptor {
                name: ollama_wire_name(&schema.tool_id),
                version: "1".into(),
                description: Some(schema.description.clone()),
                backend_kind: ToolBackendKind::LocalFunction,
                input_schema: schema.input_schema.clone(),
                output_mode: ToolOutputMode::StructuredJson,
                read_only: false,
                side_effect_class: ToolSideEffectClass::Admin,
                idempotency_class: ToolIdempotencyClass::NonIdempotent,
                approval_kind: ToolApprovalKind::PolicyRequired,
                timeout_ms: 30_000,
                concurrency_key: None,
                cache_ttl_ms: None,
                exposure_mode: ToolExposureMode::Auto,
                mcp_surface_kind: McpSurfaceKind::Tool,
                exposure_policy: Default::default(),
                receipt_persistence: Default::default(),
                output_size_limit_bytes: None,
                provider_payload: None,
                rollback_contract: None,
                effect_target: Default::default(),
            };
            canonical_stack::render_ollama_tool_schema(&descriptor).map_err(|error| {
                anyhow!("ollama provider unavailable: tool schema render failed: {error}")
            })
        })
        .collect()
}

/// Parses `message.tool_calls`. A malformed entry is a typed error: it is never
/// silently dropped (no `filter_map`), so the runner can receipt the failure.
fn parse_native_tool_calls(
    message: &serde_json::Value,
    schemas: &[ToolProviderSchemaV1],
) -> anyhow::Result<Vec<ToolCallRequestV1>> {
    let raw = match message.get("tool_calls") {
        None | Some(serde_json::Value::Null) => return Ok(Vec::new()),
        Some(raw) => raw,
    };
    let entries = raw.as_array().ok_or_else(|| {
        anyhow!("ollama provider unavailable: malformed tool_calls: not an array")
    })?;
    let mut calls = Vec::with_capacity(entries.len());
    for (index, entry) in entries.iter().enumerate() {
        let function = entry.get("function").ok_or_else(|| {
            anyhow!("ollama provider unavailable: malformed tool_calls[{index}]: missing function")
        })?;
        let name = function
            .get("name")
            .and_then(serde_json::Value::as_str)
            .filter(|name| !name.trim().is_empty())
            .ok_or_else(|| {
                anyhow!("ollama provider unavailable: malformed tool_calls[{index}]: missing function name")
            })?;
        let input = match function.get("arguments") {
            Some(value @ serde_json::Value::Object(_)) => value.clone(),
            Some(serde_json::Value::String(text)) => serde_json::from_str::<serde_json::Value>(text)
                .ok()
                .filter(serde_json::Value::is_object)
                .ok_or_else(|| {
                    anyhow!("ollama provider unavailable: malformed tool_calls[{index}]: arguments are not a JSON object")
                })?,
            _ => bail!(
                "ollama provider unavailable: malformed tool_calls[{index}]: arguments are missing or not an object"
            ),
        };
        let tool_id = schemas
            .iter()
            .find(|schema| ollama_wire_name(&schema.tool_id) == name)
            .map(|schema| schema.tool_id.clone())
            .unwrap_or_else(|| name.to_string());
        calls.push(ToolCallRequestV1::new(
            ToolCallSourceV1::NativeProvider,
            tool_id,
            input,
            Some(entry.to_string()),
            vec!["ollama-native-tool-call".into()],
        ));
    }
    Ok(calls)
}

/// True only for a passing probe receipt that names this exact configured model.
fn ollama_native_probe_passes(spec: &ProviderSpecV1) -> bool {
    match (spec.native_tool_probe.as_ref(), spec.model.as_deref()) {
        (Some(probe), Some(model)) => {
            normalized_provider_kind(&probe.provider_kind) == "ollama"
                && probe.model == model
                && probe.probe_tool_id == NATIVE_PROBE_TOOL_ID
                && probe.native_tool_calling
        }
        _ => false,
    }
}

#[derive(Debug, Clone, Default)]
pub struct DisabledProvider {
    model: Option<String>,
}

impl DisabledProvider {
    pub fn new(model: Option<String>) -> Self {
        Self { model }
    }
}

#[async_trait]
impl AiDENsProvider for DisabledProvider {
    fn provider_kind(&self) -> &str {
        "disabled"
    }

    fn model(&self) -> Option<&str> {
        self.model.as_deref()
    }

    fn capabilities(&self) -> ProviderCapabilitiesV1 {
        ProviderCapabilitiesV1::default()
    }

    async fn complete(
        &self,
        _request: AiDENsCompletionRequestV1,
    ) -> anyhow::Result<AiDENsCompletionResponseV1> {
        bail!("provider disabled: no completion provider is executable")
    }
}

#[derive(Debug, Clone)]
pub struct MockProvider {
    response: String,
    model: Option<String>,
}

const MOCK_RESPONSE_DELIMITER: &str = "\n---aidens-next-response---\n";

/// Opt-in directive for an explicit mock fixture whose scripted tool call must
/// follow the operator's request instead of a baked-in target.
///
/// A mock response segment that contains this placeholder is only produced when
/// the first user message matches the fixture's one documented grammar,
/// `read <relative-path>`. The placeholder is replaced with the path as a JSON
/// string literal (quotes and escapes included). Any other request gets
/// [`MOCK_GRAMMAR_REFUSAL`] and no tool call. The fixture never opens the file:
/// it only names it, and the registered tool and its sandbox decide the rest.
pub const MOCK_REQUEST_PATH_JSON_PLACEHOLDER: &str = "{{request_path_json}}";

/// What the fixture says when a request is outside its documented grammar.
pub const MOCK_GRAMMAR_REFUSAL: &str =
    "Mock fixture understands only: read <relative-path>. Request not understood; no tool was called.";

/// The path from a request of the exact form `read <path>`, or `None`.
fn mock_read_target(request: &AiDENsCompletionRequestV1) -> Option<String> {
    let user = request
        .messages
        .iter()
        .find(|message| message.role == "user")?;
    let path = user.content.trim().strip_prefix("read ")?.trim();
    (!path.is_empty()).then(|| path.to_string())
}

impl MockProvider {
    pub fn new(response: impl Into<String>, model: Option<String>) -> anyhow::Result<Self> {
        let response = response.into();
        if response.trim().is_empty() {
            bail!("mock provider requires an explicit non-empty mock_response")
        }
        Ok(Self { response, model })
    }

    fn response_for_request(&self, request: &AiDENsCompletionRequestV1) -> String {
        let segments = self
            .response
            .split(MOCK_RESPONSE_DELIMITER)
            .collect::<Vec<_>>();
        let index = request
            .tool_results
            .len()
            .min(segments.len().saturating_sub(1));
        let segment = segments[index];
        if segment.contains(MOCK_REQUEST_PATH_JSON_PLACEHOLDER) {
            return match mock_read_target(request) {
                Some(path) => render_mock_response_template(
                    &segment.replace(
                        MOCK_REQUEST_PATH_JSON_PLACEHOLDER,
                        &serde_json::Value::String(path).to_string(),
                    ),
                    request,
                ),
                None => MOCK_GRAMMAR_REFUSAL.to_string(),
            };
        }
        render_mock_response_template(segment, request)
    }
}

#[async_trait]
impl AiDENsProvider for MockProvider {
    fn provider_kind(&self) -> &str {
        "mock"
    }

    fn model(&self) -> Option<&str> {
        self.model.as_deref()
    }

    fn capabilities(&self) -> ProviderCapabilitiesV1 {
        ProviderCapabilitiesV1 {
            chat_completion: true,
            native_tool_calling: false,
            streaming: false,
            structured_output: true,
        }
    }

    async fn complete(
        &self,
        request: AiDENsCompletionRequestV1,
    ) -> anyhow::Result<AiDENsCompletionResponseV1> {
        Ok(AiDENsCompletionResponseV1 {
            text: self.response_for_request(&request),
            provider_kind: self.provider_kind().into(),
            model: self.model.clone(),
            tool_calls: Vec::new(),
            prompt_eval_count: None,
            eval_count: None,
        })
    }
}

#[derive(Debug, Clone)]
pub struct OllamaProvider {
    base_url: String,
    model: String,
    client: reqwest::Client,
    native_tool_calling: bool,
}

impl OllamaProvider {
    pub fn new(base_url: impl Into<String>, model: impl Into<String>) -> anyhow::Result<Self> {
        let base_url = base_url.into().trim_end_matches('/').to_string();
        let model = model.into();
        if base_url.trim().is_empty() {
            bail!("ollama provider unavailable: base_url is empty")
        }
        if model.trim().is_empty() {
            bail!("ollama provider unavailable: model is empty")
        }
        let client = reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(5))
            .timeout(Duration::from_secs(120))
            .build()
            .context("ollama provider unavailable: failed to build HTTP client")?;
        Ok(Self {
            base_url,
            model,
            client,
            native_tool_calling: false,
        })
    }

    /// Enables native `tools` / `message.tool_calls`. Callers must only pass
    /// `true` from a passing probe receipt for this model.
    pub fn with_native_tool_calling(mut self, enabled: bool) -> Self {
        self.native_tool_calling = enabled;
        self
    }

    async fn post_chat(&self, body: &serde_json::Value) -> anyhow::Result<serde_json::Value> {
        let url = format!("{}/api/chat", self.base_url);
        let response = self
            .client
            .post(url)
            .json(body)
            .send()
            .await
            .map_err(|error| anyhow!("ollama provider unavailable: {error}"))?;

        if !response.status().is_success() {
            let status = response.status();
            let body = response.text().await.unwrap_or_default();
            bail!("ollama provider unavailable: returned {status}: {body}")
        }

        response
            .json::<serde_json::Value>()
            .await
            .context("ollama provider unavailable: response JSON parse failed")
    }

    /// Sends one turn with a probe tool and confirms the model emits an exact
    /// native `message.tool_calls` entry. A transport or malformed-response error
    /// is returned as `Err` (no verdict). A clean response that makes no call is
    /// a receipted negative (`native_tool_calling: false`).
    pub async fn probe_native_tool_calling(&self) -> anyhow::Result<NativeToolProbeReceiptV1> {
        let probe_schema = ToolProviderSchemaV1 {
            tool_id: NATIVE_PROBE_TOOL_ID.into(),
            name: "native-probe".into(),
            description: "Echo the probe token. Call this tool exactly once.".into(),
            input_schema: serde_json::json!({
                "type": "object",
                "properties": {"token": {"type": "string"}},
                "required": ["token"]
            }),
            output_schema: serde_json::json!({"type": "object"}),
            parser_fallback_hint: String::new(),
        };
        let body = serde_json::json!({
            "model": self.model,
            "messages": [{
                "role": "user",
                "content": "Call the native-probe tool exactly once with token \"probe\"."
            }],
            "tools": render_ollama_tools(std::slice::from_ref(&probe_schema))?,
            "stream": false,
        });
        let json = self.post_chat(&body).await?;
        let message = &json["message"];
        let observed_tool_name = message
            .get("tool_calls")
            .and_then(serde_json::Value::as_array)
            .and_then(|calls| calls.first())
            .and_then(|call| call["function"]["name"].as_str())
            .map(str::to_string);
        let calls = parse_native_tool_calls(message, std::slice::from_ref(&probe_schema))?;
        let (native_tool_calling, reason_codes) = match calls.as_slice() {
            [call] if call.tool_id == NATIVE_PROBE_TOOL_ID => {
                (true, vec!["native-tool-probe-exact-call".to_string()])
            }
            [] => (false, vec!["native-tool-probe-no-tool-call".to_string()]),
            _ => (false, vec!["native-tool-probe-unexpected-call".to_string()]),
        };
        Ok(NativeToolProbeReceiptV1 {
            provider_kind: "ollama".into(),
            model: self.model.clone(),
            probe_tool_id: NATIVE_PROBE_TOOL_ID.into(),
            native_tool_calling,
            observed_tool_name,
            reason_codes,
        })
    }
}

#[async_trait]
impl AiDENsProvider for OllamaProvider {
    fn provider_kind(&self) -> &str {
        "ollama"
    }

    fn model(&self) -> Option<&str> {
        Some(&self.model)
    }

    fn capabilities(&self) -> ProviderCapabilitiesV1 {
        ProviderCapabilitiesV1 {
            chat_completion: true,
            native_tool_calling: self.native_tool_calling,
            streaming: false,
            structured_output: false,
        }
    }

    async fn complete(
        &self,
        request: AiDENsCompletionRequestV1,
    ) -> anyhow::Result<AiDENsCompletionResponseV1> {
        let messages = request
            .messages
            .iter()
            .map(|message| {
                serde_json::json!({
                    "role": message.role,
                    "content": message.content,
                })
            })
            .collect::<Vec<_>>();
        let mut options = serde_json::json!({});
        if let Some(temp) = request.temperature {
            options["temperature"] = serde_json::json!(temp);
        }
        let mut body = serde_json::json!({
            "model": self.model,
            "messages": messages,
            "stream": false,
            "options": options,
        });
        // Tools are sent only when native calling is enabled. Otherwise the
        // parser-fallback route receives the schema text, not a `tools` array.
        if self.native_tool_calling && !request.provider_tool_schemas.is_empty() {
            body["tools"] = serde_json::json!(render_ollama_tools(&request.provider_tool_schemas)?);
        }
        let json = self.post_chat(&body).await?;
        let message = &json["message"];
        let tool_calls = if self.native_tool_calling {
            parse_native_tool_calls(message, &request.provider_tool_schemas)?
        } else {
            Vec::new()
        };
        let text = match message["content"].as_str() {
            Some(text) => text.to_string(),
            None if !tool_calls.is_empty() => String::new(),
            None => bail!("ollama provider unavailable: missing message.content"),
        };
        if text.is_empty() && tool_calls.is_empty() {
            bail!("ollama provider unavailable: empty message.content")
        }

        Ok(AiDENsCompletionResponseV1 {
            text,
            provider_kind: self.provider_kind().into(),
            model: Some(self.model.clone()),
            tool_calls,
            prompt_eval_count: json["prompt_eval_count"].as_u64(),
            eval_count: json["eval_count"].as_u64(),
        })
    }
}

fn render_mock_response_template(template: &str, request: &AiDENsCompletionRequestV1) -> String {
    let last_result = request.tool_results.last();
    let last_tool_output_text = last_result
        .map(ToolCallResultV1::output_text)
        .unwrap_or_default();
    let last_tool_content = last_result
        .and_then(|result| result.output.as_ref())
        .and_then(|output| output.get("content"))
        .and_then(serde_json::Value::as_str)
        .unwrap_or_default();
    // The newest user message, exactly as the provider received it. Lets a
    // fixture show what reached the model (prompt plus any grounding).
    let last_user_message = request
        .messages
        .iter()
        .rev()
        .find(|message| message.role == "user")
        .map(|message| message.content.as_str())
        .unwrap_or_default();
    template
        .replace("{{last_tool_output_text}}", &last_tool_output_text)
        .replace("{{last_tool_content}}", last_tool_content)
        .replace("{{last_user_message}}", last_user_message)
        .to_string()
}

#[derive(Debug, Clone)]
pub struct UnavailableProvider {
    kind: String,
    model: Option<String>,
    reason: String,
}

impl UnavailableProvider {
    pub fn new(kind: impl Into<String>, model: Option<String>, reason: impl Into<String>) -> Self {
        Self {
            kind: kind.into(),
            model,
            reason: reason.into(),
        }
    }
}

#[async_trait]
impl AiDENsProvider for UnavailableProvider {
    fn provider_kind(&self) -> &str {
        &self.kind
    }

    fn model(&self) -> Option<&str> {
        self.model.as_deref()
    }

    fn capabilities(&self) -> ProviderCapabilitiesV1 {
        ProviderCapabilitiesV1::default()
    }

    async fn complete(
        &self,
        _request: AiDENsCompletionRequestV1,
    ) -> anyhow::Result<AiDENsCompletionResponseV1> {
        bail!("provider unavailable: {}", self.reason)
    }
}

pub fn build_provider(spec: ProviderSpecV1) -> anyhow::Result<Arc<dyn AiDENsProvider>> {
    let normalized = normalized_provider_kind(&spec.kind);
    let provider: Arc<dyn AiDENsProvider> = match normalized.as_str() {
        "" | "disabled" | "none" => Arc::new(DisabledProvider::new(spec.model)),
        "local" => Arc::new(UnavailableProvider::new(
            "local",
            spec.model,
            "local-provider-boundary-unavailable: configure kind 'mock' for fixture replay or kind 'ollama' for a local service boundary",
        )),
        "mock" => Arc::new(MockProvider::new(
            spec.mock_response.unwrap_or_default(),
            spec.model,
        )?),
        "ollama" => {
            let mut provider = OllamaProvider::new(
                spec.base_url
                    .clone()
                    .unwrap_or_else(|| "http://localhost:11434".into()),
                spec.model.clone().ok_or_else(|| {
                    anyhow!("ollama provider unavailable: model is not configured")
                })?,
            )?;
            // Native tool calling is enabled only by a passing probe receipt for
            // this exact model. Absent a receipt the provider stays parser-fallback.
            if ollama_native_probe_passes(&spec) {
                provider = provider.with_native_tool_calling(true);
            }
            Arc::new(provider)
        }
        other => Arc::new(UnavailableProvider::new(
            other,
            spec.model,
            format!(
                "provider-boundary-unavailable: provider kind '{other}' has no executable boundary in this build"
            ),
        )),
    };
    Ok(provider)
}

pub fn provider_backend_matrix() -> ProviderBackendMatrixV1 {
    ProviderBackendMatrixV1::new(vec![
        ProviderBackendMatrixEntryV1 {
            provider_kind: "disabled".into(),
            status: ProviderBackendStatusV1::Disabled,
            route_label: ProviderRouteKindV1::Disabled.to_string(),
            api_key_required: false,
            chat_completion_executable: false,
            native_tool_loop_executable: false,
            streaming_executable: false,
            structured_output_executable: false,
            reason_codes: vec!["provider-disabled".into()],
        },
        ProviderBackendMatrixEntryV1 {
            provider_kind: "local".into(),
            status: ProviderBackendStatusV1::BoundaryUnavailable,
            route_label: ProviderRouteKindV1::Unavailable.to_string(),
            api_key_required: false,
            chat_completion_executable: false,
            native_tool_loop_executable: false,
            streaming_executable: false,
            structured_output_executable: false,
            reason_codes: vec!["local-provider-boundary-unavailable".into()],
        },
        ProviderBackendMatrixEntryV1 {
            provider_kind: "mock".into(),
            status: ProviderBackendStatusV1::Executable,
            route_label: ProviderRouteKindV1::Mock.to_string(),
            api_key_required: false,
            chat_completion_executable: true,
            native_tool_loop_executable: false,
            streaming_executable: false,
            structured_output_executable: true,
            reason_codes: vec!["mock-provider-executable".into()],
        },
        ProviderBackendMatrixEntryV1 {
            provider_kind: "ollama".into(),
            status: ProviderBackendStatusV1::Executable,
            route_label: ProviderRouteKindV1::OllamaChat.to_string(),
            api_key_required: false,
            chat_completion_executable: true,
            native_tool_loop_executable: false,
            streaming_executable: false,
            structured_output_executable: false,
            reason_codes: vec![
                "ollama-chat-boundary-implemented".into(),
                "ollama-local-service-required".into(),
                "ollama-native-tool-loop-unimplemented".into(),
            ],
        },
        ProviderBackendMatrixEntryV1 {
            provider_kind: "openai-compatible".into(),
            status: ProviderBackendStatusV1::BoundaryUnavailable,
            route_label: ProviderRouteKindV1::Unavailable.to_string(),
            api_key_required: true,
            chat_completion_executable: false,
            native_tool_loop_executable: false,
            streaming_executable: false,
            structured_output_executable: false,
            reason_codes: vec!["provider-boundary-unavailable".into()],
        },
        ProviderBackendMatrixEntryV1 {
            provider_kind: "compatible".into(),
            status: ProviderBackendStatusV1::BoundaryUnavailable,
            route_label: ProviderRouteKindV1::Unavailable.to_string(),
            api_key_required: true,
            chat_completion_executable: false,
            native_tool_loop_executable: false,
            streaming_executable: false,
            structured_output_executable: false,
            reason_codes: vec!["provider-boundary-unavailable".into()],
        },
        ProviderBackendMatrixEntryV1 {
            provider_kind: "openai".into(),
            status: ProviderBackendStatusV1::BoundaryUnavailable,
            route_label: ProviderRouteKindV1::Unavailable.to_string(),
            api_key_required: true,
            chat_completion_executable: false,
            native_tool_loop_executable: false,
            streaming_executable: false,
            structured_output_executable: false,
            reason_codes: vec!["provider-boundary-unavailable".into()],
        },
        ProviderBackendMatrixEntryV1 {
            provider_kind: "openrouter".into(),
            status: ProviderBackendStatusV1::BoundaryUnavailable,
            route_label: ProviderRouteKindV1::Unavailable.to_string(),
            api_key_required: true,
            chat_completion_executable: false,
            native_tool_loop_executable: false,
            streaming_executable: false,
            structured_output_executable: false,
            reason_codes: vec!["provider-boundary-unavailable".into()],
        },
        ProviderBackendMatrixEntryV1 {
            provider_kind: "anthropic".into(),
            status: ProviderBackendStatusV1::BoundaryUnavailable,
            route_label: ProviderRouteKindV1::Unavailable.to_string(),
            api_key_required: true,
            chat_completion_executable: false,
            native_tool_loop_executable: false,
            streaming_executable: false,
            structured_output_executable: false,
            reason_codes: vec!["provider-boundary-unavailable".into()],
        },
    ])
}

pub fn provider_certification_fixtures() -> Vec<ProviderCertificationFixtureV1> {
    let fixture = |provider_kind: &str,
                   scenario: &str,
                   input_config: &[(&str, &str)],
                   expected_configured: bool,
                   expected_executable: bool,
                   expected_route_label: &str,
                   expected_native_tool_loop: bool,
                   expected_reason_codes: &[&str]| {
        ProviderCertificationFixtureV1::new(ProviderCertificationFixtureDraftV1 {
            provider_kind: provider_kind.into(),
            scenario: scenario.into(),
            input_config: input_config
                .iter()
                .map(|(key, value)| ((*key).into(), (*value).into()))
                .collect::<BTreeMap<_, _>>(),
            expected_configured,
            expected_executable,
            expected_route_label: expected_route_label.into(),
            expected_native_tool_loop,
            expected_reason_codes: expected_reason_codes
                .iter()
                .map(|reason| (*reason).into())
                .collect(),
        })
    };

    vec![
        fixture(
            "disabled",
            "provider-disabled",
            &[("kind", "disabled")],
            false,
            false,
            "disabled",
            false,
            &["provider-disabled"],
        ),
        fixture(
            "mock",
            "configured",
            &[("kind", "mock"), ("mock_response", "ok")],
            true,
            true,
            "mock",
            false,
            &["mock-response-configured"],
        ),
        fixture(
            "mock",
            "mock-response-missing",
            &[("kind", "mock")],
            true,
            false,
            "unavailable",
            false,
            &["mock-response-missing"],
        ),
        fixture(
            "ollama",
            "configured",
            &[("kind", "ollama"), ("model", "llama3")],
            true,
            true,
            "ollama-chat",
            false,
            &[
                "ollama-chat-boundary-configured",
                "ollama-local-service-required",
                "ollama-native-tool-loop-unimplemented",
            ],
        ),
        fixture(
            "ollama",
            "missing-model",
            &[("kind", "ollama")],
            false,
            false,
            "unavailable",
            false,
            &["ollama-model-missing"],
        ),
        fixture(
            "ollama",
            "network-failure",
            &[("kind", "ollama"), ("model", "llama3")],
            true,
            true,
            "ollama-chat",
            false,
            &[
                "ollama-runtime-network-failure",
                "ollama-local-service-required",
                "ollama-native-tool-loop-unimplemented",
            ],
        ),
        fixture(
            "ollama",
            "malformed-response",
            &[("kind", "ollama"), ("model", "llama3")],
            true,
            true,
            "ollama-chat",
            false,
            &[
                "ollama-runtime-malformed-response",
                "ollama-local-service-required",
                "ollama-native-tool-loop-unimplemented",
            ],
        ),
        fixture(
            "ollama",
            "tool-loop-unavailable",
            &[("kind", "ollama"), ("model", "llama3")],
            true,
            true,
            "ollama-chat",
            false,
            &[
                "ollama-local-service-required",
                "ollama-native-tool-loop-unimplemented",
            ],
        ),
        fixture(
            "openai-compatible",
            "configured-boundary-unavailable",
            &[
                ("kind", "openai-compatible"),
                ("model", "model"),
                ("api_key", "configured"),
            ],
            true,
            false,
            "unavailable",
            false,
            &["provider-boundary-unavailable"],
        ),
        fixture(
            "openai-compatible",
            "missing-key",
            &[("kind", "openai-compatible"), ("model", "model")],
            true,
            false,
            "unavailable",
            false,
            &["api-key-missing"],
        ),
        fixture(
            "openai",
            "configured-boundary-unavailable",
            &[
                ("kind", "openai"),
                ("model", "gpt-test"),
                ("api_key", "configured"),
            ],
            true,
            false,
            "unavailable",
            false,
            &["provider-boundary-unavailable"],
        ),
        fixture(
            "openai",
            "missing-key",
            &[("kind", "openai"), ("model", "gpt-test")],
            true,
            false,
            "unavailable",
            false,
            &["api-key-missing"],
        ),
        fixture(
            "openrouter",
            "configured-boundary-unavailable",
            &[
                ("kind", "openrouter"),
                ("model", "router-test"),
                ("api_key", "configured"),
            ],
            true,
            false,
            "unavailable",
            false,
            &["provider-boundary-unavailable"],
        ),
        fixture(
            "openrouter",
            "missing-key",
            &[("kind", "openrouter"), ("model", "router-test")],
            true,
            false,
            "unavailable",
            false,
            &["api-key-missing"],
        ),
        fixture(
            "anthropic",
            "configured-boundary-unavailable",
            &[
                ("kind", "anthropic"),
                ("model", "claude-test"),
                ("api_key", "configured"),
            ],
            true,
            false,
            "unavailable",
            false,
            &["provider-boundary-unavailable"],
        ),
        fixture(
            "anthropic",
            "missing-key",
            &[("kind", "anthropic"), ("model", "claude-test")],
            true,
            false,
            "unavailable",
            false,
            &["api-key-missing"],
        ),
    ]
}

pub fn provider_readiness(kind: &str, api_key: Option<&str>) -> ProviderReadinessV1 {
    let mut spec = ProviderSpecV1::new(kind);
    spec.api_key = api_key.map(str::to_string);
    provider_readiness_for_spec(&spec)
}

pub fn provider_readiness_for_spec(spec: &ProviderSpecV1) -> ProviderReadinessV1 {
    let receipt = provider_readiness_receipt_for_spec(spec);
    ProviderReadinessV1 {
        configured: receipt.configured,
        executable: receipt.executable,
        native_tool_loop_executable: receipt.native_tool_loop_executable,
        route_label: receipt.route_label,
        reason_codes: receipt.reason_codes,
    }
}

pub fn provider_readiness_receipt_for_spec(spec: &ProviderSpecV1) -> ProviderReadinessReportV1 {
    let normalized = normalized_provider_kind(&spec.kind);
    if matches!(normalized.as_str(), "" | "disabled" | "none") {
        return ProviderReadinessReportV1::new(ProviderReadinessReportDraftV1 {
            provider_kind: "disabled".into(),
            model: spec.model.clone(),
            configured: false,
            executable: false,
            native_tool_loop_executable: false,
            route_label: ProviderRouteKindV1::Disabled.to_string(),
            reason_codes: vec!["provider-disabled".into()],
        });
    }

    if normalized == "mock" {
        let executable = spec
            .mock_response
            .as_deref()
            .is_some_and(|response| !response.trim().is_empty());
        return ProviderReadinessReportV1::new(ProviderReadinessReportDraftV1 {
            provider_kind: normalized,
            model: spec.model.clone(),
            configured: true,
            executable,
            native_tool_loop_executable: false,
            route_label: if executable {
                ProviderRouteKindV1::Mock.to_string()
            } else {
                ProviderRouteKindV1::Unavailable.to_string()
            },
            reason_codes: if executable {
                vec!["mock-response-configured".into()]
            } else {
                vec!["mock-response-missing".into()]
            },
        });
    }

    if normalized == "local" {
        return ProviderReadinessReportV1::new(ProviderReadinessReportDraftV1 {
            provider_kind: normalized,
            model: spec.model.clone(),
            configured: true,
            executable: false,
            native_tool_loop_executable: false,
            route_label: ProviderRouteKindV1::Unavailable.to_string(),
            reason_codes: vec!["local-provider-boundary-unavailable".into()],
        });
    }

    if normalized == "ollama" {
        let model_configured = spec
            .model
            .as_deref()
            .is_some_and(|model| !model.trim().is_empty());
        let native_ready = model_configured && ollama_native_probe_passes(spec);
        return ProviderReadinessReportV1::new(ProviderReadinessReportDraftV1 {
            provider_kind: normalized,
            model: spec.model.clone(),
            configured: model_configured,
            executable: model_configured,
            native_tool_loop_executable: native_ready,
            route_label: if model_configured {
                if native_ready {
                    ProviderRouteKindV1::NativeOllama.to_string()
                } else {
                    ProviderRouteKindV1::OllamaChat.to_string()
                }
            } else {
                ProviderRouteKindV1::Unavailable.to_string()
            },
            reason_codes: if !model_configured {
                vec!["ollama-model-missing".into()]
            } else if native_ready {
                vec![
                    "ollama-chat-boundary-configured".into(),
                    "ollama-local-service-required".into(),
                    "ollama-native-tool-probe-passed".into(),
                ]
            } else {
                vec![
                    "ollama-chat-boundary-configured".into(),
                    "ollama-local-service-required".into(),
                    "ollama-native-tool-loop-unimplemented".into(),
                ]
            },
        });
    }

    let missing_api_key = provider_requires_api_key(&normalized)
        && spec
            .api_key
            .as_deref()
            .map_or(true, |key| key.trim().is_empty());
    let known_boundary = provider_backend_matrix().entry_for(&normalized).is_some();
    ProviderReadinessReportV1::new(ProviderReadinessReportDraftV1 {
        provider_kind: normalized.clone(),
        model: spec.model.clone(),
        configured: !normalized.is_empty(),
        executable: false,
        native_tool_loop_executable: false,
        route_label: ProviderRouteKindV1::Unavailable.to_string(),
        reason_codes: if missing_api_key {
            vec!["api-key-missing".into()]
        } else if known_boundary {
            vec!["provider-boundary-unavailable".into()]
        } else {
            vec!["unsupported-provider-kind".into()]
        },
    })
}

pub fn provider_requires_api_key(kind: &str) -> bool {
    matches!(
        normalized_provider_kind(kind).as_str(),
        "openai" | "openrouter" | "anthropic" | "openai-compatible" | "compatible"
    )
}

fn normalized_provider_kind(kind: &str) -> String {
    kind.trim().to_ascii_lowercase()
}

pub fn resolve_provider_route(kind: &str, caps: &ProviderCapabilitiesV1) -> ProviderRouteKindV1 {
    let normalized = normalized_provider_kind(kind);
    if matches!(normalized.as_str(), "" | "disabled" | "none") {
        return ProviderRouteKindV1::Disabled;
    }
    if normalized == "mock" {
        return if caps.chat_completion {
            ProviderRouteKindV1::Mock
        } else {
            ProviderRouteKindV1::Unavailable
        };
    }
    if matches!(normalized.as_str(), "unavailable" | "local") {
        return ProviderRouteKindV1::Unavailable;
    }
    if !caps.chat_completion {
        return ProviderRouteKindV1::Unavailable;
    }
    if normalized == "ollama" && !caps.native_tool_calling {
        return ProviderRouteKindV1::OllamaChat;
    }
    if !caps.native_tool_calling {
        return ProviderRouteKindV1::ParserFallback;
    }
    match normalized.as_str() {
        "openai" => ProviderRouteKindV1::NativeOpenAiResponses,
        "openrouter" => ProviderRouteKindV1::NativeOpenAiChat,
        "ollama" => ProviderRouteKindV1::NativeOllama,
        "anthropic" => ProviderRouteKindV1::NativeAnthropic,
        "openai-compatible" | "compatible" => ProviderRouteKindV1::OpenAiCompatible,
        _ => ProviderRouteKindV1::Degraded,
    }
}

pub fn route_receipt(
    kind: &str,
    model: Option<String>,
    caps: &ProviderCapabilitiesV1,
) -> ProviderRouteReportV1 {
    let route = resolve_provider_route(kind, caps);
    ProviderRouteReportV1::new(kind, model, route, route_reason_codes(kind, caps, &route))
}

pub fn route_receipt_v2_for_spec(spec: &ProviderSpecV1) -> ProviderRouteReportV2 {
    let readiness = provider_readiness_receipt_for_spec(spec);
    let normalized = normalized_provider_kind(&spec.kind);
    let route = if matches!(normalized.as_str(), "" | "disabled" | "none") {
        ProviderRouteKindV1::Disabled
    } else if !readiness.executable {
        ProviderRouteKindV1::Unavailable
    } else {
        match normalized.as_str() {
            "mock" => ProviderRouteKindV1::Mock,
            "ollama" if readiness.native_tool_loop_executable => ProviderRouteKindV1::NativeOllama,
            "ollama" => ProviderRouteKindV1::OllamaChat,
            _ if readiness.native_tool_loop_executable => resolve_provider_route(
                &normalized,
                &ProviderCapabilitiesV1::executable_by_backend(&normalized),
            ),
            _ => ProviderRouteKindV1::Unavailable,
        }
    };
    let degraded = matches!(
        route,
        ProviderRouteKindV1::ParserFallback
            | ProviderRouteKindV1::Unavailable
            | ProviderRouteKindV1::Degraded
    );
    let reason_codes = readiness.reason_codes.clone();
    let degraded_reason = degraded.then(|| reason_codes.join(", "));
    ProviderRouteReportV2::new(ProviderRouteReportDraftV2 {
        provider_kind: readiness.provider_kind,
        model: readiness.model,
        route,
        route_label: route.to_string(),
        chat_completion_executable: readiness.executable
            && matches!(
                route,
                ProviderRouteKindV1::Mock
                    | ProviderRouteKindV1::NativeOpenAiResponses
                    | ProviderRouteKindV1::NativeOpenAiChat
                    | ProviderRouteKindV1::NativeAnthropic
                    | ProviderRouteKindV1::NativeOllama
                    | ProviderRouteKindV1::OllamaChat
                    | ProviderRouteKindV1::OpenAiCompatible
                    | ProviderRouteKindV1::ParserFallback
            ),
        native_tool_loop: readiness.native_tool_loop_executable,
        degraded,
        degraded_reason,
        reason_codes,
    })
}

pub fn route_receipt_for_spec(spec: &ProviderSpecV1) -> ProviderRouteReportV1 {
    route_receipt_v2_for_spec(spec).to_v1()
}

fn route_reason_codes(
    kind: &str,
    caps: &ProviderCapabilitiesV1,
    route: &ProviderRouteKindV1,
) -> Vec<String> {
    match route {
        ProviderRouteKindV1::Mock => vec!["mock-provider-selected".into()],
        ProviderRouteKindV1::NativeOpenAiResponses
        | ProviderRouteKindV1::NativeOpenAiChat
        | ProviderRouteKindV1::NativeAnthropic
        | ProviderRouteKindV1::NativeOllama
        | ProviderRouteKindV1::OpenAiCompatible => vec!["native-tool-loop-selected".into()],
        ProviderRouteKindV1::OllamaChat => vec![
            "ollama-chat-boundary-configured".into(),
            "ollama-local-service-required".into(),
            "ollama-native-tool-loop-unimplemented".into(),
        ],
        ProviderRouteKindV1::ParserFallback => vec![
            "native-tool-calling-unavailable".into(),
            "parser-fallback-selected".into(),
        ],
        ProviderRouteKindV1::Disabled => vec!["provider-disabled".into()],
        ProviderRouteKindV1::Unavailable => {
            if caps.chat_completion {
                vec!["provider-unavailable".into()]
            } else {
                vec!["provider-boundary-unavailable".into()]
            }
        }
        ProviderRouteKindV1::Degraded => {
            if caps.native_tool_calling {
                vec![format!(
                    "unknown-native-provider:{}",
                    kind.trim().to_ascii_lowercase()
                )]
            } else {
                vec!["provider-degraded".into()]
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn openrouter_is_unavailable_without_executable_boundary() {
        let mut spec = ProviderSpecV1::new("openrouter");
        spec.model = Some("router-test".into());
        spec.api_key = Some("configured".into());

        let route = route_receipt_v2_for_spec(&spec);

        assert_eq!(route.route, ProviderRouteKindV1::Unavailable);
        assert_ne!(route.route, ProviderRouteKindV1::NativeOllama);
        assert_ne!(route.route, ProviderRouteKindV1::NativeOpenAiChat);
        assert!(!route.native_tool_loop);
    }

    #[test]
    fn no_executable_chat_boundary_is_unavailable() {
        let route = resolve_provider_route("openai", &ProviderCapabilitiesV1::default());
        assert_eq!(route, ProviderRouteKindV1::Unavailable);
    }

    #[test]
    fn mock_provider_has_explicit_route() {
        let receipt = route_receipt(
            "mock",
            Some("model".into()),
            &ProviderCapabilitiesV1::executable_by_backend("mock"),
        );
        assert_eq!(receipt.route, ProviderRouteKindV1::Mock);
        assert_eq!(receipt.route_label, "mock");
        assert!(!receipt.native_tool_loop);
        assert!(!receipt.degraded);
    }

    #[tokio::test]
    async fn request_path_directive_follows_the_documented_read_grammar_only() {
        let template = format!(
            "{}{}{}",
            r#"{"tool_call":{"tool_id":"aidens:repo-read:1","input":{"path":{{request_path_json}}}}}"#,
            MOCK_RESPONSE_DELIMITER,
            "final {{last_tool_content}}"
        );
        let provider = MockProvider::new(template, None).unwrap();
        let ask = |text: &str| AiDENsCompletionRequestV1::single_user(text);

        for (prompt, expect) in [
            ("read Cargo.toml", "Cargo.toml"),
            ("  read   deep/dir/f.txt  ", "deep/dir/f.txt"),
            ("read ../up", "../up"),
            (r#"read we"ird\name"#, r#"we"ird\name"#),
        ] {
            let text = provider.complete(ask(prompt)).await.unwrap().text;
            let v: serde_json::Value = serde_json::from_str(&text).unwrap();
            assert_eq!(v["tool_call"]["input"]["path"], expect, "prompt {prompt:?}");
            assert_eq!(v["tool_call"]["tool_id"], "aidens:repo-read:1");
        }
        for prompt in [
            "",
            "read",
            "read ",
            "summarise README.md",
            "please read README.md",
            "READ README.md",
        ] {
            let text = provider.complete(ask(prompt)).await.unwrap().text;
            assert_eq!(text, MOCK_GRAMMAR_REFUSAL, "prompt {prompt:?}");
            assert!(!text.contains("tool_call"), "prompt {prompt:?}");
        }
    }

    #[tokio::test]
    async fn templates_without_the_directive_are_unchanged() {
        let provider = MockProvider::new("fixed answer", None).unwrap();
        let out = provider
            .complete(AiDENsCompletionRequestV1::single_user("read anything"))
            .await
            .unwrap();
        assert_eq!(out.text, "fixed answer");
    }

    #[tokio::test]
    async fn local_provider_is_unavailable_not_mock_alias() {
        let mut spec = ProviderSpecV1::new("local");
        spec.mock_response = Some("fixture".into());

        let readiness = provider_readiness_for_spec(&spec);
        let route = route_receipt_v2_for_spec(&spec);
        let provider = build_provider(spec).unwrap();

        assert!(!readiness.executable);
        assert!(readiness
            .reason_codes
            .contains(&"local-provider-boundary-unavailable".into()));
        assert_eq!(route.route, ProviderRouteKindV1::Unavailable);
        assert_eq!(provider.provider_kind(), "local");
        let error = provider
            .complete(AiDENsCompletionRequestV1::single_user("hello"))
            .await
            .unwrap_err();
        assert!(error
            .to_string()
            .contains("local-provider-boundary-unavailable"));
    }

    #[test]
    fn unknown_provider_is_unavailable_not_native_compatible() {
        let receipt = route_receipt(
            "mystery-ai",
            Some("model".into()),
            &ProviderCapabilitiesV1::default(),
        );
        assert_eq!(receipt.route, ProviderRouteKindV1::Unavailable);
        assert_eq!(receipt.route_label, "unavailable");
        assert!(!receipt.native_tool_loop);
        assert!(receipt.degraded);
        assert!(receipt
            .reason_codes
            .contains(&"provider-boundary-unavailable".into()));
    }

    #[test]
    fn parser_fallback_is_degraded_and_receipt_bearing_when_chat_is_executable() {
        let receipt = route_receipt(
            "openai",
            None,
            &ProviderCapabilitiesV1 {
                chat_completion: true,
                native_tool_calling: false,
                streaming: false,
                structured_output: false,
            },
        );
        assert_eq!(receipt.route, ProviderRouteKindV1::ParserFallback);
        assert_eq!(receipt.route_label, "parser-fallback");
        assert!(!receipt.native_tool_loop);
        assert!(receipt.degraded);
        assert_eq!(
            receipt.degraded_reason.as_deref(),
            Some("native-tool-calling-unavailable, parser-fallback-selected")
        );
    }

    #[test]
    fn disabled_provider_is_absent_not_fallback() {
        let route = resolve_provider_route("disabled", &ProviderCapabilitiesV1::default());
        assert_eq!(route, ProviderRouteKindV1::Disabled);
    }

    #[test]
    fn executable_provider_capabilities_do_not_promote_cloud_or_native_tools() {
        let executable = ProviderCapabilitiesV1::executable_by_backend(" openai ");

        assert!(!executable.native_tool_calling);
        assert!(!executable.chat_completion);

        for kind in [
            "openai",
            "openrouter",
            "anthropic",
            "openai-compatible",
            "compatible",
        ] {
            let caps = ProviderCapabilitiesV1::executable_by_backend(kind);
            assert!(!caps.chat_completion, "{kind}");
            assert!(!caps.native_tool_calling, "{kind}");
            assert!(!caps.streaming, "{kind}");
            assert!(!caps.structured_output, "{kind}");
        }
    }

    #[test]
    fn api_provider_without_key_is_configured_but_not_executable() {
        let readiness = provider_readiness("openai", None);

        assert!(readiness.configured);
        assert!(!readiness.executable);
        assert!(!readiness.native_tool_loop_executable);
        assert!(readiness.reason_codes.contains(&"api-key-missing".into()));
    }

    #[test]
    fn api_provider_with_key_is_boundary_unavailable_without_native_loop() {
        let mut spec = ProviderSpecV1::new("openrouter");
        spec.model = Some("test".into());
        spec.api_key = Some("configured".into());

        let route = route_receipt_v2_for_spec(&spec);

        assert_eq!(route.route, ProviderRouteKindV1::Unavailable);
        assert_eq!(route.route_label, "unavailable");
        assert!(!route.chat_completion_executable);
        assert!(!route.native_tool_loop);
        assert!(route
            .reason_codes
            .contains(&"provider-boundary-unavailable".into()));
    }

    #[test]
    fn ollama_chat_route_is_not_native_tool_loop() {
        let mut spec = ProviderSpecV1::new("ollama");
        spec.model = Some("llama3".into());

        let readiness = provider_readiness_for_spec(&spec);
        let route = route_receipt_v2_for_spec(&spec);

        assert!(readiness.executable);
        assert!(!readiness.native_tool_loop_executable);
        assert_eq!(route.route, ProviderRouteKindV1::OllamaChat);
        assert_eq!(route.route_label, "ollama-chat");
        assert!(route.chat_completion_executable);
        assert!(!route.native_tool_loop);
        assert!(route
            .reason_codes
            .contains(&"ollama-native-tool-loop-unimplemented".into()));
        assert!(route
            .reason_codes
            .contains(&"ollama-local-service-required".into()));
    }

    #[tokio::test]
    async fn ollama_chat_boundary_executes_against_http_fixture_without_native_tools() {
        use std::io::{Read, Write};

        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let base_url = format!("http://{}", listener.local_addr().unwrap());
        let server = std::thread::spawn(move || {
            let mut stream = accept_within(&listener, std::time::Duration::from_secs(10));
            let mut request = [0_u8; 4096];
            let bytes = stream.read(&mut request).unwrap();
            let request = String::from_utf8_lossy(&request[..bytes]);
            assert!(request.starts_with("POST /api/chat "));
            let body = r#"{"message":{"content":"ollama fixture response"},"prompt_eval_count":3,"eval_count":5}"#;
            write!(
                stream,
                "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{}",
                body.len(),
                body
            )
            .unwrap();
        });

        let provider = OllamaProvider::new(base_url, "llama3").unwrap();
        let response = provider
            .complete(AiDENsCompletionRequestV1::single_user("hello"))
            .await
            .unwrap();

        assert_eq!(response.text, "ollama fixture response");
        assert_eq!(response.provider_kind, "ollama");
        assert_eq!(response.prompt_eval_count, Some(3));
        assert_eq!(response.eval_count, Some(5));
        assert!(response.tool_calls.is_empty());
        assert!(!provider.capabilities().native_tool_calling);
        server.join().unwrap();
    }

    #[test]
    fn provider_backend_matrix_lists_p02_backends() {
        let matrix = provider_backend_matrix();
        for provider in [
            "disabled",
            "mock",
            "ollama",
            "openai-compatible",
            "compatible",
            "openai",
            "openrouter",
            "anthropic",
        ] {
            assert!(matrix.entry_for(provider).is_some(), "{provider}");
        }
        let ollama = matrix.entry_for("ollama").unwrap();
        assert!(ollama.chat_completion_executable);
        assert!(!ollama.native_tool_loop_ready());
        assert!(ollama
            .reason_codes
            .contains(&"ollama-local-service-required".into()));
        for provider in [
            "openai-compatible",
            "compatible",
            "openai",
            "openrouter",
            "anthropic",
        ] {
            let entry = matrix.entry_for(provider).unwrap();
            assert_eq!(entry.status, ProviderBackendStatusV1::BoundaryUnavailable);
            assert!(!entry.chat_completion_executable);
            assert!(!entry.native_tool_loop_executable);
            assert!(!entry.streaming_executable);
            assert!(!entry.structured_output_executable);
        }
    }

    #[test]
    fn p20_provider_capability_matrix_matches_executable_truth() {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .ancestors()
            .nth(2)
            .unwrap();
        let fixture: serde_json::Value = serde_json::from_str(
            &std::fs::read_to_string(root.join("fixtures/provider_capability_expected_v0_1.json"))
                .unwrap(),
        )
        .unwrap();
        let matrix = provider_backend_matrix();

        assert_eq!(fixture.as_object().unwrap().len() + 1, matrix.entries.len());
        let disabled = matrix.entry_for("disabled").unwrap();
        assert_eq!(disabled.status, ProviderBackendStatusV1::Disabled);
        assert!(!disabled.chat_completion_executable);
        assert!(!disabled.native_tool_loop_executable);

        for entry in matrix
            .entries
            .iter()
            .filter(|entry| entry.provider_kind != "disabled")
        {
            let expected = fixture
                .get(&entry.provider_kind)
                .unwrap_or_else(|| panic!("missing fixture row for {}", entry.provider_kind));
            assert_eq!(
                expected["chat_completion"], entry.chat_completion_executable,
                "{}",
                entry.provider_kind
            );
            assert_eq!(
                expected["native_tool_calling"], entry.native_tool_loop_executable,
                "{}",
                entry.provider_kind
            );
            assert_eq!(expected["cloud_support"], false, "{}", entry.provider_kind);
            assert!(!entry.streaming_executable, "{}", entry.provider_kind);
        }

        let mock = fixture.get("mock").unwrap();
        assert_eq!(mock["status"], "fixture-supported-not-cloud");
        assert_eq!(mock["requires_test"], true);

        for provider in [
            "openai-compatible",
            "compatible",
            "openai",
            "openrouter",
            "anthropic",
        ] {
            let expected = fixture.get(provider).unwrap();
            let actual = matrix.entry_for(provider).unwrap();
            assert_eq!(
                expected["status"],
                "unavailable_unless_implemented_and_tested"
            );
            assert_eq!(actual.status, ProviderBackendStatusV1::BoundaryUnavailable);
            assert!(!actual.chat_completion_executable);
            assert!(!actual.native_tool_loop_executable);
        }
    }

    #[test]
    fn p20_provider_fixture_does_not_overclaim_native_or_cloud_support() {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .ancestors()
            .nth(2)
            .unwrap();
        let fixture: serde_json::Value = serde_json::from_str(
            &std::fs::read_to_string(root.join("fixtures/provider_capability_expected_v0_1.json"))
                .unwrap(),
        )
        .unwrap();
        let matrix = provider_backend_matrix();

        for provider in [
            "mock",
            "ollama",
            "compatible",
            "openai-compatible",
            "openai",
            "openrouter",
            "anthropic",
        ] {
            let expected = fixture
                .get(provider)
                .unwrap_or_else(|| panic!("missing fixture row for {provider}"));
            let actual = matrix
                .entry_for(provider)
                .unwrap_or_else(|| panic!("missing matrix row for {provider}"));
            assert_eq!(
                expected["native_tool_calling"],
                actual.native_tool_loop_executable
            );
            assert_eq!(
                expected["chat_completion"],
                actual.chat_completion_executable
            );
            assert_eq!(expected["cloud_support"], false);
        }

        assert_eq!(
            fixture["mock"]["status"],
            serde_json::json!("fixture-supported-not-cloud")
        );
        for provider in [
            "compatible",
            "openai-compatible",
            "openai",
            "openrouter",
            "anthropic",
        ] {
            assert_eq!(
                fixture[provider]["status"],
                serde_json::json!("unavailable_unless_implemented_and_tested")
            );
            assert_eq!(
                matrix
                    .entry_for(provider)
                    .unwrap_or_else(|| panic!("missing matrix row for {provider}"))
                    .status,
                ProviderBackendStatusV1::BoundaryUnavailable
            );
        }
    }

    #[test]
    fn provider_certification_fixtures_cover_p02_matrix_and_scenarios() {
        let fixtures = provider_certification_fixtures();
        for provider in [
            "disabled",
            "mock",
            "ollama",
            "openai-compatible",
            "openai",
            "openrouter",
            "anthropic",
        ] {
            assert!(
                fixtures
                    .iter()
                    .any(|fixture| fixture.provider_kind == provider),
                "{provider}"
            );
        }
        for scenario in [
            "configured",
            "missing-key",
            "missing-model",
            "network-failure",
            "malformed-response",
            "tool-loop-unavailable",
        ] {
            assert!(
                fixtures.iter().any(|fixture| fixture.scenario == scenario),
                "{scenario}"
            );
        }
        assert!(fixtures
            .iter()
            .all(|fixture| !fixture.expected_native_tool_loop));
    }

    #[test]
    fn provider_readiness_matches_reference_interpreter() {
        for provider_kind in aidens_testkit::all_provider_kinds() {
            let case = aidens_testkit::reference_provider_case(&provider_kind);
            let mut spec = ProviderSpecV1::new(provider_kind);
            if case
                .input
                .get("api_key_configured")
                .and_then(serde_json::Value::as_bool)
                .unwrap_or(false)
            {
                spec.api_key = Some("configured".into());
            }
            if case
                .input
                .get("model_configured")
                .and_then(serde_json::Value::as_bool)
                .unwrap_or(false)
            {
                spec.model = Some("model".into());
            }
            if case
                .input
                .get("mock_response_configured")
                .and_then(serde_json::Value::as_bool)
                .unwrap_or(false)
            {
                spec.mock_response = Some("ok".into());
            }
            let readiness = provider_readiness_for_spec(&spec);
            let actual = serde_json::json!({
                "configured": readiness.configured,
                "executable": readiness.executable,
                "route_label": readiness.route_label,
                "native_tool_loop": readiness.native_tool_loop_executable,
                "reason_codes": readiness.reason_codes
            });
            let report = aidens_testkit::compare_case_to_actual(
                &case,
                "aidens-provider-kit::provider_readiness_for_spec",
                actual,
            );

            assert!(
                report.passed,
                "{}",
                report
                    .findings
                    .iter()
                    .map(|finding| finding.human_diff.as_str())
                    .collect::<Vec<_>>()
                    .join("\n")
            );
        }
    }

    #[tokio::test]
    async fn disabled_provider_does_not_answer() {
        let provider = DisabledProvider::default();
        let error = provider
            .complete(AiDENsCompletionRequestV1::single_user("hello"))
            .await
            .unwrap_err();
        assert!(error.to_string().contains("disabled"));
    }

    #[tokio::test]
    async fn mock_provider_returns_only_configured_text() {
        let provider = MockProvider::new("configured", Some("mock-model".into())).unwrap();
        let response = provider
            .complete(AiDENsCompletionRequestV1::single_user("hello"))
            .await
            .unwrap();
        assert_eq!(response.text, "configured");
    }

    // ---- native Ollama tool calling (RED-first witnesses) ----

    fn test_canary() -> String {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        format!("CANARY-{:x}-{:x}", nanos, std::process::id())
    }

    fn repo_read_schema() -> ToolProviderSchemaV1 {
        ToolProviderSchemaV1 {
            tool_id: "aidens:repo-read:1".into(),
            name: "repo-read".into(),
            description: "Read a repository file by relative path".into(),
            input_schema: serde_json::json!({
                "type": "object",
                "properties": {"path": {"type": "string"}},
                "required": ["path"]
            }),
            output_schema: serde_json::json!({"type": "object"}),
            parser_fallback_hint: "Call aidens:repo-read:1 with {\"path\":\"relative/file\"}."
                .into(),
        }
    }

    /// Accepts one connection or fails with a clear message after `within`. A blocking
    /// `accept()` turns a mutated/unreached path into a hang rather than a failure.
    fn accept_within(
        listener: &std::net::TcpListener,
        within: std::time::Duration,
    ) -> std::net::TcpStream {
        listener.set_nonblocking(true).unwrap();
        let deadline = std::time::Instant::now() + within;
        loop {
            match listener.accept() {
                Ok((stream, _)) => {
                    stream.set_nonblocking(false).unwrap();
                    return stream;
                }
                Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                    assert!(
                        std::time::Instant::now() < deadline,
                        "fixture received no HTTP request within {within:?}: the provider never reached the wire"
                    );
                    std::thread::sleep(std::time::Duration::from_millis(10));
                }
                Err(error) => panic!("fixture accept failed: {error}"),
            }
        }
    }

    fn find_subslice(haystack: &[u8], needle: &[u8]) -> Option<usize> {
        haystack.windows(needle.len()).position(|w| w == needle)
    }

    fn read_http_request(stream: &mut std::net::TcpStream) -> Vec<u8> {
        use std::io::Read;
        let mut buf = Vec::new();
        let mut chunk = [0_u8; 4096];
        loop {
            let read = stream.read(&mut chunk).unwrap();
            if read == 0 {
                break;
            }
            buf.extend_from_slice(&chunk[..read]);
            if let Some(header_end) = find_subslice(&buf, b"\r\n\r\n") {
                let headers = String::from_utf8_lossy(&buf[..header_end]).to_lowercase();
                let length = headers
                    .lines()
                    .find_map(|line| line.strip_prefix("content-length:"))
                    .and_then(|value| value.trim().parse::<usize>().ok())
                    .unwrap_or(0);
                if buf.len() >= header_end + 4 + length {
                    break;
                }
            }
        }
        buf
    }

    /// Serves one canned `/api/chat` response per entry and records each parsed
    /// request body in arrival order. The recorded bodies are the wire truth.
    fn spawn_ollama_fixture(
        responses: Vec<String>,
    ) -> (
        String,
        std::sync::Arc<std::sync::Mutex<Vec<serde_json::Value>>>,
        std::thread::JoinHandle<()>,
    ) {
        use std::io::Write;
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let base_url = format!("http://{}", listener.local_addr().unwrap());
        let recorded = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let sink = recorded.clone();
        let handle = std::thread::spawn(move || {
            for body in responses {
                let mut stream = accept_within(&listener, std::time::Duration::from_secs(10));
                let raw = read_http_request(&mut stream);
                let split = find_subslice(&raw, b"\r\n\r\n").unwrap() + 4;
                let json: serde_json::Value = serde_json::from_slice(&raw[split..]).unwrap();
                sink.lock().unwrap().push(json);
                write!(
                    stream,
                    "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{}",
                    body.len(),
                    body
                )
                .unwrap();
            }
        });
        (base_url, recorded, handle)
    }

    #[tokio::test]
    async fn ollama_native_tool_canary_round_trip() {
        let canary = test_canary();
        let turn1 = serde_json::json!({
            "message": {
                "role": "assistant",
                "content": "",
                "tool_calls": [{
                    "function": {
                        "name": "aidens_repo-read_1",
                        "arguments": {"path": "README.md"}
                    }
                }]
            },
            "prompt_eval_count": 4,
            "eval_count": 2
        })
        .to_string();
        let turn2 =
            serde_json::json!({"message": {"role": "assistant", "content": "done"}}).to_string();
        let (base_url, bodies, server) = spawn_ollama_fixture(vec![turn1, turn2]);

        let provider = OllamaProvider::new(base_url, "qwen3.5:2b")
            .unwrap()
            .with_native_tool_calling(true);
        assert!(provider.capabilities().native_tool_calling);

        let mut first = AiDENsCompletionRequestV1::single_user("read README.md");
        first.provider_tool_schemas = vec![repo_read_schema()];
        let response1 = provider.complete(first).await.unwrap();

        assert_eq!(response1.tool_calls.len(), 1);
        assert_eq!(response1.tool_calls[0].tool_id, "aidens:repo-read:1");
        assert_eq!(
            response1.tool_calls[0].source,
            aidens_contracts::ToolCallSourceV1::NativeProvider
        );
        assert_eq!(
            response1.tool_calls[0].input,
            serde_json::json!({"path": "README.md"})
        );

        let mut second = AiDENsCompletionRequestV1::single_user("read README.md");
        second.provider_tool_schemas = vec![repo_read_schema()];
        second.messages.push(AiDENsChatMessageV1 {
            role: "tool".into(),
            content: format!("{{\"content\":\"{canary}\"}}"),
        });
        provider.complete(second).await.unwrap();
        server.join().unwrap();

        let recorded = bodies.lock().unwrap();
        assert_eq!(recorded.len(), 2);
        let tools = recorded[0]["tools"].as_array().expect("turn1 sends tools");
        assert_eq!(tools[0]["function"]["name"], "aidens_repo-read_1");
        assert!(!recorded[0].to_string().contains(&canary));
        let tool_message = recorded[1]["messages"]
            .as_array()
            .unwrap()
            .iter()
            .find(|message| message["role"] == "tool")
            .expect("turn2 carries a tool-role message");
        assert!(tool_message["content"].as_str().unwrap().contains(&canary));
        assert!(recorded[1]["tools"].as_array().is_some());
    }

    #[tokio::test]
    async fn ollama_native_tool_canary_absent_without_exposed_tools() {
        let canary = test_canary();
        let (base_url, bodies, server) = spawn_ollama_fixture(vec![serde_json::json!({
            "message": {"role": "assistant", "content": "no tools here"}
        })
        .to_string()]);
        let provider = OllamaProvider::new(base_url, "qwen3.5:2b")
            .unwrap()
            .with_native_tool_calling(true);
        let response = provider
            .complete(AiDENsCompletionRequestV1::single_user("hello"))
            .await
            .unwrap();
        server.join().unwrap();

        assert_eq!(response.text, "no tools here");
        let recorded = bodies.lock().unwrap();
        assert!(recorded[0].get("tools").is_none());
        assert!(!recorded[0].to_string().contains(&canary));
    }

    #[tokio::test]
    async fn ollama_native_tool_calls_reject_malformed_entries_typed() {
        let (base_url, _bodies, server) = spawn_ollama_fixture(vec![serde_json::json!({
            "message": {
                "role": "assistant",
                "content": "",
                "tool_calls": [{"function": {"arguments": {"path": "x"}}}]
            }
        })
        .to_string()]);
        let provider = OllamaProvider::new(base_url, "qwen3.5:2b")
            .unwrap()
            .with_native_tool_calling(true);
        let mut request = AiDENsCompletionRequestV1::single_user("hello");
        request.provider_tool_schemas = vec![repo_read_schema()];
        let error = provider.complete(request).await.unwrap_err();
        server.join().unwrap();

        assert!(
            error.to_string().contains("malformed tool_calls"),
            "got: {error}"
        );
    }

    #[test]
    fn ollama_native_tool_calling_is_off_by_default() {
        let provider = OllamaProvider::new("http://127.0.0.1:9", "qwen3.5:2b").unwrap();
        assert!(!provider.capabilities().native_tool_calling);
    }

    #[tokio::test]
    async fn ollama_native_probe_passes_only_on_exact_tool_call() {
        let probe_call = serde_json::json!({
            "message": {
                "role": "assistant",
                "content": "",
                "tool_calls": [{"function": {
                    "name": "aidens_native-probe_1",
                    "arguments": {"token": "probe"}
                }}]
            }
        })
        .to_string();
        let (base_url, bodies, server) = spawn_ollama_fixture(vec![probe_call]);
        let provider = OllamaProvider::new(base_url, "qwen3.5:2b").unwrap();
        let receipt = provider.probe_native_tool_calling().await.unwrap();
        server.join().unwrap();
        assert!(receipt.native_tool_calling);
        assert_eq!(receipt.model, "qwen3.5:2b");
        assert_eq!(receipt.provider_kind, "ollama");
        assert_eq!(
            receipt.observed_tool_name.as_deref(),
            Some("aidens_native-probe_1")
        );
        assert!(bodies.lock().unwrap()[0]["tools"].as_array().is_some());

        let (base_url, _bodies, server) = spawn_ollama_fixture(vec![serde_json::json!({
            "message": {"role": "assistant", "content": "I cannot call tools"}
        })
        .to_string()]);
        let provider = OllamaProvider::new(base_url, "qwen3:0.6b").unwrap();
        let receipt = provider.probe_native_tool_calling().await.unwrap();
        server.join().unwrap();
        assert!(!receipt.native_tool_calling);
        assert!(receipt
            .reason_codes
            .contains(&"native-tool-probe-no-tool-call".into()));
    }

    #[tokio::test]
    async fn ollama_probe_receipt_gates_native_flag_for_configured_model_only() {
        let passing = NativeToolProbeReceiptV1 {
            provider_kind: "ollama".into(),
            model: "qwen3.5:2b".into(),
            probe_tool_id: "aidens:native-probe:1".into(),
            native_tool_calling: true,
            observed_tool_name: Some("aidens_native-probe_1".into()),
            reason_codes: vec!["native-tool-probe-exact-call".into()],
        };
        let mut matching = ProviderSpecV1::new("ollama");
        matching.model = Some("qwen3.5:2b".into());
        matching.base_url = Some("http://127.0.0.1:9".into());
        matching.native_tool_probe = Some(passing.clone());
        let provider = build_provider(matching).unwrap();
        assert!(provider.capabilities().native_tool_calling);
        assert_eq!(
            route_receipt_v2_for_spec(&{
                let mut spec = ProviderSpecV1::new("ollama");
                spec.model = Some("qwen3.5:2b".into());
                spec.base_url = Some("http://127.0.0.1:9".into());
                spec.native_tool_probe = Some(passing.clone());
                spec
            })
            .route,
            ProviderRouteKindV1::NativeOllama
        );

        let mut other_model = ProviderSpecV1::new("ollama");
        other_model.model = Some("qwen3:0.6b".into());
        other_model.base_url = Some("http://127.0.0.1:9".into());
        other_model.native_tool_probe = Some(passing);
        let provider = build_provider(other_model).unwrap();
        assert!(!provider.capabilities().native_tool_calling);
    }
}
