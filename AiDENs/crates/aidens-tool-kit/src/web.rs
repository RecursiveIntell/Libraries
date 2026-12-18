//! Keenable-backed web search and page fetch.
//!
//! These are network tools: every call sends the query or the URLs to
//! Keenable (`api.keenable.ai`), so they carry the `analysis` risk class and
//! need an explicit permit scoped to the Keenable endpoint before they run.
//! Only the research-workbench profile turns them on.
//!
//! Without an API key the client uses Keenable's keyless public endpoints,
//! which are free with an hourly cap per IP address. A free key (read from
//! `KEENABLE_API_KEY`) raises that to 100,000 requests a month. The key is
//! only ever placed in the `X-API-Key` request header: it is redacted from
//! `Debug` output and never written to tool output or receipts.
//!
//! HTTP goes through [`KeenableTransport`], so tests run against a mock and
//! the real client uses reqwest.

use super::*;
use aidens_contracts::RecordIdMaterial;
use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use std::sync::Arc;

/// Keenable's API origin. It is also the permit scope for the web tools.
pub const KEENABLE_DEFAULT_BASE_URL: &str = "https://api.keenable.ai";
/// Environment variable read for an optional Keenable API key.
pub const KEENABLE_API_KEY_ENV: &str = "KEENABLE_API_KEY";
/// Client title sent on every request; the keyless tier rejects requests without it.
pub const KEENABLE_CLIENT_TITLE: &str = "AiDENs";
pub const WEB_SEARCH_TOOL_ID: &str = "aidens:web-search:1";
pub const WEB_FETCH_TOOL_ID: &str = "aidens:web-fetch:1";
/// Tool bundles that turn the network tools on. Only the research profile enables them.
pub const WEB_TOOL_BUNDLES: &[&str] = &["web-search", "web-fetch"];

const HEADER_TITLE: &str = "X-Keenable-Title";
const HEADER_API_KEY: &str = "X-API-Key";
const HEADER_SESSION: &str = "X-Keenable-Session-Id";
const KEENABLE_REQUEST_TIMEOUT: Duration = Duration::from_secs(30);
const MAX_SEARCH_RESULTS: u8 = 50;
const MAX_FETCH_URLS: usize = 10;
const MODEL_TEXT_PAGE_LIMIT_CHARS: usize = 20_000;

/// True when the bundle list turns on any Keenable web tool.
pub fn web_tool_bundles_enabled(enabled_bundles: &[String]) -> bool {
    enabled_bundles
        .iter()
        .any(|bundle| WEB_TOOL_BUNDLES.contains(&bundle.as_str()))
}

/// A Keenable API key. It is never printed, serialized or recorded.
#[derive(Clone, PartialEq, Eq)]
pub struct KeenableApiKey(String);

impl KeenableApiKey {
    /// Returns `None` for a blank key.
    pub fn new(key: impl Into<String>) -> Option<Self> {
        let key = key.into();
        let trimmed = key.trim();
        if trimmed.is_empty() {
            None
        } else {
            Some(Self(trimmed.to_string()))
        }
    }

    fn expose(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for KeenableApiKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("KeenableApiKey(<redacted>)")
    }
}

/// Where and how to reach Keenable.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KeenableConfig {
    base_url: String,
    api_key: Option<KeenableApiKey>,
    session_id: Option<String>,
}

impl Default for KeenableConfig {
    fn default() -> Self {
        Self::keyless()
    }
}

impl KeenableConfig {
    /// Keyless access through the public endpoints.
    pub fn keyless() -> Self {
        Self {
            base_url: KEENABLE_DEFAULT_BASE_URL.into(),
            api_key: None,
            session_id: None,
        }
    }

    /// Keyless unless `KEENABLE_API_KEY` holds a non-blank key.
    pub fn from_env() -> Self {
        let api_key = std::env::var(KEENABLE_API_KEY_ENV)
            .ok()
            .and_then(KeenableApiKey::new);
        Self {
            api_key,
            ..Self::keyless()
        }
    }

    pub fn with_api_key(mut self, api_key: KeenableApiKey) -> Self {
        self.api_key = Some(api_key);
        self
    }

