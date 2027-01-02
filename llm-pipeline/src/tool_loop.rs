use crate::{
    client::LlmConfig,
    exec_ctx::ExecCtx,
    streaming::{is_ollama_end, StreamWatch, StreamingDecoder},
    PipelineError, Result,
};
use futures::StreamExt;
use llm_tool_runtime::{
    render_ollama_tool, render_openai_tool, ApprovalGrant, ToolBudgetContext, ToolCall, ToolCtx,
    ToolDescriptor, ToolError, ToolErrorClass, ToolExecutionPermit, ToolExposureDecision,
    ToolExposureRequest, ToolOriginKind, ToolPlannerStage, ToolReceiptSink, ToolRegistry,
    ToolResult, ToolRetryOwner, ToolRuntime,
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use stack_ids::{AttemptId, ScopeKey, TraceCtx, TrialId};
use std::collections::BTreeMap;
use std::future::Future;
use std::pin::Pin;
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::Duration;

type JsonFetchFuture<'a> = Pin<Box<dyn Future<Output = Result<Value>> + 'a>>;
type JsonFetcher<'a> = dyn FnMut(Value) -> JsonFetchFuture<'a> + 'a;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ToolLoopChoice {
    Auto,
    None,
    Required { tool_name: String },
}

#[derive(Debug, Clone)]
pub struct ToolLoopRequest {
    pub model: String,
    pub user_input: String,
    pub instructions: Option<String>,
    pub config: LlmConfig,
    pub attempt_id: Option<AttemptId>,
    pub planner_stage: ToolPlannerStage,
    pub retry_owner: ToolRetryOwner,
    pub allowed_tools: Option<Vec<String>>,
    pub tool_choice: ToolLoopChoice,
    pub max_round_trips: u32,
    pub strict: bool,
    pub parallel_tool_calls: bool,
    pub dry_run: bool,
    pub scope: Option<ScopeKey>,
    pub approval_grant: Option<ApprovalGrant>,
    pub execution_permit: Option<Arc<ToolExecutionPermit>>,
    pub stream: bool,
    pub api_key: Option<String>,
    pub organization: Option<String>,
}

