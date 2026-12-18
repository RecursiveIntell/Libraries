use super::*;
use aidens_contracts::PermitGrantV1;
use std::sync::{Arc, Mutex};

const TEST_KEY: &str = "kn-test-secret-key-0123456789";

#[derive(Default)]
struct MockTransport {
    requests: Mutex<Vec<KeenableHttpRequest>>,
    response: Mutex<Option<Result<KeenableHttpResponse, KeenableError>>>,
}

impl MockTransport {
    fn answering(status: u16, body: &str) -> Arc<Self> {
        Arc::new(Self {
            requests: Mutex::new(Vec::new()),
            response: Mutex::new(Some(Ok(KeenableHttpResponse {
                status,
                retry_after: None,
                body: body.into(),
            }))),
        })
    }

    fn answering_with_retry_after(status: u16, body: &str, retry_after: &str) -> Arc<Self> {
        Arc::new(Self {
            requests: Mutex::new(Vec::new()),
            response: Mutex::new(Some(Ok(KeenableHttpResponse {
                status,
                retry_after: Some(retry_after.into()),
                body: body.into(),
            }))),
        })
    }

    fn requests(&self) -> Vec<KeenableHttpRequest> {
        self.requests.lock().unwrap().clone()
    }
}

#[async_trait::async_trait]
impl KeenableTransport for MockTransport {
    async fn post_json(
        &self,
        request: &KeenableHttpRequest,
    ) -> Result<KeenableHttpResponse, KeenableError> {
        self.requests.lock().unwrap().push(request.clone());
        self.response
            .lock()
            .unwrap()
            .clone()
            .unwrap_or_else(|| Err(KeenableError::Decode("mock has no response".into())))
    }
}

const SEARCH_OK: &str = r#"{
    "results": [
        {"title": "Rust", "url": "https://www.rust-lang.org/", "snippet": "A language", "description": "deprecated", "score": 0.9},
        {"url": "https://doc.rust-lang.org/book/", "snippet": "The book"}
    ],
    "warnings": ["mode pro fell back to realtime"],
    "request_id": "req-123"
}"#;

const FETCH_OK: &str = r#"{
    "results": [
        {"url": "https://example.com/a", "title": "A", "content": "page a text", "error": null},
        {"url": "https://example.com/b", "title": null, "content": null, "error": "timeout"}
    ]
}"#;

fn keyless_client(transport: Arc<MockTransport>) -> KeenableClient {
    KeenableClient::new(KeenableConfig::keyless(), transport)
}

fn keyed_client(transport: Arc<MockTransport>) -> KeenableClient {
    let key = KeenableApiKey::new(TEST_KEY).unwrap();
    KeenableClient::new(KeenableConfig::keyless().with_api_key(key), transport)
}

fn web_bundles() -> Vec<String> {
    WEB_TOOL_BUNDLES
        .iter()
        .map(|bundle| (*bundle).into())
        .collect()
}

fn web_permit_policy(tool_id: &str) -> PermitPolicyV1 {
    PermitPolicyV1::default().with_grant(PermitGrantV1::scoped(
        CanonicalToolSideEffectClass::Analysis,
        tool_id,
        KEENABLE_DEFAULT_BASE_URL,
        "test-operator",
    ))
}

#[tokio::test]
async fn keyless_search_uses_public_path_without_api_key() {
    let transport = MockTransport::answering(200, SEARCH_OK);
    let client = keyless_client(transport.clone());
    client
        .search(&KeenableSearchRequest::new("rust"))
        .await
        .unwrap();
    let requests = transport.requests();
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].url, "https://api.keenable.ai/v1/search/public");
    assert_eq!(requests[0].header("X-Keenable-Title"), Some("AiDENs"));
    assert_eq!(requests[0].header("X-API-Key"), None);
}

#[tokio::test]
async fn keyed_search_uses_keyed_path_and_sends_key() {
    let transport = MockTransport::answering(200, SEARCH_OK);
    let client = keyed_client(transport.clone());
    client
        .search(&KeenableSearchRequest::new("rust"))
        .await
        .unwrap();
    let requests = transport.requests();
    assert_eq!(requests[0].url, "https://api.keenable.ai/v1/search");
    assert_eq!(requests[0].header("X-API-Key"), Some(TEST_KEY));
    assert_eq!(requests[0].header("X-Keenable-Title"), Some("AiDENs"));
}

