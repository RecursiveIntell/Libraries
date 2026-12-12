use async_trait::async_trait;
use llm_tool_runtime::{
    Tool, ToolApprovalKind, ToolBackendKind, ToolCall, ToolCtx, ToolDescriptor, ToolError,
    ToolExposureMode, ToolExposurePolicy, ToolIdempotencyClass, ToolOutputMode,
    ToolReceiptPersistence, ToolResult, ToolSideEffectClass,
};
use serde_json::json;

#[derive(Clone)]
pub(super) struct AddTool {
    pub(super) descriptor: ToolDescriptor,
}

#[async_trait]
impl Tool for AddTool {
    fn descriptor(&self) -> &ToolDescriptor {
        &self.descriptor
    }

    async fn invoke(
        &self,
        _ctx: &ToolCtx,
        call: &ToolCall,
    ) -> std::result::Result<ToolResult, ToolError> {
        let a = call
            .arguments
            .get("a")
            .and_then(|value| value.as_i64())
            .unwrap_or(0);
        let b = call
            .arguments
            .get("b")
            .and_then(|value| value.as_i64())
            .unwrap_or(0);
        Ok(ToolResult::text((a + b).to_string()))
    }
}

pub(super) fn add_descriptor() -> ToolDescriptor {
    ToolDescriptor {
        name: "add".into(),
        version: "1.0.0".into(),
        description: Some("Add two numbers".into()),
        backend_kind: ToolBackendKind::LocalFunction,
        input_schema: json!({
            "type": "object",
            "required": ["a", "b"],
            "properties": {
                "a": {"type": "integer"},
                "b": {"type": "integer"}
            },
            "additionalProperties": false
        }),
        output_mode: ToolOutputMode::Text,
        read_only: true,
        side_effect_class: ToolSideEffectClass::ReadOnly,
        idempotency_class: ToolIdempotencyClass::Idempotent,
        approval_kind: ToolApprovalKind::None,
        timeout_ms: 5_000,
        concurrency_key: None,
        cache_ttl_ms: None,
        exposure_mode: ToolExposureMode::Auto,
        mcp_surface_kind: llm_tool_runtime::McpSurfaceKind::Tool,
        exposure_policy: ToolExposurePolicy::default(),
        receipt_persistence: ToolReceiptPersistence::Ephemeral,
        output_size_limit_bytes: None,
        provider_payload: None,
    }
}