impl ToolLoopRequest {
    pub fn new(model: impl Into<String>, user_input: impl Into<String>) -> Self {
        Self {
            model: model.into(),
            user_input: user_input.into(),
            instructions: None,
            config: LlmConfig::default(),
            attempt_id: None,
            planner_stage: ToolPlannerStage::Execution,
            retry_owner: ToolRetryOwner::LlmPipeline,
            allowed_tools: None,
            tool_choice: ToolLoopChoice::Auto,
            max_round_trips: 8,
            strict: true,
            parallel_tool_calls: false,
            dry_run: false,
            scope: None,
            approval_grant: None,
            execution_permit: None,
            stream: false,
            api_key: None,
            organization: None,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ToolInvocation {
    pub call: ToolCall,
    pub outcome: std::result::Result<ToolResult, ToolError>,
    pub receipt: llm_tool_runtime::ToolReceipt,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ToolLoopResponse {
    pub final_text: String,
    pub rounds: u32,
    pub trace_ctx: TraceCtx,
    pub invocations: Vec<ToolInvocation>,
    pub exposure_decisions: Vec<ToolExposureDecision>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider_response_id: Option<String>,
}

pub struct ToolLoopRunner {
    runtime: Arc<ToolRuntime>,
}

struct PreparedToolLoop {
    descriptors_by_name: BTreeMap<String, ToolDescriptor>,
    tools: Vec<Value>,
    exposure_decisions: Vec<ToolExposureDecision>,
}

impl ToolLoopRunner {
    pub fn new(runtime: Arc<ToolRuntime>) -> Self {
        Self { runtime }
    }

    pub fn from_registry(registry: ToolRegistry) -> Self {
        Self::new(Arc::new(ToolRuntime::new(registry)))
    }

    pub fn from_registry_with_receipt_sink(
        registry: ToolRegistry,
        receipt_sink: Arc<dyn ToolReceiptSink>,
    ) -> Self {
        Self::new(Arc::new(
            ToolRuntime::new(registry).with_receipt_sink(receipt_sink),
        ))
    }

    pub fn runtime(&self) -> &Arc<ToolRuntime> {
        &self.runtime
    }

    fn prepare_tool_loop<F>(
        &self,
        request: &ToolLoopRequest,
        mut render_tool: F,
    ) -> Result<PreparedToolLoop>
    where
        F: FnMut(&ToolDescriptor) -> std::result::Result<Value, ToolError>,
    {
        let exposure = self.runtime.registry().plan_exposure(&ToolExposureRequest {
            allowed_names: request.allowed_tools.clone(),
            planner_stage: request.planner_stage.clone(),
            include_hidden: false,
            max_tools: None,
        });
        let descriptors = exposure
            .tools
            .iter()
            .map(|tool| tool.descriptor().clone())
            .collect::<Vec<_>>();
        let tools = descriptors
            .iter()
            .map(&mut render_tool)
            .collect::<std::result::Result<Vec<_>, _>>()
            .map_err(tool_error_to_pipeline)?;
        let descriptors_by_name = descriptors
            .into_iter()
            .map(|descriptor| (descriptor.name.clone(), descriptor))
            .collect::<BTreeMap<_, _>>();

        Ok(PreparedToolLoop {
            descriptors_by_name,
            tools,
            exposure_decisions: exposure.decisions,
        })
    }

    async fn execute_tool_call(
        &self,
        ctx: &ExecCtx,
        request: &ToolLoopRequest,
        attempt_id: &AttemptId,
        call: ToolCall,
        invocations: &mut Vec<ToolInvocation>,
    ) -> String {
        let tool_ctx = build_tool_ctx(ctx, request, attempt_id);
        let execution = self
            .runtime
            .execute(
                &tool_ctx,
                &call,
                PermitArg::from_shared(&request.execution_permit),
                ctx.cancel_flag(),
            )
            .await;
        let tool_output = execution
            .result
            .as_ref()
            .map(ToolResult::to_model_output)
            .unwrap_or_else(tool_error_output);
        invocations.push(ToolInvocation {
            call,
            outcome: execution.result,
            receipt: execution.receipt,
        });
        tool_output
    }

    async fn execute_openai_function_calls(
        &self,
        ctx: &ExecCtx,
        request: &ToolLoopRequest,
        attempt_id: &AttemptId,
        descriptors_by_name: &BTreeMap<String, ToolDescriptor>,
        function_calls: Vec<OpenAiFunctionCall>,
        invocations: &mut Vec<ToolInvocation>,
    ) -> Vec<Value> {
        let mut outputs = Vec::with_capacity(function_calls.len());
        for (index, function_call) in function_calls.into_iter().enumerate() {
            let accepted = accept_tool_call(
                request,
                descriptors_by_name,
                index,
                &function_call.name,
                function_call.arguments,
            );
            let tool_output = match accepted {
                Ok((descriptor, arguments)) => {
                    let call = ToolCall {
                        descriptor_name: descriptor.name.clone(),
                        descriptor_version: descriptor.version.clone(),
                        arguments,
                        origin_kind: ToolOriginKind::OpenAiResponses,
                        provider_call_id: Some(function_call.call_id.clone()),
                        tool_run_id: uuid::Uuid::new_v4().to_string(),
                    };
                    self.execute_tool_call(ctx, request, attempt_id, call, invocations)
                        .await
                }
                Err(refusal) => tool_error_output(&refusal),
            };
            outputs.push(json!({
                "type": "function_call_output",
                "call_id": function_call.call_id,
                "output": tool_output,
            }));
        }
        outputs
    }

    async fn execute_ollama_tool_calls(
        &self,
        ctx: &ExecCtx,
        request: &ToolLoopRequest,
        attempt_id: &AttemptId,
        descriptors_by_name: &BTreeMap<String, ToolDescriptor>,
        tool_calls: Vec<OllamaFunctionCall>,
        invocations: &mut Vec<ToolInvocation>,
    ) -> Vec<Value> {
        let mut outputs = Vec::with_capacity(tool_calls.len());
        for (index, tool_call) in tool_calls.into_iter().enumerate() {
            let accepted = accept_tool_call(
                request,
                descriptors_by_name,
                index,
                &tool_call.name,
                Ok(tool_call.arguments),
            );
            let tool_output = match accepted {
                Ok((descriptor, arguments)) => {
                    let call = ToolCall {
                        descriptor_name: descriptor.name.clone(),
                        descriptor_version: descriptor.version.clone(),
                        arguments,
                        origin_kind: ToolOriginKind::OllamaChat,
                        provider_call_id: None,
                        tool_run_id: uuid::Uuid::new_v4().to_string(),
                    };
                    self.execute_tool_call(ctx, request, attempt_id, call, invocations)
                        .await
                }
                Err(refusal) => tool_error_output(&refusal),
            };
            outputs.push(json!({
                "role": "tool",
                "name": tool_call.name,
                "content": tool_output,
            }));
        }
        outputs
    }

    /// Run a tool loop against an OpenAI Responses endpoint.
    ///
    /// An error says nothing about the tools that had run before it. To know
    /// them, use [`run_openai_responses_recording`](Self::run_openai_responses_recording).
    pub async fn run_openai_responses(
        &self,
        ctx: &ExecCtx,
        request: ToolLoopRequest,
    ) -> Result<ToolLoopResponse> {
        self.run_openai_responses_recording(ctx, request, &mut Vec::new())
            .await
    }

    /// Like [`run_openai_responses`](Self::run_openai_responses), and adds every
    /// tool call to `invocations` as soon as it has run.
    ///
    /// When the loop fails or is dropped halfway, `invocations` tells which tools
    /// have already run, so that a retry need not repeat what they did.
    pub async fn run_openai_responses_recording(
        &self,
        ctx: &ExecCtx,
        request: ToolLoopRequest,
        invocations: &mut Vec<ToolInvocation>,
    ) -> Result<ToolLoopResponse> {
        let api_key = request.api_key.clone();
        let organization = request.organization.clone();
        let mut fetch = |body: Value| -> JsonFetchFuture<'_> {
            let api_key = api_key.clone();
            let organization = organization.clone();
            Box::pin(async move {
                post_json_with_backoff(
                    ctx,
                    "/v1/responses",
                    &body,
                    api_key.as_deref(),
                    organization.as_deref(),
                )
                .await
            })
        };
        self.run_openai_responses_with_fetcher(ctx, request, &mut fetch, invocations)
            .await
    }

    async fn run_openai_responses_with_fetcher(
        &self,
        ctx: &ExecCtx,
        request: ToolLoopRequest,
        fetch: &mut JsonFetcher<'_>,
        invocations: &mut Vec<ToolInvocation>,
    ) -> Result<ToolLoopResponse> {
        let prepared = self.prepare_tool_loop(&request, |descriptor| {
            render_openai_tool(descriptor, request.strict)
        })?;

        let mut input_items = vec![json!({
            "role": "user",
            "content": [{"type": "input_text", "text": request.user_input}],
        })];
        let already_recorded = invocations.len();
        let attempt_id = request
            .attempt_id
            .clone()
            .unwrap_or_else(AttemptId::generate);

        for round in 0..request.max_round_trips {
            ctx.check_cancelled()?;
            let response = fetch(openai_request_body(
                &request,
                next_tool_choice(&request, &invocations[already_recorded..]),
                &input_items,
                &prepared.tools,
            ))
            .await?;

            let provider_response_id = response
                .get("id")
                .and_then(|value| value.as_str())
                .map(|value| value.to_string());

            let output_items = response
                .get("output")
                .and_then(|value| value.as_array())
                .cloned()
                .unwrap_or_default();
            let function_calls = parse_openai_function_calls(&output_items)?;

            if function_calls.is_empty() {
                return Ok(ToolLoopResponse {
                    final_text: openai_output_text(&response),
                    rounds: round + 1,
                    trace_ctx: ctx.trace_ctx.clone(),
                    invocations: invocations[already_recorded..].to_vec(),
                    exposure_decisions: prepared.exposure_decisions.clone(),
                    provider_response_id,
                });
            }

            input_items.extend(output_items);
            input_items.extend(
                self.execute_openai_function_calls(
                    ctx,
                    &request,
                    &attempt_id,
                    &prepared.descriptors_by_name,
                    function_calls,
                    invocations,
                )
                .await,
            );
        }

        Err(PipelineError::Other(format!(
            "tool loop exceeded max_round_trips={}",
            request.max_round_trips
        )))
    }

    /// Run a tool loop against an Ollama chat endpoint.
    ///
    /// An error says nothing about the tools that had run before it. To know
    /// them, use [`run_ollama_recording`](Self::run_ollama_recording).
    pub async fn run_ollama(
        &self,
        ctx: &ExecCtx,
        request: ToolLoopRequest,
    ) -> Result<ToolLoopResponse> {
        self.run_ollama_recording(ctx, request, &mut Vec::new())
            .await
    }

    /// Like [`run_ollama`](Self::run_ollama), and adds every tool call to
    /// `invocations` as soon as it has run.
    ///
    /// When the loop fails or is dropped halfway, `invocations` tells which tools
    /// have already run, so that a retry need not repeat what they did.
    pub async fn run_ollama_recording(
        &self,
        ctx: &ExecCtx,
        request: ToolLoopRequest,
        invocations: &mut Vec<ToolInvocation>,
    ) -> Result<ToolLoopResponse> {
        if request.stream {
            return self.run_ollama_streaming(ctx, request, invocations).await;
        }

        let mut fetch = |body: Value| -> JsonFetchFuture<'_> {
            Box::pin(
                async move { post_json_with_backoff(ctx, "/api/chat", &body, None, None).await },
            )
        };
        self.run_ollama_with_fetcher(ctx, request, &mut fetch, invocations)
            .await
    }

    async fn run_ollama_with_fetcher(
        &self,
        ctx: &ExecCtx,
        request: ToolLoopRequest,
        fetch: &mut JsonFetcher<'_>,
        invocations: &mut Vec<ToolInvocation>,
    ) -> Result<ToolLoopResponse> {
        let prepared = self.prepare_tool_loop(&request, render_ollama_tool)?;

        let mut messages = Vec::new();
        if let Some(instructions) = &request.instructions {
            messages.push(json!({"role": "system", "content": instructions}));
        }
        messages.push(json!({"role": "user", "content": request.user_input}));

        let already_recorded = invocations.len();
        let attempt_id = request
            .attempt_id
            .clone()
            .unwrap_or_else(AttemptId::generate);
        for round in 0..request.max_round_trips {
            ctx.check_cancelled()?;
            let response = fetch(ollama_request_body(
                &request,
                &messages,
                &prepared.tools,
                false,
            ))
            .await?;

            let message = response
                .get("message")
                .cloned()
                .ok_or_else(|| PipelineError::Other("Ollama response missing message".into()))?;
            let tool_calls = parse_ollama_tool_calls(&message)?;
            messages.push(message.clone());

            if tool_calls.is_empty() {
                return Ok(ToolLoopResponse {
                    final_text: message
                        .get("content")
                        .and_then(|value| value.as_str())
                        .unwrap_or_default()
                        .to_string(),
                    rounds: round + 1,
                    trace_ctx: ctx.trace_ctx.clone(),
                    invocations: invocations[already_recorded..].to_vec(),
                    exposure_decisions: prepared.exposure_decisions.clone(),
                    provider_response_id: None,
                });
            }

            messages.extend(
                self.execute_ollama_tool_calls(
                    ctx,
                    &request,
                    &attempt_id,
                    &prepared.descriptors_by_name,
                    tool_calls,
                    invocations,
                )
                .await,
            );
        }

        Err(PipelineError::Other(format!(
            "tool loop exceeded max_round_trips={}",
            request.max_round_trips
        )))
    }

    async fn run_ollama_streaming(
        &self,
        ctx: &ExecCtx,
        request: ToolLoopRequest,
        invocations: &mut Vec<ToolInvocation>,
    ) -> Result<ToolLoopResponse> {
        let prepared = self.prepare_tool_loop(&request, render_ollama_tool)?;

        let mut messages = Vec::new();
        if let Some(instructions) = &request.instructions {
            messages.push(json!({"role": "system", "content": instructions}));
        }
        messages.push(json!({"role": "user", "content": request.user_input}));

        let already_recorded = invocations.len();
        let attempt_id = request
            .attempt_id
            .clone()
            .unwrap_or_else(AttemptId::generate);
        for round in 0..request.max_round_trips {
            ctx.check_cancelled()?;
            let response = post_ollama_stream(ctx, &request, &messages, &prepared.tools).await?;

            let message = response
                .get("message")
                .cloned()
                .ok_or_else(|| PipelineError::Other("Ollama response missing message".into()))?;
            let tool_calls = parse_ollama_tool_calls(&message)?;
            messages.push(message.clone());

            if tool_calls.is_empty() {
                return Ok(ToolLoopResponse {
                    final_text: message
                        .get("content")
                        .and_then(|value| value.as_str())
                        .unwrap_or_default()
                        .to_string(),
                    rounds: round + 1,
                    trace_ctx: ctx.trace_ctx.clone(),
                    invocations: invocations[already_recorded..].to_vec(),
                    exposure_decisions: prepared.exposure_decisions.clone(),
                    provider_response_id: None,
                });
            }

            messages.extend(
                self.execute_ollama_tool_calls(
                    ctx,
                    &request,
                    &attempt_id,
                    &prepared.descriptors_by_name,
                    tool_calls,
                    invocations,
                )
                .await,
            );
        }

        Err(PipelineError::Other(format!(
            "tool loop exceeded max_round_trips={}",
            request.max_round_trips
        )))
    }
}

/// Decide whether a requested tool call may run. A call that can't is answered
/// like a tool that failed, so that the model can correct itself. Ending the
/// loop would throw away what the earlier calls did.
fn accept_tool_call<'a>(
    request: &ToolLoopRequest,
    descriptors_by_name: &'a BTreeMap<String, ToolDescriptor>,
    index: usize,
    name: &str,
    arguments: std::result::Result<Value, ToolError>,
) -> std::result::Result<(&'a ToolDescriptor, Value), ToolError> {
    if index > 0 && !request.parallel_tool_calls {
        return Err(ToolError::new(
            ToolErrorClass::Denied,
            "not run: only one tool call at a time is allowed",
        ));
    }
    let descriptor = descriptors_by_name.get(name).ok_or_else(|| {
        ToolError::new(
            ToolErrorClass::UnknownTool,
            format!("there is no tool named {name}"),
        )
    })?;
    Ok((descriptor, arguments?))
}

/// What the model gets to see of a tool call that failed.
fn tool_error_output(error: &ToolError) -> String {
    json!({
        "error_class": error.class,
        "message": error.message,
    })
    .to_string()
}

/// The tool choice for the next round. A tool that is required in every round
/// leaves the model no way to answer, so it is only required until it has run.
fn next_tool_choice<'a>(
    request: &'a ToolLoopRequest,
    invocations: &[ToolInvocation],
) -> &'a ToolLoopChoice {
    match &request.tool_choice {
        ToolLoopChoice::Required { tool_name }
            if invocations
                .iter()
                .any(|done| done.call.descriptor_name == *tool_name) =>
        {
            &ToolLoopChoice::Auto
        }
        choice => choice,
    }
}