#[tokio::test]
async fn fetch_paths_follow_key_presence_and_title_is_always_sent() {
    let keyless = MockTransport::answering(200, FETCH_OK);
    keyless_client(keyless.clone())
        .fetch(&KeenableFetchRequest::new(["https://example.com/a"]))
        .await
        .unwrap();
    let keyed = MockTransport::answering(200, FETCH_OK);
    keyed_client(keyed.clone())
        .fetch(&KeenableFetchRequest::new(["https://example.com/a"]))
        .await
        .unwrap();
    let keyless_request = &keyless.requests()[0];
    let keyed_request = &keyed.requests()[0];
    assert_eq!(
        keyless_request.url,
        "https://api.keenable.ai/v1/fetch/public"
    );
    assert_eq!(keyed_request.url, "https://api.keenable.ai/v1/fetch");
    assert_eq!(keyless_request.header("X-Keenable-Title"), Some("AiDENs"));
    assert_eq!(keyed_request.header("X-Keenable-Title"), Some("AiDENs"));
    assert_eq!(keyless_request.header("X-API-Key"), None);
    assert_eq!(
        keyless_request.body,
        serde_json::json!({"urls": ["https://example.com/a"]})
    );
}

#[tokio::test]
async fn session_header_is_sent_only_when_configured() {
    let transport = MockTransport::answering(200, SEARCH_OK);
    let client = KeenableClient::new(
        KeenableConfig::keyless().with_session_id("session-7"),
        transport.clone(),
    );
    client
        .search(&KeenableSearchRequest::new("rust"))
        .await
        .unwrap();
    assert_eq!(
        transport.requests()[0].header("X-Keenable-Session-Id"),
        Some("session-7")
    );
    let plain = MockTransport::answering(200, SEARCH_OK);
    keyless_client(plain.clone())
        .search(&KeenableSearchRequest::new("rust"))
        .await
        .unwrap();
    assert_eq!(plain.requests()[0].header("X-Keenable-Session-Id"), None);
}

#[tokio::test]
async fn search_body_carries_only_fields_that_are_set() {
    let transport = MockTransport::answering(200, SEARCH_OK);
    let client = keyless_client(transport.clone());
    let mut request = KeenableSearchRequest::new("rust async");
    request.mode = Some(KeenableSearchMode::Realtime);
    request.max_results = Some(5);
    request.exclude_domains = Some(vec!["example.com".into()]);
    client.search(&request).await.unwrap();
    assert_eq!(
        transport.requests()[0].body,
        serde_json::json!({
            "query": "rust async",
            "mode": "realtime",
            "exclude_domains": ["example.com"],
            "max_results": 5
        })
    );

    let bare = MockTransport::answering(200, SEARCH_OK);
    keyless_client(bare.clone())
        .search(&KeenableSearchRequest::new("only query"))
        .await
        .unwrap();
    assert_eq!(
        bare.requests()[0].body,
        serde_json::json!({"query": "only query"})
    );
}

#[tokio::test]
async fn search_response_is_parsed_and_deprecated_description_ignored() {
    let transport = MockTransport::answering(200, SEARCH_OK);
    let response = keyless_client(transport)
        .search(&KeenableSearchRequest::new("rust"))
        .await
        .unwrap();
    assert_eq!(response.results.len(), 2);
    assert_eq!(response.results[0].title.as_deref(), Some("Rust"));
    assert_eq!(response.results[0].snippet.as_deref(), Some("A language"));
    assert_eq!(response.results[1].title, None);
    assert_eq!(response.warnings, vec!["mode pro fell back to realtime"]);
    assert_eq!(response.request_id.as_deref(), Some("req-123"));
}

#[tokio::test]
async fn fetch_response_keeps_per_page_errors() {
    let transport = MockTransport::answering(200, FETCH_OK);
    let response = keyless_client(transport)
        .fetch(&KeenableFetchRequest::new([
            "https://example.com/a",
            "https://example.com/b",
        ]))
        .await
        .unwrap();
    assert_eq!(response.results.len(), 2);
    assert_eq!(response.results[0].content.as_deref(), Some("page a text"));
    assert_eq!(response.results[1].error.as_deref(), Some("timeout"));
}

#[tokio::test]
async fn rate_limit_maps_to_typed_retryable_error() {
    let transport = MockTransport::answering(
        429,
        r#"{"code":"rate_limited","type":"rate_limit_error","message":"hourly cap reached","fix":"add an API key","retryable":true,"retry_after_seconds":120}"#,
    );
    let error = keyless_client(transport)
        .search(&KeenableSearchRequest::new("rust"))
        .await
        .unwrap_err();
    assert_eq!(error.reason_code(), "keenable-rate-limited");
    assert!(error.retryable());
    assert_eq!(error.retry_after_seconds(), Some(120));
    let KeenableError::RateLimited(api) = error else {
        panic!("expected rate limit error");
    };
    assert_eq!(api.status, 429);
    assert_eq!(api.code.as_deref(), Some("rate_limited"));
    assert_eq!(api.error_type.as_deref(), Some("rate_limit_error"));
    assert_eq!(api.fix.as_deref(), Some("add an API key"));
}

