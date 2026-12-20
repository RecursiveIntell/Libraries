//! Exercise the workspace Forge sink through the public provider API.
#[path = "../src/tool_loop/test_tools.rs"]
mod test_tools;

use forge_engine::{ForgeStore, ForgeToolReceiptSink};
use llm_pipeline::{ExecCtx, ToolLoopRequest, ToolLoopRunner};
use llm_tool_runtime::ToolReceiptPersistence;
use serde_json::json;
use std::sync::Arc;
use test_tools::{add_descriptor, AddTool};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt};

fn durable_runner(store: Arc<ForgeStore>) -> ToolLoopRunner {
    let mut registry = llm_tool_runtime::ToolRegistry::new();
    let mut descriptor = add_descriptor();
    descriptor.receipt_persistence = ToolReceiptPersistence::ForgeRaw;
    registry.register(AddTool { descriptor });
    ToolLoopRunner::from_registry_with_receipt_sink(
        registry,
        Arc::new(ForgeToolReceiptSink::new(store)),
    )
}

#[tokio::test]
async fn openai_tool_loop_persists_forge_raw_receipts_via_receipt_sink() {
    let dir = tempfile::TempDir::new().unwrap();
    let store = Arc::new(ForgeStore::open(&dir.path().join("forge.db")).unwrap());
    let replies = [
        json!({
            "id": "resp_receipt_1",
            "output": [
                {
                    "type": "function_call",
                    "call_id": "call_receipt_1",
                    "name": "add",
                    "arguments": "{\"a\":1,\"b\":2}"
                }
            ]
        }),
        json!({
            "id": "resp_receipt_2",
            "output_text": "3"
        }),
    ];
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let ctx = ExecCtx::builder(format!("http://{}", listener.local_addr().unwrap())).build();
    let server = tokio::spawn(async move {
        for reply in replies {
            let (socket, _) = listener.accept().await.unwrap();
            let mut stream = tokio::io::BufReader::new(socket);
            let mut length = None;
            loop {
                let mut line = String::new();
                assert!(stream.read_line(&mut line).await.unwrap() > 0);
                if line == "\r\n" {
                    break;
                }
                if let Some(n) = line.to_ascii_lowercase().strip_prefix("content-length:") {
                    length = Some(n.trim().parse::<usize>().unwrap());
                }
            }
            let mut body = vec![0; length.unwrap()];
            stream.read_exact(&mut body).await.unwrap();
            let reply = reply.to_string();
            let message = format!("HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{reply}", reply.len());
            stream
                .get_mut()
                .write_all(message.as_bytes())
                .await
                .unwrap();
        }
    });

    let output = durable_runner(store.clone())
        .run_openai_responses(&ctx, ToolLoopRequest::new("gpt-4.1", "add 1 and 2"))
        .await
        .unwrap();

    server.await.unwrap();
    assert_eq!(output.final_text, "3");
    assert_eq!(output.invocations.len(), 1);

    let receipt_id = &output.invocations[0].receipt.receipt_id;
    let stored = match store.get_tool_receipt(receipt_id) {
        Ok(Some(stored)) => stored,
        Ok(None) => panic!("receipt should persist to Forge"),
        Err(err) => panic!("receipt lookup should succeed: {err}"),
    };

    assert_eq!(stored.tool_name, "add");
    assert_eq!(stored.tool_version, "1.0.0");
    assert_eq!(stored.provider_call_id.as_deref(), Some("call_receipt_1"));
    assert_eq!(stored.trace_id, output.trace_ctx.trace_id);
}