#[derive(Debug, Clone)]
struct OpenAiFunctionCall {
    name: String,
    call_id: String,
    arguments: std::result::Result<Value, ToolError>,
}

#[derive(Debug, Clone)]
struct OllamaFunctionCall {
    name: String,
    arguments: Value,
}

// The 0.1.1 registry runtime takes Arc in both slots. The workspace
// runtime borrows for dispatch and stores an owned snapshot in ToolCtx.
// Preserve the supplied permit in both slots without minting a new one.
trait PermitArg<'a, T> {
    fn from_shared(value: &'a Option<Arc<T>>) -> Self;
}

impl<'a, T> PermitArg<'a, T> for Option<&'a T> {
    fn from_shared(value: &'a Option<Arc<T>>) -> Self {
        value.as_deref()
    }
}

impl<'a, T> PermitArg<'a, T> for Option<Arc<T>> {
    fn from_shared(value: &'a Option<Arc<T>>) -> Self {
        value.clone()
    }
}

impl<'a, T: Clone> PermitArg<'a, T> for Option<T> {
    fn from_shared(value: &'a Option<Arc<T>>) -> Self {
        value.as_deref().cloned()
    }
}

fn build_tool_ctx(ctx: &ExecCtx, request: &ToolLoopRequest, attempt_id: &AttemptId) -> ToolCtx {
    let deadline = chrono::Utc::now()
        + chrono::Duration::from_std(ctx.limits.request_timeout)
            .unwrap_or_else(|_| chrono::Duration::seconds(60));
    ToolCtx {
        trace_ctx: ctx.trace_ctx.clone(),
        attempt_id: attempt_id.clone(),
        trial_id: TrialId::generate(),
        deadline: Some(deadline.to_rfc3339()),
        workload_class: Some("llm_pipeline_tool_loop".into()),
        budget_context: Some(ToolBudgetContext {
            budget_kind: Some("tool_loop".into()),
            max_steps: Some(request.max_round_trips),
            time_budget_ms: Some(ctx.limits.request_timeout.as_millis() as u64),
            cost_budget_units: None,
        }),
        scope: request.scope.clone(),
        dry_run: request.dry_run,
        approval_grant: request.approval_grant.clone(),
        execution_permit: PermitArg::from_shared(&request.execution_permit),
        idempotency_key: None,
        caller: format!("llm-pipeline:{}", request.model),
        planner_stage: request.planner_stage.clone(),
        parent_receipt_id: None,
        family_receipt_id: None,
        replay_parent_receipt_id: None,
        remote_oracle_lease_id: None,
        remote_slice_result_id: None,
        attestation_envelope_id: None,
        cross_runtime_replay_ticket_id: None,
        retry_owner: Some(request.retry_owner.clone()),
    }
}