    pub fn with_session_id(mut self, session_id: impl Into<String>) -> Self {
        let session_id = session_id.into();
        self.session_id = (!session_id.trim().is_empty()).then_some(session_id);
        self
    }

    /// Override the origin (for example a mock in tests). Trailing slashes are dropped.
    pub fn with_base_url(mut self, base_url: impl Into<String>) -> Self {
        self.base_url = base_url.into().trim_end_matches('/').to_string();
        self
    }

    pub fn base_url(&self) -> &str {
        &self.base_url
    }

    pub fn is_keyed(&self) -> bool {
        self.api_key.is_some()
    }

    /// `api-key` or `keyless`; safe to record.
    pub fn access_label(&self) -> &'static str {
        if self.is_keyed() {
            "api-key"
        } else {
            "keyless"
        }
    }

    pub fn search_path(&self) -> &'static str {
        if self.is_keyed() {
            "/v1/search"
        } else {
            "/v1/search/public"
        }
    }

    pub fn fetch_path(&self) -> &'static str {
        if self.is_keyed() {
            "/v1/fetch"
        } else {
            "/v1/fetch/public"
        }
    }

    pub(crate) fn headers(&self) -> Vec<(String, String)> {
        let mut headers = vec![(HEADER_TITLE.to_string(), KEENABLE_CLIENT_TITLE.to_string())];
        if let Some(api_key) = &self.api_key {
            headers.push((HEADER_API_KEY.to_string(), api_key.expose().to_string()));
        }
        if let Some(session_id) = &self.session_id {
            headers.push((HEADER_SESSION.to_string(), session_id.clone()));
        }
        headers
    }
}

/// One JSON POST to Keenable. `Debug` redacts the API key header.
#[derive(Clone, PartialEq)]
pub struct KeenableHttpRequest {
    pub url: String,
    pub headers: Vec<(String, String)>,
    pub body: Value,
}

impl KeenableHttpRequest {
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(header, _)| header.eq_ignore_ascii_case(name))
            .map(|(_, value)| value.as_str())
    }
}

impl fmt::Debug for KeenableHttpRequest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let headers = self
            .headers
            .iter()
            .map(|(name, value)| {
                if name.eq_ignore_ascii_case(HEADER_API_KEY) {
                    (name.as_str(), "<redacted>")
                } else {
                    (name.as_str(), value.as_str())
                }
            })
            .collect::<Vec<_>>();
        f.debug_struct("KeenableHttpRequest")
            .field("url", &self.url)
            .field("headers", &headers)
            .field("body", &self.body)
            .finish()
    }
}

/// Raw HTTP answer from Keenable.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KeenableHttpResponse {
    pub status: u16,
    /// The `Retry-After` header, if any.
    pub retry_after: Option<String>,
    pub body: String,
}

/// Sends one request. The real transport uses reqwest; tests use a mock.
#[async_trait]
pub trait KeenableTransport: Send + Sync {
    async fn post_json(
        &self,
        request: &KeenableHttpRequest,
    ) -> Result<KeenableHttpResponse, KeenableError>;
}

/// HTTPS transport over reqwest (rustls).
#[derive(Debug, Clone)]
pub struct ReqwestKeenableTransport {
    client: reqwest::Client,
}

impl ReqwestKeenableTransport {
    pub fn new() -> Result<Self, KeenableError> {
        let client = reqwest::Client::builder()
            .timeout(KEENABLE_REQUEST_TIMEOUT)
            .build()
            .map_err(|error| KeenableError::Transport {
                message: format!("could not build HTTP client: {error}"),
                retryable: false,
            })?;
        Ok(Self { client })
    }
}

