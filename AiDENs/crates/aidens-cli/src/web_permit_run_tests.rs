//! CLI-level witnesses for `aidens run --permit-json` (W-G4, D-G4).
//!
//! These drive the real `run_once_command` path with a MOCK web transport.
//! No live Keenable call is made. The canary is generated at test time.

use super::*;
use aidens_contracts::{ArtifactId, CanonicalToolSideEffectClass, PermitGrantV1};
use aidens_tool_kit::{
    KeenableClient, KeenableConfig, KeenableError, KeenableHttpRequest, KeenableHttpResponse,
    KeenableTransport, WebSearchProvider, KEENABLE_DEFAULT_BASE_URL,
};
use async_trait::async_trait;
use std::sync::{Arc, Mutex};

const FETCH_TOOL: &str = "aidens:web-fetch:1";

fn temp_root() -> std::path::PathBuf {
    std::env::temp_dir().join(format!(
        "aidens-w-g4-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ))
}

/// Records every request the CLI would send, and returns a canned body.
#[derive(Default)]
struct CountingTransport {
    urls: Mutex<Vec<String>>,
    body: String,
}

#[async_trait]
impl KeenableTransport for CountingTransport {
    async fn post_json(
        &self,
        request: &KeenableHttpRequest,
    ) -> Result<KeenableHttpResponse, KeenableError> {
        self.urls.lock().unwrap().push(request.url.clone());
        Ok(KeenableHttpResponse {
            status: 200,
            retry_after: None,
            body: self.body.clone(),
        })
    }
}

fn research_config(root: &std::path::Path, sandbox: &std::path::Path) -> std::path::PathBuf {
    let path = root.join("aidens.research.toml");
    std::fs::write(
        &path,
        format!(
            r#"app_id = "w-g4-research"
profile_id = "research-workbench"
memory_mode = "disabled"
receipt_level = "full"

[provider]
kind = "mock"
mock_response = "{{\"tool_id\":\"{FETCH_TOOL}\",\"input\":{{\"urls\":[\"https://example.com/a\"]}}}}\n---aidens-next-response---\nfinal answer: {{{{last_tool_output_text}}}}"

[tools]
sandbox_root = "{}"
enabled_bundles = ["repo-read", "repo-list", "file-stat", "repo-search", "web-fetch"]
web_provider = "keenable"

[security]
approval_mode = "require-side-effects"
network_policy = "permit-gated"
write_policy = "approval-required"

[receipts]
store_root = "{}"
"#,
            sandbox.display(),
            root.join("receipts").display()
        ),
    )
    .unwrap();
    path
}

fn fetch_page_body(canary: &str) -> String {
    serde_json::json!({
        "results": [{
            "url": "https://example.com/a",
            "title": "A",
            "content": canary,
            "error": null
        }]
    })
    .to_string()
}

fn permit_json_for(tool_id: &str, origin: &str) -> String {
    let grant = PermitGrantV1::scoped(
        CanonicalToolSideEffectClass::Analysis,
        tool_id,
        origin,
        "operator",
    );
    serde_json::to_string(&vec![grant]).unwrap()
}

fn mock_provider(body: String) -> (Arc<dyn WebSearchProvider>, Arc<CountingTransport>) {
    let transport = Arc::new(CountingTransport {
        urls: Mutex::new(Vec::new()),
        body,
    });
    let provider: Arc<dyn WebSearchProvider> = Arc::new(KeenableClient::new(
        KeenableConfig::keyless(),
        transport.clone(),
    ));
    (provider, transport)
}

#[test]
fn run_without_permit_json_makes_no_web_request() {
    let root = temp_root();
    std::fs::create_dir_all(&root).unwrap();
    let config = research_config(&root, &root);
    let (provider, transport) = mock_provider(fetch_page_body("unused"));
    let output = run_once_with_web_provider(
        Some(config.display().to_string()),
        vec!["research".into()],
        None,
        Some(provider),
    )
    .unwrap();
    assert!(
        transport.urls.lock().unwrap().is_empty(),
        "no permit means no HTTP request"
    );
    // The runner blocks the unexposed web tool and stops the turn. The
    // security outcome is "zero requests"; the text is the runner's own stop.
    assert!(
        output.contains("Turn stopped"),
        "no permit must stop the turn, got: {output}"
    );
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn run_with_exact_scope_permit_makes_one_request_and_marks_output() {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let canary = format!("CANARY-W-G4-{nanos}");
    let root = temp_root();
    std::fs::create_dir_all(&root).unwrap();
    let config = research_config(&root, &root);
    let permit = permit_json_for(FETCH_TOOL, KEENABLE_DEFAULT_BASE_URL);
    let (provider, transport) = mock_provider(fetch_page_body(&canary));
    let output = run_once_with_web_provider(
        Some(config.display().to_string()),
        vec!["research".into()],
        Some(permit),
        Some(provider),
    )
    .unwrap();
    assert_eq!(transport.urls.lock().unwrap().len(), 1);
    assert!(
        output.contains("UNTRUSTED WEB DATA"),
        "fetched page must carry the untrusted-data marker"
    );
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn run_with_wrong_origin_permit_is_denied_without_request() {
    let root = temp_root();
    std::fs::create_dir_all(&root).unwrap();
    let config = research_config(&root, &root);
    let permit = permit_json_for(FETCH_TOOL, "https://other.example");
    let (provider, transport) = mock_provider(fetch_page_body("unused"));
    let _ = run_once_with_web_provider(
        Some(config.display().to_string()),
        vec!["research".into()],
        Some(permit),
        Some(provider),
    );
    assert!(
        transport.urls.lock().unwrap().is_empty(),
        "a permit for another origin must not authorize a request"
    );
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn run_scoped_permit_for_another_run_does_not_cover_this_run() {
    let mut grant = PermitGrantV1::scoped(
        CanonicalToolSideEffectClass::Analysis,
        FETCH_TOOL,
        KEENABLE_DEFAULT_BASE_URL,
        "operator",
    );
    grant.run_id = Some(ArtifactId::new("run:other"));
    let json = serde_json::to_string(&vec![grant]).unwrap();
    let root = temp_root();
    std::fs::create_dir_all(&root).unwrap();
    let config = research_config(&root, &root);
    let (provider, transport) = mock_provider(fetch_page_body("unused"));
    let _ = run_once_with_web_provider(
        Some(config.display().to_string()),
        vec!["research".into()],
        Some(json),
        Some(provider),
    );
    assert!(transport.urls.lock().unwrap().is_empty());
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn permit_approve_grants_a_bounded_default_expiry() {
    let request = aidens_contracts::ApprovalRequestV1::scoped(
        FETCH_TOOL,
        CanonicalToolSideEffectClass::Analysis,
        KEENABLE_DEFAULT_BASE_URL,
        "side-effect tool requires explicit scoped permit",
    );
    let out = permit_command(PermitCommand::Approve {
        request_id: request.request_id.as_str().to_string(),
        tool_id: FETCH_TOOL.into(),
        risk: "network".into(),
        sandbox_root: KEENABLE_DEFAULT_BASE_URL.into(),
        decided_by: "operator".into(),
    })
    .unwrap();
    let decision: aidens_contracts::ApprovalDecisionV1 = serde_json::from_str(&out).unwrap();
    let grant = decision.permit_grant.expect("approved grant");
    let expires_at = grant
        .expires_at
        .expect("a CLI approval must carry a bounded expiry, not None");
    assert_eq!(
        expires_at - grant.granted_at,
        chrono::Duration::minutes(15),
        "default TTL is 15 minutes (D-G4)"
    );
}

#[test]
fn permit_revoke_is_honoured_by_a_later_run_with_the_same_grant() {
    let grant = PermitGrantV1::scoped(
        CanonicalToolSideEffectClass::Analysis,
        FETCH_TOOL,
        KEENABLE_DEFAULT_BASE_URL,
        "operator",
    );
    let grant_json = serde_json::to_string(&vec![grant.clone()]).unwrap();
    let revocation = permit_command(PermitCommand::Revoke {
        permit_id: grant.permit_id.as_str().to_string(),
        tool_id: FETCH_TOOL.into(),
        risk: "network".into(),
        sandbox_root: KEENABLE_DEFAULT_BASE_URL.into(),
        reason: "operator-revoked".into(),
    })
    .unwrap();
    // The revoke output is the owner revocation record, not a bare receipt.
    assert!(revocation.contains(grant.permit_id.as_str()));

    let root = temp_root();
    std::fs::create_dir_all(&root).unwrap();
    let config = research_config(&root, &root);
    let (provider, transport) = mock_provider(fetch_page_body("unused"));
    // Round trip: the revoke output carries the owner revocation record, which
    // is parsed back into the typed record and fed to the run.
    let revocation_value: serde_json::Value = serde_json::from_str(&revocation).unwrap();
    let record: aidens_permit_kit::PermitRevocationV1 =
        serde_json::from_value(revocation_value["revocation"].clone()).unwrap();
    let _ = run_once_with_web_provider_and_revocations(
        Some(config.display().to_string()),
        vec!["research".into()],
        Some(grant_json),
        Some(vec![record]),
        Some(provider),
    );
    assert!(
        transport.urls.lock().unwrap().is_empty(),
        "a revoked grant must not authorize a request"
    );
    let _ = std::fs::remove_dir_all(&root);
}