fn openai_request_body(
    request: &ToolLoopRequest,
    tool_choice: &ToolLoopChoice,
    input_items: &[Value],
    tools: &[Value],
) -> Value {
    let mut body = json!({
        "model": request.model,
        "input": input_items,
        "parallel_tool_calls": request.parallel_tool_calls,
    });

    if let Some(instructions) = &request.instructions {
        body["instructions"] = json!(instructions);
    }

    if !tools.is_empty() {
        body["tools"] = Value::Array(tools.to_vec());
        body["tool_choice"] = match tool_choice {
            ToolLoopChoice::Auto => json!("auto"),
            ToolLoopChoice::None => json!("none"),
            ToolLoopChoice::Required { tool_name } => json!({
                "type": "function",
                "name": tool_name,
            }),
        };
    }

    body
}

fn ollama_request_body(
    request: &ToolLoopRequest,
    messages: &[Value],
    tools: &[Value],
    stream: bool,
) -> Value {
    let mut body = json!({
        "model": request.model,
        "messages": messages,
        "stream": stream,
        "options": {
            "temperature": request.config.temperature,
            "num_predict": request.config.max_tokens,
        }
    });

    if request.config.thinking {
        body["think"] = json!(true);
    }
    if request.config.json_mode {
        body["format"] = json!("json");
    }
    if let Some(options) = request.config.options.clone() {
        body["options"] = merge_json_objects(body["options"].clone(), options);
    }
    if !tools.is_empty() && !matches!(request.tool_choice, ToolLoopChoice::None) {
        body["tools"] = Value::Array(tools.to_vec());
    }

    body
}