#[async_trait]
impl KeenableTransport for ReqwestKeenableTransport {
    async fn post_json(
        &self,
        request: &KeenableHttpRequest,
    ) -> Result<KeenableHttpResponse, KeenableError> {
        let mut builder = self.client.post(&request.url).json(&request.body);
        for (name, value) in &request.headers {
            builder = builder.header(name.as_str(), value.as_str());
        }
        let response = builder.send().await.map_err(|error| {
            let retryable = error.is_timeout() || error.is_connect();
            KeenableError::Transport {
                message: error.without_url().to_string(),
                retryable,
            }
        })?;
        let status = response.status().as_u16();
        let retry_after = response
            .headers()
            .get(reqwest::header::RETRY_AFTER)
            .and_then(|value| value.to_str().ok())
            .map(str::to_string);
        let body = response
            .text()
            .await
            .map_err(|error| KeenableError::Transport {
                message: format!("could not read response body: {}", error.without_url()),
                retryable: true,
            })?;
        Ok(KeenableHttpResponse {
            status,
            retry_after,
            body,
        })
    }
}

/// Keenable's error fields, kept as typed values.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct KeenableApiError {
    pub status: u16,
    pub code: Option<String>,
    #[serde(rename = "type")]
    pub error_type: Option<String>,
    pub message: Option<String>,
    pub fix: Option<String>,
    pub retryable: bool,
    pub retry_after_seconds: Option<u64>,
}

impl fmt::Display for KeenableApiError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "status {}", self.status)?;
        if let Some(code) = &self.code {
            write!(f, ", code {code}")?;
        }
        if let Some(message) = &self.message {
            write!(f, ": {message}")?;
        }
        if let Some(fix) = &self.fix {
            write!(f, " (fix: {fix})")?;
        }
        if let Some(seconds) = self.retry_after_seconds {
            write!(f, "; retry after {seconds}s")?;
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum KeenableError {
    #[error("keenable request is invalid: {0}")]
    InvalidRequest(String),
    #[error("keenable transport failed: {message}")]
    Transport { message: String, retryable: bool },
    #[error("keenable rate limit reached: {0}")]
    RateLimited(KeenableApiError),
    #[error("keenable API error: {0}")]
    Api(KeenableApiError),
    #[error("keenable response could not be decoded: {0}")]
    Decode(String),
}

impl KeenableError {
    pub fn retryable(&self) -> bool {
        match self {
            Self::InvalidRequest(_) | Self::Decode(_) => false,
            Self::Transport { retryable, .. } => *retryable,
            Self::RateLimited(error) | Self::Api(error) => error.retryable,
        }
    }

    pub fn retry_after_seconds(&self) -> Option<u64> {
        match self {
            Self::RateLimited(error) | Self::Api(error) => error.retry_after_seconds,
            _ => None,
        }
    }

    pub fn reason_code(&self) -> &'static str {
        match self {
            Self::InvalidRequest(_) => "keenable-invalid-request",
            Self::Transport { .. } => "keenable-transport-failed",
            Self::RateLimited(_) => "keenable-rate-limited",
            Self::Api(_) => "keenable-api-error",
            Self::Decode(_) => "keenable-response-undecodable",
        }
    }

    fn kind(&self) -> &'static str {
        match self {
            Self::InvalidRequest(_) => "invalid-request",
            Self::Transport { .. } => "transport",
            Self::RateLimited(_) => "rate-limited",
            Self::Api(_) => "api",
            Self::Decode(_) => "decode",
        }
    }

    fn api_error(&self) -> Option<&KeenableApiError> {
        match self {
            Self::RateLimited(error) | Self::Api(error) => Some(error),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum KeenableSearchMode {
    Pro,
    Realtime,
}

/// Search request. Fields left as `None` are not sent.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct KeenableSearchRequest {
    pub query: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mode: Option<KeenableSearchMode>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub site: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exclude_domains: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub published_after: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub published_before: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub acquired_after: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub acquired_before: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub snippet_max_length: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_results: Option<u8>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub query_time: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub objective: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub disable_cards: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub moderation: Option<bool>,
}

impl KeenableSearchRequest {
    pub fn new(query: impl Into<String>) -> Self {
        Self {
            query: query.into(),
            ..Self::default()
        }
    }

    pub fn validate(&self) -> Result<(), KeenableError> {
        if self.query.trim().is_empty() {
            return Err(KeenableError::InvalidRequest(
                "query must not be empty".into(),
            ));
        }
        if let Some(max_results) = self.max_results {
            if !(1..=MAX_SEARCH_RESULTS).contains(&max_results) {
                return Err(KeenableError::InvalidRequest(format!(
                    "max_results must be between 1 and {MAX_SEARCH_RESULTS}"
                )));
            }
        }
        Ok(())
    }

    fn body(&self) -> Result<Value, KeenableError> {
        serde_json::to_value(self).map_err(|error| {
            KeenableError::InvalidRequest(format!("search request did not serialize: {error}"))
        })
    }
}

/// Fetch request for one or more pages.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct KeenableFetchRequest {
    pub urls: Vec<String>,
}