#[tokio::test]
async fn rate_limit_without_json_uses_retry_after_header() {
    let transport = MockTransport::answering_with_retry_after(429, "Too Many Requests", "30");
    let error = keyless_client(transport)
        .search(&KeenableSearchRequest::new("rust"))
        .await
        .unwrap_err();
    assert!(matches!(error, KeenableError::RateLimited(_)));
    assert!(error.retryable());
    assert_eq!(error.retry_after_seconds(), Some(30));
}

#[tokio::test]
async fn api_errors_keep_retryable_flag_from_keenable() {
    let transport = MockTransport::answering(
        400,
        r#"{"code":"invalid_query","type":"invalid_request_error","fix":"shorten the query","retryable":false}"#,
    );
    let error = keyless_client(transport)
        .search(&KeenableSearchRequest::new("rust"))
        .await
        .unwrap_err();
    assert_eq!(error.reason_code(), "keenable-api-error");
    assert!(!error.retryable());
    assert_eq!(error.retry_after_seconds(), None);

    let server = MockTransport::answering(503, "upstream down");
    let error = keyless_client(server)
        .search(&KeenableSearchRequest::new("rust"))
        .await
        .unwrap_err();
    assert!(matches!(error, KeenableError::Api(_)));
    assert!(error.retryable());
}

#[tokio::test]
async fn invalid_requests_never_reach_the_transport() {
    let transport = MockTransport::answering(200, SEARCH_OK);
    let client = keyless_client(transport.clone());
    let mut request = KeenableSearchRequest::new("rust");
    request.max_results = Some(51);
    assert!(matches!(
        client.search(&request).await,
        Err(KeenableError::InvalidRequest(_))
    ));
    assert!(matches!(
        client.search(&KeenableSearchRequest::new("   ")).await,
        Err(KeenableError::InvalidRequest(_))
    ));
    assert!(matches!(
        client
            .fetch(&KeenableFetchRequest::new(["file:///etc/passwd"]))
            .await,
        Err(KeenableError::InvalidRequest(_))
    ));
    assert!(transport.requests().is_empty());
}

#[test]
fn api_key_never_appears_in_debug_output() {
    let transport = MockTransport::answering(200, SEARCH_OK);
    let client = keyed_client(transport);
    let request = KeenableHttpRequest {
        url: "https://api.keenable.ai/v1/search".into(),
        headers: client.config().headers(),
        body: serde_json::json!({"query": "rust"}),
    };
    let mut registry = ToolRegistryV1::default();
    registry
        .register_web_tools(Arc::new(client.clone()), &web_bundles())
        .unwrap();
    for rendered in [
        format!("{client:?}"),
        format!("{:?}", client.config()),
        format!("{request:?}"),
        format!("{registry:?}"),
        format!("{:?}", ToolDispatcher::new(registry.clone())),
    ] {
        assert!(!rendered.contains(TEST_KEY), "{rendered}");
    }
    assert!(format!("{request:?}").contains("<redacted>"));
    assert_eq!(client.config().access_label(), "api-key");
}

#[test]
fn blank_api_key_means_keyless() {
    assert!(KeenableApiKey::new("   ").is_none());
    assert!(!KeenableConfig::keyless().is_keyed());
}

#[test]
fn web_tools_register_only_for_their_bundles() {
    let transport = MockTransport::answering(200, SEARCH_OK);
    let registry = registry_from_enabled_bundles_with_web_provider(
        &["repo-read".into(), "web-search".into()],
        None,
        Arc::new(keyless_client(transport)),
    )
    .unwrap();
    assert!(registry.contains_tool_id(WEB_SEARCH_TOOL_ID));
    assert!(registry.can_execute(WEB_SEARCH_TOOL_ID));
    assert!(!registry.contains_tool_id(WEB_FETCH_TOOL_ID));

    let local_only =
        registry_from_enabled_bundles(&["repo-read".into(), "repo-search".into()], None);
    assert!(!local_only.contains_tool_id(WEB_SEARCH_TOOL_ID));
    assert!(!local_only.contains_tool_id(WEB_FETCH_TOOL_ID));
    assert!(!local_only.contains_tool_id("aidens:network:1"));
}