async fn post_json_with_backoff(
    ctx: &ExecCtx,
    path: &str,
    body: &Value,
    api_key: Option<&str>,
    organization: Option<&str>,
) -> Result<Value> {
    let url = format!("{}{}", ctx.base_url.trim_end_matches('/'), path);
    let mut attempt = 0u32;

    loop {
        ctx.check_cancelled()?;
        let mut request = ctx.client.post(&url).json(body);
        if let Some(api_key) = api_key {
            request = request.header("Authorization", format!("Bearer {}", api_key));
        }
        if let Some(organization) = organization {
            request = request.header("OpenAI-Organization", organization);
        }
        let (error, retry_after) = match request.send().await {
            Ok(response) if response.status().is_success() => {
                return response.json().await.map_err(PipelineError::Request);
            }
            Ok(response) => {
                let retry_after = response
                    .headers()
                    .get("retry-after")
                    .and_then(|value| value.to_str().ok())
                    .and_then(|value| value.parse::<u64>().ok())
                    .map(Duration::from_secs);
                let error = PipelineError::HttpError {
                    status: response.status().as_u16(),
                    body: response.text().await.unwrap_or_default(),
                    retry_after,
                };
                (error, retry_after)
            }
            Err(error) => (PipelineError::Request(error), None),
        };

        if attempt >= ctx.backoff.max_retries || !crate::backend::is_retryable(&error, &ctx.backoff)
        {
            return Err(error);
        }

        let delay = retry_after
            .filter(|_| ctx.backoff.respect_retry_after)
            .unwrap_or_else(|| ctx.backoff.delay_for_attempt(attempt));
        tokio::time::sleep(delay).await;
        if let Some(flag) = ctx.cancel_flag() {
            if flag.load(Ordering::Relaxed) {
                return Err(PipelineError::Cancelled);
            }
        }
        attempt += 1;
    }
}

async fn post_ollama_stream(
    ctx: &ExecCtx,
    request: &ToolLoopRequest,
    messages: &[Value],
    tools: &[Value],
) -> Result<Value> {
    let url = format!("{}/api/chat", ctx.base_url.trim_end_matches('/'));
    let response = ctx
        .client
        .post(&url)
        .json(&ollama_request_body(request, messages, tools, true))
        .send()
        .await
        .map_err(PipelineError::Request)?;

    if !response.status().is_success() {
        return Err(PipelineError::HttpError {
            status: response.status().as_u16(),
            body: response.text().await.unwrap_or_default(),
            retry_after: None,
        });
    }

    let stream = response.bytes_stream().map(|chunk| {
        chunk
            .map(|chunk| chunk.to_vec())
            .map_err(PipelineError::Request)
    });

    consume_ollama_stream(ctx, stream).await
}