impl KeenableFetchRequest {
    pub fn new(urls: impl IntoIterator<Item = impl Into<String>>) -> Self {
        Self {
            urls: urls.into_iter().map(Into::into).collect(),
        }
    }

    pub fn validate(&self) -> Result<(), KeenableError> {
        if self.urls.is_empty() || self.urls.len() > MAX_FETCH_URLS {
            return Err(KeenableError::InvalidRequest(format!(
                "urls must list between 1 and {MAX_FETCH_URLS} addresses"
            )));
        }
        if let Some(url) = self
            .urls
            .iter()
            .find(|url| !(url.starts_with("https://") || url.starts_with("http://")))
        {
            return Err(KeenableError::InvalidRequest(format!(
                "only http or https addresses can be fetched: {url}"
            )));
        }
        Ok(())
    }

    /// The fetch body. Keenable's field naming for fetch lives only here.
    fn body(&self) -> Value {
        let mut body = serde_json::Map::new();
        body.insert(
            "urls".into(),
            Value::Array(self.urls.iter().cloned().map(Value::String).collect()),
        );
        Value::Object(body)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct KeenableSearchResult {
    pub title: Option<String>,
    pub url: String,
    pub snippet: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct KeenableSearchResponse {
    pub results: Vec<KeenableSearchResult>,
    pub warnings: Vec<String>,
    pub request_id: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct KeenableFetchedPage {
    pub url: String,
    pub title: Option<String>,
    pub content: Option<String>,
    pub error: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct KeenableFetchResponse {
    pub results: Vec<KeenableFetchedPage>,
}

#[derive(Debug, Deserialize)]
struct SearchResponseWire {
    results: Vec<SearchResultWire>,
    #[serde(default)]
    warnings: Option<Vec<WarningWire>>,
    #[serde(default)]
    request_id: Option<String>,
}

#[derive(Debug, Deserialize)]
struct SearchResultWire {
    #[serde(default)]
    title: Option<String>,
    url: String,
    #[serde(default)]
    snippet: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(untagged)]
enum WarningWire {
    Text(String),
    Structured(Value),
}

impl WarningWire {
    fn into_text(self) -> String {
        match self {
            Self::Text(text) => text,
            Self::Structured(value) => value.to_string(),
        }
    }
}

#[derive(Debug, Deserialize)]
struct FetchResponseWire {
    results: Vec<FetchedPageWire>,
}

#[derive(Debug, Deserialize)]
struct FetchedPageWire {
    url: String,
    #[serde(default)]
    title: Option<String>,
    #[serde(default)]
    content: Option<String>,
    #[serde(default)]
    error: Option<FetchErrorWire>,
}

#[derive(Debug, Deserialize)]
#[serde(untagged)]
enum FetchErrorWire {
    Text(String),
    Structured(Value),
}

impl FetchErrorWire {
    fn into_text(self) -> String {
        match self {
            Self::Text(text) => text,
            Self::Structured(value) => value.to_string(),
        }
    }
}

#[derive(Debug, Default, Deserialize)]
struct ErrorWire {
    #[serde(default)]
    code: Option<Value>,
    #[serde(default, rename = "type")]
    error_type: Option<String>,
    #[serde(default)]
    message: Option<String>,
    #[serde(default)]
    detail: Option<Value>,
    #[serde(default)]
    fix: Option<String>,
    #[serde(default)]
    retryable: Option<bool>,
    #[serde(default)]
    retry_after_seconds: Option<u64>,
    #[serde(default)]
    error: Option<Box<ErrorWire>>,
}

fn api_error_from_response(response: &KeenableHttpResponse) -> KeenableError {
    let parsed = serde_json::from_str::<ErrorWire>(&response.body).ok();
    // Keenable puts the fields at the top level; accept an `error` wrapper too.
    let wire = match parsed {
        Some(ErrorWire {
            error: Some(inner), ..
        }) => *inner,
        Some(wire) => wire,
        None => ErrorWire::default(),
    };
    let header_retry_after = response
        .retry_after
        .as_deref()
        .and_then(|value| value.trim().parse::<u64>().ok());
    let rate_limited = response.status == 429;
    let message = wire.message.or_else(|| {
        wire.detail.map(|detail| match detail {
            Value::String(text) => text,
            other => other.to_string(),
        })
    });
    let error = KeenableApiError {
        status: response.status,
        code: wire.code.map(|code| match code {
            Value::String(text) => text,
            other => other.to_string(),
        }),
        error_type: wire.error_type,
        message,
        fix: wire.fix,
        retryable: wire
            .retryable
            .unwrap_or(rate_limited || response.status >= 500),
        retry_after_seconds: wire.retry_after_seconds.or(header_retry_after),
    };
    if rate_limited {
        KeenableError::RateLimited(error)
    } else {
        KeenableError::Api(error)
    }
}

/// Keenable client over a transport. `Debug` never shows the API key.
#[derive(Clone)]
pub struct KeenableClient {
    config: KeenableConfig,
    transport: Arc<dyn KeenableTransport>,
}

impl fmt::Debug for KeenableClient {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("KeenableClient")
            .field("base_url", &self.config.base_url)
            .field("access", &self.config.access_label())
            .field("session_id", &self.config.session_id)
            .finish_non_exhaustive()
    }
}

impl KeenableClient {
    pub fn new(config: KeenableConfig, transport: Arc<dyn KeenableTransport>) -> Self {
        Self { config, transport }
    }

    /// reqwest transport; keyless unless `KEENABLE_API_KEY` is set.
    pub fn from_env() -> Result<Self, KeenableError> {
        Ok(Self::new(
            KeenableConfig::from_env(),
            Arc::new(ReqwestKeenableTransport::new()?),
        ))
    }

    pub fn config(&self) -> &KeenableConfig {
        &self.config
    }

    /// Permits for the web tools are scoped to this origin.
    pub fn permit_scope(&self) -> String {
        self.config.base_url.clone()
    }

    pub async fn search(
        &self,
        request: &KeenableSearchRequest,
    ) -> Result<KeenableSearchResponse, KeenableError> {
        request.validate()?;
        let response = self
            .post(self.config.search_path(), request.body()?)
            .await?;
        let wire: SearchResponseWire = serde_json::from_str(&response.body)
            .map_err(|error| KeenableError::Decode(format!("search response: {error}")))?;
        Ok(KeenableSearchResponse {
            results: wire
                .results
                .into_iter()
                .map(|result| KeenableSearchResult {
                    title: result.title,
                    url: result.url,
                    snippet: result.snippet,
                })
                .collect(),
            warnings: wire
                .warnings
                .unwrap_or_default()
                .into_iter()
                .map(WarningWire::into_text)
                .collect(),
            request_id: wire.request_id,
        })
    }

    pub async fn fetch(
        &self,
        request: &KeenableFetchRequest,
    ) -> Result<KeenableFetchResponse, KeenableError> {
        request.validate()?;
        let response = self.post(self.config.fetch_path(), request.body()).await?;
        let wire: FetchResponseWire = serde_json::from_str(&response.body)
            .map_err(|error| KeenableError::Decode(format!("fetch response: {error}")))?;
        Ok(KeenableFetchResponse {
            results: wire
                .results
                .into_iter()
                .map(|page| KeenableFetchedPage {
                    url: page.url,
                    title: page.title,
                    content: page.content,
                    error: page.error.map(FetchErrorWire::into_text),
                })
                .collect(),
        })
    }

    fn endpoint(&self, path: &str) -> String {
        format!("{}{path}", self.config.base_url)
    }

    async fn post(&self, path: &str, body: Value) -> Result<KeenableHttpResponse, KeenableError> {
        let request = KeenableHttpRequest {
            url: self.endpoint(path),
            headers: self.config.headers(),
            body,
        };
        let response = self.transport.post_json(&request).await?;
        if (200..300).contains(&response.status) {
            Ok(response)
        } else {
            Err(api_error_from_response(&response))
        }
    }
}

pub fn web_search_descriptor() -> ToolDescriptorV1 {
    ToolDescriptorV1 {
        namespace: "aidens".into(),
        name: "web-search".into(),
        version: "1".into(),
        description: "Search the web through Keenable. The query leaves this machine and goes to api.keenable.ai; each call needs a permit scoped to that endpoint. Results are leads to read, not verified citations.".into(),
        risk_class: CanonicalToolSideEffectClass::Analysis,
        read_only: false,
        hidden: false,
        requires_native_tool_loop: false,
        schema: ToolSchemaV1 {
            input_schema: serde_json::json!({
                "type": "object",
                "additionalProperties": false,
                "required": ["query"],
                "properties": {
                    "query": { "type": "string", "minLength": 1 },
                    "mode": { "type": "string", "enum": ["pro", "realtime"] },
                    "site": { "type": "string" },
                    "exclude_domains": { "type": "array", "items": { "type": "string" } },
                    "published_after": { "type": "string" },
                    "published_before": { "type": "string" },
                    "acquired_after": { "type": "string" },
                    "acquired_before": { "type": "string" },
                    "snippet_max_length": { "type": "integer", "minimum": 1 },
                    "max_results": { "type": "integer", "minimum": 1, "maximum": 50 },
                    "query_time": { "type": "string" },
                    "objective": { "type": "string" },
                    "disable_cards": { "type": "boolean" },
                    "moderation": { "type": "boolean" }
                }
            }),
            output_schema: serde_json::json!({
                "type": "object",
                "required": ["tool_id", "provider", "endpoint", "access", "query", "result_set_id", "results", "content"],
                "properties": {
                    "tool_id": { "type": "string" },
                    "provider": { "type": "string" },
                    "endpoint": { "type": "string" },
                    "access": { "type": "string" },
                    "query": { "type": "string" },
                    "result_set_id": { "type": "string" },
                    "request_id": { "type": ["string", "null"] },
                    "warnings": { "type": "array", "items": { "type": "string" } },
                    "results": { "type": "array" },
                    "content": { "type": "string" }
                }
            }),
            parser_fallback_hint:
                "Call aidens:web-search:1 with JSON {\"query\":\"search terms\",\"max_results\":5}."
                    .into(),
        },
    }
}

pub fn web_fetch_descriptor() -> ToolDescriptorV1 {
    ToolDescriptorV1 {
        namespace: "aidens".into(),
        name: "web-fetch".into(),
        version: "1".into(),
        description: "Fetch web pages as text through Keenable. The URLs leave this machine and go to api.keenable.ai; each call needs a permit scoped to that endpoint.".into(),
        risk_class: CanonicalToolSideEffectClass::Analysis,
        read_only: false,
        hidden: false,
        requires_native_tool_loop: false,
        schema: ToolSchemaV1 {
            input_schema: serde_json::json!({
                "type": "object",
                "additionalProperties": false,
                "required": ["urls"],
                "properties": {
                    "urls": {
                        "type": "array",
                        "items": { "type": "string" },
                        "minItems": 1,
                        "maxItems": 10
                    }
                }
            }),
            output_schema: serde_json::json!({
                "type": "object",
                "required": ["tool_id", "provider", "endpoint", "access", "page_set_id", "pages", "content"],
                "properties": {
                    "tool_id": { "type": "string" },
                    "provider": { "type": "string" },
                    "endpoint": { "type": "string" },
                    "access": { "type": "string" },
                    "page_set_id": { "type": "string" },
                    "pages": { "type": "array" },
                    "content": { "type": "string" }
                }
            }),
            parser_fallback_hint:
                "Call aidens:web-fetch:1 with JSON {\"urls\":[\"https://example.com/page\"]}."
                    .into(),
        },
    }
}

/// Descriptors for the web tools a bundle list turns on, in bundle order.
pub fn web_tool_declarations(enabled_bundles: &[String]) -> Vec<ToolDescriptorV1> {
    let mut declarations = Vec::new();
    if enabled_bundles.iter().any(|bundle| bundle == "web-search") {
        declarations.push(web_search_descriptor());
    }
    if enabled_bundles.iter().any(|bundle| bundle == "web-fetch") {
        declarations.push(web_fetch_descriptor());
    }
    declarations
}

#[derive(Debug, Serialize)]
struct WebSearchHitV1 {
    rank: usize,
    source_id: ArtifactId,
    title: Option<String>,
    url: String,
    snippet: Option<String>,
}

#[derive(Debug, Serialize)]
struct WebSearchOutputV1 {
    tool_id: &'static str,
    provider: &'static str,
    endpoint: String,
    access: &'static str,
    query: String,
    result_set_id: ArtifactId,
    request_id: Option<String>,
    warnings: Vec<String>,
    results: Vec<WebSearchHitV1>,
    content: String,
}

#[derive(Debug, Serialize)]
struct WebFetchPageV1 {
    source_id: ArtifactId,
    url: String,
    title: Option<String>,
    content: Option<String>,
    content_digest: Option<DisplayDigestV1>,
    error: Option<String>,
}

#[derive(Debug, Serialize)]
struct WebFetchOutputV1 {
    tool_id: &'static str,
    provider: &'static str,
    endpoint: String,
    access: &'static str,
    page_set_id: ArtifactId,
    pages: Vec<WebFetchPageV1>,
    content: String,
}

#[derive(Debug, Serialize)]
struct WebFailureOutputV1<'a> {
    tool_id: &'a str,
    provider: &'static str,
    endpoint: String,
    access: &'static str,
    error_kind: &'static str,
    reason_code: &'static str,
    retryable: bool,
    retry_after_seconds: Option<u64>,
    api_error: Option<&'a KeenableApiError>,
    message: String,
}

/// Same URL, same source ID, so citations of one page line up across calls.
fn web_source_id(url: &str) -> ArtifactId {
    RecordIdMaterial::new("web-source").part(url).id()
}

fn web_failure(
    tool_id: &str,
    client: &KeenableClient,
    path: &str,
    error: KeenableError,
) -> anyhow::Error {
    let output = WebFailureOutputV1 {
        tool_id,
        provider: "keenable",
        endpoint: client.endpoint(path),
        access: client.config.access_label(),
        error_kind: error.kind(),
        reason_code: error.reason_code(),
        retryable: error.retryable(),
        retry_after_seconds: error.retry_after_seconds(),
        api_error: error.api_error(),
        message: error.to_string(),
    };
    let output = serde_json::to_value(&output).unwrap_or_else(|serialize_error| {
        Value::String(format!(
            "{error}; failure output did not serialize: {serialize_error}"
        ))
    });
    anyhow::Error::new(ReceiptBearingToolFailure {
        message: error.to_string(),
        reason_code: error.reason_code().into(),
        output,
    })
}

fn parse_tool_input<T: for<'de> Deserialize<'de>>(
    tool_id: &str,
    client: &KeenableClient,
    path: &str,
    input: &Value,
) -> anyhow::Result<T> {
    serde_json::from_value(input.clone()).map_err(|error| {
        web_failure(
            tool_id,
            client,
            path,
            KeenableError::InvalidRequest(error.to_string()),
        )
    })
}

pub(crate) async fn web_search(client: &KeenableClient, input: &Value) -> anyhow::Result<Value> {
    let path = client.config.search_path();
    let request: KeenableSearchRequest = parse_tool_input(WEB_SEARCH_TOOL_ID, client, path, input)?;
    let response = client
        .search(&request)
        .await
        .map_err(|error| web_failure(WEB_SEARCH_TOOL_ID, client, path, error))?;
    let results = response
        .results
        .into_iter()
        .enumerate()
        .map(|(index, result)| WebSearchHitV1 {
            rank: index + 1,
            source_id: web_source_id(&result.url),
            title: result.title,
            url: result.url,
            snippet: result.snippet,
        })
        .collect::<Vec<_>>();
    let result_set_id = RecordIdMaterial::new("web-search-result-set")
        .part("keenable")
        .part(path)
        .content(&request)
        .opt(response.request_id.as_deref())
        .parts(results.iter().map(|hit| hit.url.as_str()))
        .parts(
            results
                .iter()
                .map(|hit| hit.snippet.as_deref().unwrap_or_default()),
        )
        .id();
    let mut content = format!(
        "Keenable web search for \"{}\": {} result(s). Results are leads; read a page before citing it.",
        request.query,
        results.len()
    );
    for hit in &results {
        content.push_str(&format!(
            "\n{}. {}\n   {}",
            hit.rank,
            hit.title.as_deref().unwrap_or("(untitled)"),
            hit.url
        ));
        if let Some(snippet) = hit.snippet.as_deref().filter(|text| !text.is_empty()) {
            content.push_str(&format!("\n   {snippet}"));
        }
    }
    for warning in &response.warnings {
        content.push_str(&format!("\nwarning: {warning}"));
    }
    let output = WebSearchOutputV1 {
        tool_id: WEB_SEARCH_TOOL_ID,
        provider: "keenable",
        endpoint: client.endpoint(path),
        access: client.config.access_label(),
        query: request.query,
        result_set_id,
        request_id: response.request_id,
        warnings: response.warnings,
        results,
        content,
    };
    serde_json::to_value(&output).context("web-search output did not serialize")
}

pub(crate) async fn web_fetch(client: &KeenableClient, input: &Value) -> anyhow::Result<Value> {
    let path = client.config.fetch_path();
    let request: KeenableFetchRequest = parse_tool_input(WEB_FETCH_TOOL_ID, client, path, input)?;
    let response = client
        .fetch(&request)
        .await
        .map_err(|error| web_failure(WEB_FETCH_TOOL_ID, client, path, error))?;
    let pages = response
        .results
        .into_iter()
        .map(|page| WebFetchPageV1 {
            source_id: web_source_id(&page.url),
            content_digest: page.content.as_deref().map(DisplayDigestV1::for_text),
            url: page.url,
            title: page.title,
            content: page.content,
            error: page.error,
        })
        .collect::<Vec<_>>();
    let page_set_id = RecordIdMaterial::new("web-fetch-page-set")
        .part("keenable")
        .part(path)
        .parts(&request.urls)
        .parts(pages.iter().map(|page| page.url.as_str()))
        .parts(
            pages
                .iter()
                .map(|page| page.content.as_deref().unwrap_or_default()),
        )
        .parts(
            pages
                .iter()
                .map(|page| page.error.as_deref().unwrap_or_default()),
        )
        .id();
    let mut content = format!("Keenable fetched {} page(s).", pages.len());
    for page in &pages {
        content.push_str(&format!(
            "\n\n## {}\n{}",
            page.title.as_deref().unwrap_or("(untitled)"),
            page.url
        ));
        if let Some(error) = &page.error {
            content.push_str(&format!("\nfetch error: {error}"));
        }
        if let Some(text) = &page.content {
            let mut chars = text.chars();
            let shown = chars
                .by_ref()
                .take(MODEL_TEXT_PAGE_LIMIT_CHARS)
                .collect::<String>();
            content.push('\n');
            content.push_str(&shown);
            if chars.next().is_some() {
                content.push_str(&format!(
                    "\n[page text cut at {MODEL_TEXT_PAGE_LIMIT_CHARS} characters for the model; the full text is in this tool's receipt]"
                ));
            }
        }
    }
    let output = WebFetchOutputV1 {
        tool_id: WEB_FETCH_TOOL_ID,
        provider: "keenable",
        endpoint: client.endpoint(path),
        access: client.config.access_label(),
        page_set_id,
        pages,
        content,
    };
    serde_json::to_value(&output).context("web-fetch output did not serialize")
}