#[test]
fn web_tools_are_network_class_and_need_a_permit_to_be_exposed() {
    let transport = MockTransport::answering(200, SEARCH_OK);
    let mut registry = ToolRegistryV1::default();
    registry
        .register_web_tools(Arc::new(keyless_client(transport)), &web_bundles())
        .unwrap();
    for tool_id in [WEB_SEARCH_TOOL_ID, WEB_FETCH_TOOL_ID] {
        let descriptor = registry.descriptor(tool_id).unwrap();
        assert_eq!(
            descriptor.risk_class,
            CanonicalToolSideEffectClass::Analysis
        );
        assert!(!descriptor.read_only);
    }

    let default_exposure = registry.plan_exposure(&ToolExposurePolicyV1::coding_agent_default());
    assert!(default_exposure.exposed_tool_ids.is_empty());
    assert!(default_exposure
        .reason_codes
        .contains(&"risk-blocked:analysis".into()));

    let unpermitted = registry.plan_exposure(&ToolExposurePolicyV1::research_default());
    assert!(unpermitted.exposed_tool_ids.is_empty());
    assert_eq!(unpermitted.blocked_tool_ids.len(), 2);
    assert_eq!(unpermitted.approval_requests.len(), 2);
    assert!(unpermitted
        .approval_requests
        .iter()
        .all(|request| request.scope.contains(KEENABLE_DEFAULT_BASE_URL)));

    let permitted = registry.plan_exposure(
        &ToolExposurePolicyV1::research_default()
            .with_permit_policy(web_permit_policy(WEB_SEARCH_TOOL_ID)),
    );
    assert_eq!(
        permitted.exposed_tool_ids,
        vec![WEB_SEARCH_TOOL_ID.to_string()]
    );
    assert_eq!(
        permitted.blocked_tool_ids,
        vec![WEB_FETCH_TOOL_ID.to_string()]
    );
}

#[test]
fn network_policy_is_only_widened_for_web_bundles() {
    let base = ToolExposurePolicyV1::read_only_default();
    assert_eq!(
        base.clone()
            .allowing_network_tools_for_bundles(&["repo-read".into()]),
        base
    );
    assert!(base
        .allowing_network_tools_for_bundles(&web_bundles())
        .allowed_risk_classes
        .contains(&CanonicalToolSideEffectClass::Analysis));
}

#[tokio::test]
async fn dispatcher_requires_a_permit_scoped_to_keenable() {
    let transport = MockTransport::answering(200, SEARCH_OK);
    let mut registry = ToolRegistryV1::default();
    registry
        .register_web_tools(Arc::new(keyless_client(transport.clone())), &web_bundles())
        .unwrap();

    let error = ToolDispatcher::new(registry.clone())
        .invoke(WEB_SEARCH_TOOL_ID, serde_json::json!({"query": "rust"}))
        .await
        .unwrap_err();
    let error = error.downcast_ref::<ToolInvocationError>().unwrap();
    assert!(error
        .receipt()
        .reason_codes
        .contains(&"permit-required:analysis".into()));
    assert_eq!(
        error
            .approval_request()
            .map(|request| request.scope.clone()),
        Some(format!(
            "tool={WEB_SEARCH_TOOL_ID};sandbox={KEENABLE_DEFAULT_BASE_URL}"
        ))
    );

    let wrong_scope = PermitPolicyV1::default().with_grant(PermitGrantV1::scoped(
        CanonicalToolSideEffectClass::Analysis,
        WEB_SEARCH_TOOL_ID,
        "/some/sandbox",
        "test-operator",
    ));
    assert!(ToolDispatcher::new(registry)
        .with_permit_policy(wrong_scope)
        .invoke(WEB_SEARCH_TOOL_ID, serde_json::json!({"query": "rust"}))
        .await
        .is_err());
    assert!(transport.requests().is_empty());
}