async fn consume_ollama_stream<S>(ctx: &ExecCtx, mut stream: S) -> Result<Value>
where
    S: futures::Stream<Item = Result<Vec<u8>>> + Unpin,
{
    let mut decoder = StreamingDecoder::new();
    let mut content = String::new();
    let mut thinking = String::new();
    let mut tool_calls = Vec::new();
    let mut watch = StreamWatch::default();

    loop {
        ctx.check_cancelled()?;
        let Some(chunk) = stream.next().await else {
            break;
        };
        let chunk = chunk?;
        for value in decoder.decode(&chunk) {
            watch.frame(&value, is_ollama_end(&value))?;
            accumulate_ollama_stream_message(&value, &mut content, &mut thinking, &mut tool_calls);
        }
    }
    ctx.check_cancelled()?;
    if let Some(value) = decoder.flush() {
        watch.frame(&value, is_ollama_end(&value))?;
        accumulate_ollama_stream_message(&value, &mut content, &mut thinking, &mut tool_calls);
    }
    watch.finish()?;

    Ok(json!({
        "message": {
            "role": "assistant",
            "content": content,
            "thinking": thinking,
            "tool_calls": tool_calls,
        }
    }))
}

fn accumulate_ollama_stream_message(
    value: &Value,
    content: &mut String,
    thinking: &mut String,
    tool_calls: &mut Vec<Value>,
) {
    let Some(message) = value.get("message") else {
        return;
    };
    if let Some(partial_content) = message.get("content").and_then(|value| value.as_str()) {
        content.push_str(partial_content);
    }
    if let Some(partial_thinking) = message.get("thinking").and_then(|value| value.as_str()) {
        thinking.push_str(partial_thinking);
    }
    if let Some(partial_tool_calls) = message.get("tool_calls").and_then(|value| value.as_array()) {
        tool_calls.extend(partial_tool_calls.iter().cloned());
    }
}

fn parse_openai_function_calls(output_items: &[Value]) -> Result<Vec<OpenAiFunctionCall>> {
    let mut calls = Vec::new();
    for item in output_items {
        if item.get("type").and_then(|value| value.as_str()) != Some("function_call") {
            continue;
        }

        let name = item
            .get("name")
            .and_then(|value| value.as_str())
            .ok_or_else(|| PipelineError::Other("OpenAI function call missing name".into()))?;
        let call_id = item
            .get("call_id")
            .or_else(|| item.get("id"))
            .and_then(|value| value.as_str())
            .ok_or_else(|| PipelineError::Other("OpenAI function call missing call_id".into()))?;
        let arguments = match item.get("arguments") {
            Some(Value::String(arguments)) if arguments.trim().is_empty() => {
                Ok(Value::Object(Default::default()))
            }
            Some(Value::String(arguments)) => serde_json::from_str(arguments).map_err(|error| {
                ToolError::new(
                    ToolErrorClass::InvalidArguments,
                    format!("the arguments are not valid JSON: {error}"),
                )
            }),
            Some(arguments) => Ok(arguments.clone()),
            None => Ok(Value::Object(Default::default())),
        };

        calls.push(OpenAiFunctionCall {
            name: name.to_string(),
            call_id: call_id.to_string(),
            arguments,
        });
    }

    Ok(calls)
}

fn parse_ollama_tool_calls(message: &Value) -> Result<Vec<OllamaFunctionCall>> {
    let raw_calls = message
        .get("tool_calls")
        .and_then(|value| value.as_array())
        .cloned()
        .unwrap_or_default();
    let mut calls = Vec::new();

    for item in raw_calls {
        let function = item
            .get("function")
            .ok_or_else(|| PipelineError::Other("Ollama tool call missing function".into()))?;
        let name = function
            .get("name")
            .and_then(|value| value.as_str())
            .ok_or_else(|| PipelineError::Other("Ollama tool call missing name".into()))?;
        let arguments = function
            .get("arguments")
            .cloned()
            .unwrap_or_else(|| Value::Object(Default::default()));
        calls.push(OllamaFunctionCall {
            name: name.to_string(),
            arguments,
        });
    }

    Ok(calls)
}

fn openai_output_text(response: &Value) -> String {
    if let Some(output_text) = response.get("output_text").and_then(|value| value.as_str()) {
        if !output_text.is_empty() {
            return output_text.to_string();
        }
    }

    let mut rendered = String::new();
    if let Some(items) = response.get("output").and_then(|value| value.as_array()) {
        for item in items {
            if item.get("type").and_then(|value| value.as_str()) != Some("message") {
                continue;
            }
            if let Some(content) = item.get("content").and_then(|value| value.as_array()) {
                for part in content {
                    if let Some(text) = part.get("text").and_then(|value| value.as_str()) {
                        rendered.push_str(text);
                    }
                }
            }
        }
    }
    rendered
}

fn merge_json_objects(left: Value, right: Value) -> Value {
    let mut merged = left.as_object().cloned().unwrap_or_default();
    for (key, value) in right.as_object().cloned().unwrap_or_default() {
        merged.insert(key, value);
    }
    Value::Object(merged)
}

fn tool_error_to_pipeline(error: ToolError) -> PipelineError {
    PipelineError::Other(error.to_string())
}

#[cfg(test)]
mod test_tools;

#[cfg(test)]
mod tests {
    use super::test_tools::{add_descriptor, AddTool};
    use super::*;
    use std::collections::VecDeque;

    #[test]
    fn permit_adapters_preserve_identity_and_absence() {
        let original = Arc::new(String::from("scope"));
        let supplied = Some(Arc::clone(&original));
        let borrowed: Option<&String> = PermitArg::from_shared(&supplied);
        let shared: Option<Arc<String>> = PermitArg::from_shared(&supplied);
        let owned: Option<String> = PermitArg::from_shared(&supplied);
        assert!(borrowed.is_some_and(|p| std::ptr::eq(p, original.as_ref())));
        assert!(shared.is_some_and(|p| Arc::ptr_eq(&p, &original)));
        assert_eq!(owned.as_ref(), supplied.as_deref());

        let absent: Option<Arc<String>> = None;
        let borrowed: Option<&String> = PermitArg::from_shared(&absent);
        let shared: Option<Arc<String>> = PermitArg::from_shared(&absent);
        let owned: Option<String> = PermitArg::from_shared(&absent);
        assert!(borrowed.is_none() && shared.is_none() && owned.is_none());
    }

    fn runner() -> ToolLoopRunner {
        let mut registry = llm_tool_runtime::ToolRegistry::new();
        registry.register(AddTool {
            descriptor: add_descriptor(),
        });
        ToolLoopRunner::from_registry(registry)
    }