#[tokio::test]
async fn permitted_search_returns_cited_results_with_deterministic_ids() {
    let run = || async {
        let transport = MockTransport::answering(200, SEARCH_OK);
        let mut registry = ToolRegistryV1::default();
        registry
            .register_web_tools(Arc::new(keyless_client(transport)), &web_bundles())
            .unwrap();
        ToolDispatcher::new(registry)
            .with_permit_policy(web_permit_policy(WEB_SEARCH_TOOL_ID))
            .invoke(
                WEB_SEARCH_TOOL_ID,
                serde_json::json!({"query": "rust", "max_results": 2}),
            )
            .await
            .unwrap()
    };
    let first = run().await;
    let second = run().await;
    assert_eq!(first.output["provider"], "keenable");
    assert_eq!(first.output["access"], "keyless");
    assert_eq!(
        first.output["endpoint"],
        "https://api.keenable.ai/v1/search/public"
    );
    assert_eq!(first.output["results"][0]["rank"], 1);
    assert_eq!(
        first.output["results"][0]["url"],
        "https://www.rust-lang.org/"
    );
    assert_eq!(
        first.output["result_set_id"],
        second.output["result_set_id"]
    );
    assert_eq!(
        first.output["results"][0]["source_id"],
        second.output["results"][0]["source_id"]
    );
    assert_ne!(
        first.output["results"][0]["source_id"],
        first.output["results"][1]["source_id"]
    );
    assert!(first
        .output_text()
        .contains("https://doc.rust-lang.org/book/"));
    assert!(first.permit_use_receipt.is_some());
    assert!(first.receipt.permit_grant_id.is_some());
}

#[tokio::test]
async fn permitted_fetch_returns_pages_with_digests() {
    let transport = MockTransport::answering(200, FETCH_OK);
    let mut registry = ToolRegistryV1::default();
    registry
        .register_web_tools(Arc::new(keyless_client(transport)), &web_bundles())
        .unwrap();
    let outcome = ToolDispatcher::new(registry)
        .with_permit_policy(web_permit_policy(WEB_FETCH_TOOL_ID))
        .invoke(
            WEB_FETCH_TOOL_ID,
            serde_json::json!({"urls": ["https://example.com/a", "https://example.com/b"]}),
        )
        .await
        .unwrap();
    assert_eq!(outcome.output["pages"][0]["content"], "page a text");
    assert!(outcome.output["pages"][0]["content_digest"].is_object());
    assert_eq!(outcome.output["pages"][1]["error"], "timeout");
    assert!(outcome.output_text().contains("fetch error: timeout"));
}

#[tokio::test]
async fn rate_limited_call_fails_with_retry_details_in_the_receipt() {
    let transport = MockTransport::answering(
        429,
        r#"{"code":"rate_limited","type":"rate_limit_error","fix":"add an API key","retryable":true,"retry_after_seconds":120}"#,
    );
    let mut registry = ToolRegistryV1::default();
    registry
        .register_web_tools(Arc::new(keyless_client(transport)), &web_bundles())
        .unwrap();
    let error = ToolDispatcher::new(registry)
        .with_permit_policy(web_permit_policy(WEB_SEARCH_TOOL_ID))
        .invoke(WEB_SEARCH_TOOL_ID, serde_json::json!({"query": "rust"}))
        .await
        .unwrap_err();
    let error = error.downcast_ref::<ToolInvocationError>().unwrap();
    let receipt = serde_json::to_value(error.receipt()).unwrap();
    let rendered = receipt.to_string();
    assert!(error
        .receipt()
        .reason_codes
        .contains(&"keenable-rate-limited".into()));
    assert!(rendered.contains("\"retry_after_seconds\":120"));
    assert!(rendered.contains("\"retryable\":true"));
}