    fn canned_fetcher(responses: Vec<Value>) -> impl FnMut(Value) -> JsonFetchFuture<'static> {
        let mut responses = VecDeque::from(responses);
        move |_body: Value| {
            let response = match responses.pop_front() {
                Some(response) => response,
                None => panic!("canned provider response should be available"),
            };
            Box::pin(async move { Ok(response) })
        }
    }

    #[tokio::test]
    async fn openai_tool_loop_executes_local_function_calls() {
        let ctx = ExecCtx::builder("http://provider.invalid").build();
        let mut fetch = canned_fetcher(vec![
            json!({
                "id": "resp_1",
                "output": [
                    {
                        "type": "function_call",
                        "call_id": "call_1",
                        "name": "add",
                        "arguments": "{\"a\":2,\"b\":3}"
                    }
                ]
            }),
            json!({
                "id": "resp_2",
                "output_text": "5"
            }),
        ]);
        let output = runner()
            .run_openai_responses_with_fetcher(
                &ctx,
                ToolLoopRequest::new("gpt-4.1", "add 2 and 3"),
                &mut fetch,
                &mut Vec::new(),
            )
            .await
            .unwrap();

        assert_eq!(output.final_text, "5");
        assert_eq!(output.invocations.len(), 1);
    }

    #[tokio::test]
    async fn ollama_tool_loop_executes_local_function_calls() {
        let ctx = ExecCtx::builder("http://provider.invalid").build();
        let mut fetch = canned_fetcher(vec![
            json!({
                "message": {
                    "role": "assistant",
                    "content": "",
                    "tool_calls": [
                        {
                            "type": "function",
                            "function": {
                                "index": 0,
                                "name": "add",
                                "arguments": {"a": 4, "b": 6}
                            }
                        }
                    ]
                }
            }),
            json!({
                "message": {
                    "role": "assistant",
                    "content": "10"
                }
            }),
        ]);
        let output = runner()
            .run_ollama_with_fetcher(
                &ctx,
                ToolLoopRequest::new("qwen3", "add 4 and 6"),
                &mut fetch,
                &mut Vec::new(),
            )
            .await
            .unwrap();

        assert_eq!(output.final_text, "10");
        assert_eq!(output.invocations.len(), 1);
    }

    /// A provider that does what `tool_choice` says: it calls a tool it is told
    /// to call, and answers otherwise.
    fn obedient_fetcher() -> impl FnMut(Value) -> JsonFetchFuture<'static> {
        move |body: Value| {
            let choice = &body["tool_choice"];
            let response = if choice["type"] == "function" {
                openai_calls(&[(choice["name"].as_str().unwrap(), "{\"a\":1,\"b\":2}")])
            } else {
                json!({"id": "resp", "output_text": "3"})
            };
            Box::pin(async move { Ok(response) })
        }
    }

    fn openai_calls(calls: &[(&str, &str)]) -> Value {
        let output: Vec<Value> = calls
            .iter()
            .enumerate()
            .map(|(number, (name, arguments))| {
                json!({
                    "type": "function_call",
                    "call_id": format!("call_{number}"),
                    "name": name,
                    "arguments": arguments,
                })
            })
            .collect();
        json!({"id": "resp", "output": output})
    }

    #[tokio::test]
    async fn a_required_tool_runs_once_and_then_the_model_may_answer() {
        let ctx = ExecCtx::builder("http://provider.invalid").build();
        let mut request = ToolLoopRequest::new("m", "add 1 and 2");
        request.tool_choice = ToolLoopChoice::Required {
            tool_name: "add".into(),
        };
        let output = runner()
            .run_openai_responses_with_fetcher(
                &ctx,
                request,
                &mut obedient_fetcher(),
                &mut Vec::new(),
            )
            .await
            .unwrap();
        assert_eq!(output.final_text, "3");
        assert_eq!(output.invocations.len(), 1);
    }

    #[tokio::test]
    async fn an_openai_call_that_cannot_run_is_answered_with_an_error() {
        let ctx = ExecCtx::builder("http://provider.invalid").build();
        let good = ("add", "{\"a\":1,\"b\":2}");
        for (calls, refused, error_class, runs) in [
            (vec![("subtract", "{}")], 0, "unknown_tool", 0),
            (vec![("add", "{\"a\":1,")], 0, "invalid_arguments", 0),
            (vec![good, good], 1, "denied", 1),
        ] {
            let bodies = Arc::new(std::sync::Mutex::new(Vec::new()));
            let seen = bodies.clone();
            let mut canned = canned_fetcher(vec![
                openai_calls(&calls),
                json!({"id": "resp", "output_text": "sorry"}),
            ]);
            let mut fetch = move |body: Value| {
                seen.lock().unwrap().push(body.clone());
                canned(body)
            };
            let output = runner()
                .run_openai_responses_with_fetcher(
                    &ctx,
                    ToolLoopRequest::new("m", "add 1 and 2"),
                    &mut fetch,
                    &mut Vec::new(),
                )
                .await
                .unwrap();
            assert_eq!(output.final_text, "sorry");
            assert_eq!(output.invocations.len(), runs);

            // Every call needs its output, or the provider refuses the request.
            let input = bodies.lock().unwrap()[1]["input"].clone();
            let outputs = &input.as_array().unwrap()[1 + calls.len()..];
            assert_eq!(outputs.len(), calls.len());
            let refusal: Value =
                serde_json::from_str(outputs[refused]["output"].as_str().unwrap()).unwrap();
            assert_eq!(refusal["error_class"], error_class);
        }
    }

    #[tokio::test]
    async fn an_ollama_call_that_cannot_run_is_answered_with_an_error() {
        let ctx = ExecCtx::builder("http://provider.invalid").build();
        let call = |name: &str| json!({"function": {"name": name, "arguments": {"a": 1, "b": 2}}});
        let mut fetch = canned_fetcher(vec![
            json!({"message": {"tool_calls": [call("subtract")]}}),
            json!({"message": {"tool_calls": [call("add"), call("add")]}}),
            json!({"message": {"content": "3"}}),
        ]);
        let output = runner()
            .run_ollama_with_fetcher(
                &ctx,
                ToolLoopRequest::new("m", "add 1 and 2"),
                &mut fetch,
                &mut Vec::new(),
            )
            .await
            .unwrap();
        assert_eq!(output.final_text, "3");
        assert_eq!(output.invocations.len(), 1);
    }

    #[tokio::test]
    async fn a_failed_loop_leaves_a_record_of_the_tools_that_ran() {
        let ctx = ExecCtx::builder("http://provider.invalid").build();
        let mut request = ToolLoopRequest::new("m", "add 1 and 2");
        request.max_round_trips = 2;
        let mut invocations = Vec::new();

        let call = openai_calls(&[("add", "{\"a\":1,\"b\":2}")]);
        let mut fetch = canned_fetcher(vec![call.clone(), call]);
        let failed = runner()
            .run_openai_responses_with_fetcher(&ctx, request.clone(), &mut fetch, &mut invocations)
            .await;
        assert!(failed.is_err());
        assert_eq!(invocations.len(), 2);

        // A later loop adds to the same record and reports only its own calls.
        let call = json!({"function": {"name": "add", "arguments": {"a": 1, "b": 2}}});
        let mut fetch = canned_fetcher(vec![
            json!({"message": {"tool_calls": [call]}}),
            json!({"message": {"content": "3"}}),
        ]);
        let output = runner()
            .run_ollama_with_fetcher(&ctx, request, &mut fetch, &mut invocations)
            .await
            .unwrap();
        assert_eq!(output.invocations.len(), 1);
        assert_eq!(invocations.len(), 3);
    }

    #[tokio::test]
    async fn ollama_streaming_checks_cancellation_between_chunks() {
        use futures::stream::poll_fn;
        use std::task::Poll;

        let cancel = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let ctx = ExecCtx::builder("http://provider.invalid")
            .cancellation(Some(cancel.clone()))
            .build();
        let first = b"{\"message\":{\"content\":\"hello\"}}\n".to_vec();
        let second = b"{\"message\":{\"content\":\" world\"}}\n".to_vec();
        let cancel_for_stream = cancel.clone();
        let mut step = 0;

        let stream = poll_fn(move |_cx| match step {
            0 => {
                step = 1;
                cancel_for_stream.store(true, Ordering::Relaxed);
                Poll::Ready(Some(Ok(first.clone())))
            }
            1 => {
                step = 2;
                Poll::Ready(Some(Ok(second.clone())))
            }
            _ => Poll::Ready(None),
        });

        let err = consume_ollama_stream(&ctx, stream).await.unwrap_err();
        assert!(matches!(err, PipelineError::Cancelled));
    }
}