#[tokio::test]
async fn api_key_never_reaches_receipts_or_outputs() {
    let ok = MockTransport::answering(200, SEARCH_OK);
    let mut registry = ToolRegistryV1::default();
    registry
        .register_web_tools(Arc::new(keyed_client(ok.clone())), &web_bundles())
        .unwrap();
    let outcome = ToolDispatcher::new(registry)
        .with_permit_policy(web_permit_policy(WEB_SEARCH_TOOL_ID))
        .invoke(WEB_SEARCH_TOOL_ID, serde_json::json!({"query": "rust"}))
        .await
        .unwrap();
    assert_eq!(ok.requests()[0].header("X-API-Key"), Some(TEST_KEY));
    let rendered = format!(
        "{}{}{:?}",
        outcome.output,
        serde_json::to_string(&outcome.receipt).unwrap(),
        outcome
    );
    assert!(!rendered.contains(TEST_KEY));
    assert_eq!(outcome.output["access"], "api-key");

    let limited = MockTransport::answering(429, r#"{"retryable":true}"#);
    let mut registry = ToolRegistryV1::default();
    registry
        .register_web_tools(Arc::new(keyed_client(limited)), &web_bundles())
        .unwrap();
    let error = ToolDispatcher::new(registry)
        .with_permit_policy(web_permit_policy(WEB_SEARCH_TOOL_ID))
        .invoke(WEB_SEARCH_TOOL_ID, serde_json::json!({"query": "rust"}))
        .await
        .unwrap_err();
    let error = error.downcast_ref::<ToolInvocationError>().unwrap();
    let rendered = format!(
        "{}{error}{error:?}",
        serde_json::to_string(error.receipt()).unwrap()
    );
    assert!(!rendered.contains(TEST_KEY));
}

#[tokio::test]
async fn unknown_input_fields_are_rejected_before_any_request() {
    let transport = MockTransport::answering(200, SEARCH_OK);
    let mut registry = ToolRegistryV1::default();
    registry
        .register_web_tools(Arc::new(keyless_client(transport.clone())), &web_bundles())
        .unwrap();
    let result = ToolDispatcher::new(registry)
        .with_permit_policy(web_permit_policy(WEB_SEARCH_TOOL_ID))
        .invoke(
            WEB_SEARCH_TOOL_ID,
            serde_json::json!({"query": "rust", "api_key": "x"}),
        )
        .await;
    assert!(result.is_err());
    assert!(transport.requests().is_empty());
}

/// A second search engine, to prove the web tools are not tied to Keenable.
#[derive(Debug, Default)]
struct FakeSearchProvider {
    queries: Mutex<Vec<WebSearchQuery>>,
}

const FAKE_PROVIDER_ID: &str = "example-search";
const FAKE_PROVIDER_ORIGIN: &str = "https://search.example.test";

#[async_trait::async_trait]
impl WebSearchProvider for FakeSearchProvider {
    fn provider_id(&self) -> &str {
        FAKE_PROVIDER_ID
    }

    fn permit_scope(&self) -> String {
        FAKE_PROVIDER_ORIGIN.into()
    }

    fn access_label(&self) -> String {
        "test-token".into()
    }

    fn endpoint(&self, operation: WebOperation) -> String {
        match operation {
            WebOperation::Search => format!("{FAKE_PROVIDER_ORIGIN}/search"),
            WebOperation::Fetch => format!("{FAKE_PROVIDER_ORIGIN}/fetch"),
        }
    }

    async fn search(&self, query: &WebSearchQuery) -> Result<WebSearchResults, WebProviderError> {
        self.queries.lock().unwrap().push(query.clone());
        if query.provider_options.is_some() {
            return Err(WebProviderError::invalid_request(
                FAKE_PROVIDER_ID,
                "no provider options are supported",
            ));
        }
        Ok(WebSearchResults {
            hits: vec![WebSearchHit {
                title: Some("Fake hit".into()),
                url: "https://fake.example.test/page".into(),
                snippet: Some(format!("about {}", query.query)),
            }],
            warnings: Vec::new(),
            request_id: Some("fake-1".into()),
        })
    }
}

fn permit_for_scope(tool_id: &str, scope: &str) -> PermitPolicyV1 {
    PermitPolicyV1::default().with_grant(PermitGrantV1::scoped(
        CanonicalToolSideEffectClass::Analysis,
        tool_id,
        scope,
        "test-operator",
    ))
}

#[tokio::test]
async fn another_provider_drops_in_behind_the_same_tools() {
    let provider = Arc::new(FakeSearchProvider::default());
    let registry =
        registry_from_enabled_bundles_with_web_provider(&web_bundles(), None, provider.clone())
            .unwrap();
    assert_eq!(registry.web_provider_id(), Some(FAKE_PROVIDER_ID));

    let exposure = registry.plan_exposure(&ToolExposurePolicyV1::research_default());
    assert_eq!(exposure.approval_requests.len(), 2);
    assert!(exposure
        .approval_requests
        .iter()
        .all(|request| request.sandbox_root == FAKE_PROVIDER_ORIGIN));

    let outcome = ToolDispatcher::new(registry.clone())
        .with_permit_policy(permit_for_scope(WEB_SEARCH_TOOL_ID, FAKE_PROVIDER_ORIGIN))
        .invoke(
            WEB_SEARCH_TOOL_ID,
            serde_json::json!({"query": "rust", "max_results": 3, "site": "example.test"}),
        )
        .await
        .unwrap();
    assert_eq!(outcome.output["provider"], FAKE_PROVIDER_ID);
    assert_eq!(outcome.output["access"], "test-token");
    assert_eq!(
        outcome.output["endpoint"],
        format!("{FAKE_PROVIDER_ORIGIN}/search")
    );
    assert_eq!(
        outcome.output["results"][0]["url"],
        "https://fake.example.test/page"
    );
    assert_eq!(outcome.output["request_id"], "fake-1");
    assert!(outcome.output_text().contains("example-search"));
    assert!(!outcome.output_text().contains("Keenable"));
    assert!(outcome.permit_use_receipt.is_some());
    let queries = provider.queries.lock().unwrap().clone();
    assert_eq!(queries.len(), 1);
    assert_eq!(queries[0].max_results, Some(3));
    assert_eq!(queries[0].site.as_deref(), Some("example.test"));

    // Fetch is optional for a provider: the default answer is a typed,
    // receipt-bearing "unsupported" failure named after the provider.
    let error = ToolDispatcher::new(registry)
        .with_permit_policy(permit_for_scope(WEB_FETCH_TOOL_ID, FAKE_PROVIDER_ORIGIN))
        .invoke(
            WEB_FETCH_TOOL_ID,
            serde_json::json!({"urls": ["https://example.com/a"]}),
        )
        .await
        .unwrap_err();
    let error = error.downcast_ref::<ToolInvocationError>().unwrap();
    assert!(error
        .receipt()
        .reason_codes
        .contains(&"example-search-operation-unsupported".into()));
}

#[tokio::test]
async fn a_keenable_permit_does_not_authorize_another_provider() {
    let provider = Arc::new(FakeSearchProvider::default());
    let registry =
        registry_from_enabled_bundles_with_web_provider(&web_bundles(), None, provider.clone())
            .unwrap();
    let keenable_permit = web_permit_policy(WEB_SEARCH_TOOL_ID);
    let exposure = registry.plan_exposure(
        &ToolExposurePolicyV1::research_default().with_permit_policy(keenable_permit.clone()),
    );
    assert!(exposure.exposed_tool_ids.is_empty());

    let error = ToolDispatcher::new(registry)
        .with_permit_policy(keenable_permit)
        .invoke(WEB_SEARCH_TOOL_ID, serde_json::json!({"query": "rust"}))
        .await
        .unwrap_err();
    let error = error.downcast_ref::<ToolInvocationError>().unwrap();
    assert!(error
        .receipt()
        .reason_codes
        .contains(&"permit-required:analysis".into()));
    assert_eq!(
        error
            .approval_request()
            .map(|request| request.scope.clone()),
        Some(format!(
            "tool={WEB_SEARCH_TOOL_ID};sandbox={FAKE_PROVIDER_ORIGIN}"
        ))
    );
    assert!(provider.queries.lock().unwrap().is_empty());
}

#[tokio::test]
async fn keenable_provider_options_are_typed_and_unknown_ones_rejected() {
    let transport = MockTransport::answering(200, SEARCH_OK);
    let mut registry = ToolRegistryV1::default();
    registry
        .register_web_tools(Arc::new(keyless_client(transport.clone())), &web_bundles())
        .unwrap();
    let dispatcher =
        ToolDispatcher::new(registry).with_permit_policy(web_permit_policy(WEB_SEARCH_TOOL_ID));
    dispatcher
        .invoke(
            WEB_SEARCH_TOOL_ID,
            serde_json::json!({
                "query": "rust",
                "site": "rust-lang.org",
                "provider_options": {"mode": "realtime", "disable_cards": true}
            }),
        )
        .await
        .unwrap();
    assert_eq!(
        transport.requests()[0].body,
        serde_json::json!({
            "query": "rust",
            "mode": "realtime",
            "site": "rust-lang.org",
            "disable_cards": true
        })
    );

    let error = dispatcher
        .invoke(
            WEB_SEARCH_TOOL_ID,
            serde_json::json!({"query": "rust", "provider_options": {"api_key": "x"}}),
        )
        .await
        .unwrap_err();
    let error = error.downcast_ref::<ToolInvocationError>().unwrap();
    assert!(error
        .receipt()
        .reason_codes
        .contains(&"keenable-invalid-request".into()));
    assert_eq!(transport.requests().len(), 1);

    // Keenable-only fields are not top-level tool input any more.
    assert!(dispatcher
        .invoke(
            WEB_SEARCH_TOOL_ID,
            serde_json::json!({"query": "rust", "mode": "pro"}),
        )
        .await
        .is_err());
    assert_eq!(transport.requests().len(), 1);
}

#[test]
fn provider_selection_defaults_to_keenable_and_rejects_unknown_ids() {
    assert_eq!(DEFAULT_WEB_PROVIDER_ID, "keenable");
    assert_eq!(KEENABLE_PROVIDER_ID, DEFAULT_WEB_PROVIDER_ID);
    assert!(WEB_PROVIDER_IDS.contains(&DEFAULT_WEB_PROVIDER_ID));
    assert_eq!(
        resolve_web_provider_id_from(None, None).unwrap(),
        "keenable"
    );
    assert_eq!(
        resolve_web_provider_id_from(None, Some("  ")).unwrap(),
        "keenable"
    );
    assert_eq!(
        resolve_web_provider_id_from(None, Some("keenable")).unwrap(),
        "keenable"
    );
    assert_eq!(
        resolve_web_provider_id_from(Some("keenable"), Some("other")).unwrap(),
        "keenable",
        "config wins over the environment"
    );
    for (configured, env) in [
        (Some("bing"), None),
        (None, Some("bing")),
        (Some(""), None),
        (Some("Keenable"), None),
    ] {
        let error = resolve_web_provider_id_from(configured, env).unwrap_err();
        assert!(matches!(error, WebProviderSelectionError::Unknown { .. }));
        assert_eq!(error.reason_code(), "web-provider-unknown");
        assert!(error.to_string().contains("known providers: keenable"));
    }
    assert!(matches!(
        web_provider_from_id("bing"),
        Err(WebProviderSelectionError::Unknown { .. })
    ));
    let keenable = web_provider_from_id("keenable").unwrap();
    assert_eq!(keenable.provider_id(), "keenable");
    assert_eq!(keenable.permit_scope(), KEENABLE_DEFAULT_BASE_URL);
}

#[test]
fn registry_uses_keenable_by_default_and_degrades_on_unknown_provider() {
    let keenable =
        registry_from_enabled_bundles_with_web_provider_id(&web_bundles(), None, Some("keenable"));
    assert_eq!(keenable.web_provider_id(), Some("keenable"));
    assert!(keenable.can_execute(WEB_SEARCH_TOOL_ID));
    assert!(keenable.construction_degradation_reasons.is_empty());
    if std::env::var(WEB_PROVIDER_ENV).is_err() {
        let default = registry_from_enabled_bundles(&web_bundles(), None);
        assert_eq!(default.web_provider_id(), Some("keenable"));
    }

    let unknown =
        registry_from_enabled_bundles_with_web_provider_id(&web_bundles(), None, Some("bing"));
    assert!(unknown.contains_tool_id(WEB_SEARCH_TOOL_ID));
    assert!(!unknown.can_execute(WEB_SEARCH_TOOL_ID));
    assert!(!unknown.can_execute(WEB_FETCH_TOOL_ID));
    assert_eq!(unknown.web_provider_id(), None);
    assert!(unknown
        .construction_degradation_reasons
        .iter()
        .any(|reason| reason.starts_with("web-provider-unknown")));
}

#[derive(Debug)]
struct BadProvider {
    id: &'static str,
    scope: &'static str,
}

#[async_trait::async_trait]
impl WebSearchProvider for BadProvider {
    fn provider_id(&self) -> &str {
        self.id
    }

    fn permit_scope(&self) -> String {
        self.scope.into()
    }

    fn access_label(&self) -> String {
        "none".into()
    }

    fn endpoint(&self, _operation: WebOperation) -> String {
        self.scope.into()
    }

    async fn search(&self, _query: &WebSearchQuery) -> Result<WebSearchResults, WebProviderError> {
        Ok(WebSearchResults::default())
    }
}

#[test]
fn providers_need_a_slug_id_and_a_bare_origin_scope() {
    for (id, scope) in [
        ("", "https://ok.example"),
        ("Upper", "https://ok.example"),
        ("has space", "https://ok.example"),
        ("-lead", "https://ok.example"),
        ("ok", "*"),
        ("ok", ""),
        ("ok", "https://"),
        ("ok", "ftp://ok.example"),
        ("ok", "https://ok.example/path"),
        ("ok", "https://user@ok.example"),
    ] {
        let mut registry = ToolRegistryV1::default();
        let result =
            registry.register_web_tools(Arc::new(BadProvider { id, scope }), &web_bundles());
        assert!(
            matches!(result, Err(WebProviderSelectionError::Invalid { .. })),
            "{id:?} {scope:?}"
        );
        assert!(!registry.contains_tool_id(WEB_SEARCH_TOOL_ID));
    }
    let mut registry = ToolRegistryV1::default();
    registry
        .register_web_tools(
            Arc::new(BadProvider {
                id: "local-searx-2",
                scope: "http://127.0.0.1:8888",
            }),
            &web_bundles(),
        )
        .unwrap();
    assert!(registry.can_execute(WEB_SEARCH_TOOL_ID));
}
