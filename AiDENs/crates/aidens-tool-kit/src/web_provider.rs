//! Provider-neutral seam for the web tools.
//!
//! `aidens:web-search:1` and `aidens:web-fetch:1` talk to a
//! [`WebSearchProvider`], not to one search engine. Keenable
//! ([`KeenableClient`]) is the default and, today, the only built-in
//! provider. Another engine is added by implementing the trait and listing
//! its id in [`web_provider_from_id`]; it is selected with the
//! `tools.web_provider` key in `aidens.toml` or the `AIDENS_WEB_PROVIDER`
//! environment variable (config wins over the environment).
//!
//! The permit scope for the web tools is the selected provider's origin
//! ([`WebSearchProvider::permit_scope`]), so a permit granted for one
//! provider never authorizes another: switching provider needs a new permit.

use super::*;
use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use std::sync::Arc;

/// Provider used when neither config nor environment names one.
pub const DEFAULT_WEB_PROVIDER_ID: &str = "keenable";
/// Environment variable that selects the web provider when config does not.
pub const WEB_PROVIDER_ENV: &str = "AIDENS_WEB_PROVIDER";
/// Provider ids [`web_provider_from_id`] can build. Kept equal to
/// `aidens_config::WEB_PROVIDER_IDS` by a CLI test.
pub const WEB_PROVIDER_IDS: &[&str] = &[DEFAULT_WEB_PROVIDER_ID];

const MAX_SEARCH_RESULTS: u8 = 50;
const MAX_FETCH_URLS: usize = 10;

/// The two web operations a provider can serve.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WebOperation {
    Search,
    Fetch,
}

/// Provider-neutral search query, as the `web-search` tool accepts it.
/// Fields left as `None` are not sent.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WebSearchQuery {
    pub query: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_results: Option<u8>,
    /// Restrict results to one site or domain.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub site: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exclude_domains: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub published_after: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub published_before: Option<String>,
    /// Options only one provider understands. The provider decodes them into
    /// its own typed options and rejects names it does not know, so this map
    /// never reaches a request unchecked.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider_options: Option<serde_json::Map<String, Value>>,
}

impl WebSearchQuery {
    pub fn new(query: impl Into<String>) -> Self {
        Self {
            query: query.into(),
            ..Self::default()
        }
    }

    /// Checks every provider shares; a provider may check more.
    pub fn validate(&self) -> Result<(), String> {
        if self.query.trim().is_empty() {
            return Err("query must not be empty".into());
        }
        if let Some(max_results) = self.max_results {
            if !(1..=MAX_SEARCH_RESULTS).contains(&max_results) {
                return Err(format!(
                    "max_results must be between 1 and {MAX_SEARCH_RESULTS}"
                ));
            }
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct WebSearchHit {
    pub title: Option<String>,
    pub url: String,
    pub snippet: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct WebSearchResults {
    pub hits: Vec<WebSearchHit>,
    pub warnings: Vec<String>,
    /// The provider's own request id, when it returns one.
    pub request_id: Option<String>,
}

/// Provider-neutral fetch request for one or more pages.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WebFetchRequest {
    pub urls: Vec<String>,
}

impl WebFetchRequest {
    pub fn new(urls: impl IntoIterator<Item = impl Into<String>>) -> Self {
        Self {
            urls: urls.into_iter().map(Into::into).collect(),
        }
    }

    pub fn validate(&self) -> Result<(), String> {
        if self.urls.is_empty() || self.urls.len() > MAX_FETCH_URLS {
            return Err(format!(
                "urls must list between 1 and {MAX_FETCH_URLS} addresses"
            ));
        }
        if let Some(url) = self
            .urls
            .iter()
            .find(|url| !(url.starts_with("https://") || url.starts_with("http://")))
        {
            return Err(format!(
                "only http or https addresses can be fetched: {url}"
            ));
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct WebFetchedPage {
    pub url: String,
    pub title: Option<String>,
    pub content: Option<String>,
    pub error: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct WebFetchResults {
    pub pages: Vec<WebFetchedPage>,
    /// Digest over the original response bytes, when the provider can supply
    /// them (D-G4 capture). Non-authoritative transport evidence, not identity.
    pub fetched_bytes_digest: Option<String>,
}

/// A provider's HTTP error fields, kept as typed values.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct WebProviderApiError {
    pub status: u16,
    pub code: Option<String>,
    #[serde(rename = "type")]
    pub error_type: Option<String>,
    pub message: Option<String>,
    pub fix: Option<String>,
    pub retryable: bool,
    pub retry_after_seconds: Option<u64>,
}

impl fmt::Display for WebProviderApiError {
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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WebProviderErrorKind {
    InvalidRequest,
    /// The provider does not offer this operation (for example fetch).
    Unsupported,
    Transport,
    RateLimited,
    Api,
    Decode,
}

impl WebProviderErrorKind {
    /// Short kind recorded in failure output.
    pub fn label(self) -> &'static str {
        match self {
            Self::InvalidRequest => "invalid-request",
            Self::Unsupported => "unsupported",
            Self::Transport => "transport",
            Self::RateLimited => "rate-limited",
            Self::Api => "api",
            Self::Decode => "decode",
        }
    }

    fn reason_suffix(self) -> &'static str {
        match self {
            Self::InvalidRequest => "invalid-request",
            Self::Unsupported => "operation-unsupported",
            Self::Transport => "transport-failed",
            Self::RateLimited => "rate-limited",
            Self::Api => "api-error",
            Self::Decode => "response-undecodable",
        }
    }
}

/// A provider failure. It names the provider, so reason codes read
/// `<provider>-rate-limited` and the like, and keeps retry hints.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{message}")]
pub struct WebProviderError {
    provider_id: String,
    kind: WebProviderErrorKind,
    message: String,
    retryable: bool,
    retry_after_seconds: Option<u64>,
    api_error: Option<WebProviderApiError>,
}

impl WebProviderError {
    pub fn new(
        provider_id: impl Into<String>,
        kind: WebProviderErrorKind,
        message: impl Into<String>,
    ) -> Self {
        Self {
            provider_id: provider_id.into(),
            kind,
            message: message.into(),
            retryable: false,
            retry_after_seconds: None,
            api_error: None,
        }
    }

    pub fn invalid_request(provider_id: impl Into<String>, message: impl Into<String>) -> Self {
        let provider_id = provider_id.into();
        let message = format!("{provider_id} request is invalid: {}", message.into());
        Self::new(provider_id, WebProviderErrorKind::InvalidRequest, message)
    }

    pub fn unsupported(provider_id: impl Into<String>, operation: WebOperation) -> Self {
        let provider_id = provider_id.into();
        let operation = match operation {
            WebOperation::Search => "search",
            WebOperation::Fetch => "fetch",
        };
        let message = format!("web provider {provider_id} does not support {operation}");
        Self::new(provider_id, WebProviderErrorKind::Unsupported, message)
    }

    pub fn with_retry(mut self, retryable: bool, retry_after_seconds: Option<u64>) -> Self {
        self.retryable = retryable;
        self.retry_after_seconds = retry_after_seconds;
        self
    }

    pub fn with_api_error(mut self, api_error: WebProviderApiError) -> Self {
        self.retryable = api_error.retryable;
        self.retry_after_seconds = api_error.retry_after_seconds;
        self.api_error = Some(api_error);
        self
    }

    pub fn provider_id(&self) -> &str {
        &self.provider_id
    }

    pub fn kind(&self) -> WebProviderErrorKind {
        self.kind
    }

    pub fn message(&self) -> &str {
        &self.message
    }

    pub fn retryable(&self) -> bool {
        self.retryable
    }

    pub fn retry_after_seconds(&self) -> Option<u64> {
        self.retry_after_seconds
    }

    pub fn api_error(&self) -> Option<&WebProviderApiError> {
        self.api_error.as_ref()
    }

    /// `<provider>-<kind>`, for example `keenable-rate-limited`.
    pub fn reason_code(&self) -> String {
        format!("{}-{}", self.provider_id, self.kind.reason_suffix())
    }
}

/// A web search engine behind the web tools.
///
/// Implementations own their wire format, credentials and HTTP. They must
/// never put a secret into [`fmt::Debug`] output, the access label, results or
/// errors: everything returned here can end up in tool output and receipts.
#[async_trait]
pub trait WebSearchProvider: Send + Sync + fmt::Debug {
    /// Stable lower-case id, for example `keenable`. Recorded in tool output
    /// and used as the reason-code prefix.
    fn provider_id(&self) -> &str;

    /// The origin data goes to (`https://host[:port]`). Web tool permits are
    /// scoped to it, so a permit for one provider never covers another.
    fn permit_scope(&self) -> String;

    /// How the provider is reached, safe to record (for example `keyless`).
    fn access_label(&self) -> String;

    /// The endpoint an operation calls, safe to record.
    fn endpoint(&self, operation: WebOperation) -> String;

    async fn search(&self, query: &WebSearchQuery) -> Result<WebSearchResults, WebProviderError>;

    /// Fetch pages as text. Providers without fetch keep this default.
    async fn fetch(&self, _request: &WebFetchRequest) -> Result<WebFetchResults, WebProviderError> {
        Err(WebProviderError::unsupported(
            self.provider_id(),
            WebOperation::Fetch,
        ))
    }
}

/// A provider could not be selected or built.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum WebProviderSelectionError {
    #[error("unknown web provider '{id}'; known providers: {known}")]
    Unknown { id: String, known: String },
    #[error("web provider '{id}' could not be built: {message}")]
    Unavailable { id: String, message: String },
    #[error("web provider '{id}' is not usable: {reason}")]
    Invalid { id: String, reason: String },
}

impl WebProviderSelectionError {
    pub fn reason_code(&self) -> String {
        match self {
            Self::Unknown { .. } => "web-provider-unknown".into(),
            Self::Unavailable { id, .. } => format!("web-provider-unavailable:{id}"),
            Self::Invalid { id, .. } => format!("web-provider-invalid:{id}"),
        }
    }
}

/// The provider id to use: the configured one if given, else
/// `AIDENS_WEB_PROVIDER` if set and not blank, else `keenable`. Unknown ids
/// are an error, never a silent fallback.
pub fn resolve_web_provider_id(
    configured: Option<&str>,
) -> Result<String, WebProviderSelectionError> {
    resolve_web_provider_id_from(configured, std::env::var(WEB_PROVIDER_ENV).ok().as_deref())
}

pub(crate) fn resolve_web_provider_id_from(
    configured: Option<&str>,
    env_value: Option<&str>,
) -> Result<String, WebProviderSelectionError> {
    let chosen = match configured {
        Some(id) => id.trim().to_string(),
        None => env_value
            .map(str::trim)
            .filter(|id| !id.is_empty())
            .unwrap_or(DEFAULT_WEB_PROVIDER_ID)
            .to_string(),
    };
    if WEB_PROVIDER_IDS.contains(&chosen.as_str()) {
        Ok(chosen)
    } else {
        Err(WebProviderSelectionError::Unknown {
            id: chosen,
            known: WEB_PROVIDER_IDS.join(", "),
        })
    }
}

/// Build a built-in provider by id. This is the one place that maps ids to
/// implementations: add a new provider's arm here and its id to
/// [`WEB_PROVIDER_IDS`].
pub fn web_provider_from_id(
    id: &str,
) -> Result<Arc<dyn WebSearchProvider>, WebProviderSelectionError> {
    match id {
        DEFAULT_WEB_PROVIDER_ID => KeenableClient::from_env()
            .map(|client| Arc::new(client) as Arc<dyn WebSearchProvider>)
            .map_err(|error| WebProviderSelectionError::Unavailable {
                id: id.into(),
                message: error.to_string(),
            }),
        other => Err(WebProviderSelectionError::Unknown {
            id: other.into(),
            known: WEB_PROVIDER_IDS.join(", "),
        }),
    }
}

/// Resolve the id ([`resolve_web_provider_id`]) and build that provider.
pub fn web_provider_from_config(
    configured: Option<&str>,
) -> Result<Arc<dyn WebSearchProvider>, WebProviderSelectionError> {
    web_provider_from_id(&resolve_web_provider_id(configured)?)
}

/// Checks a provider before its tools are registered: the id must be a
/// lower-case slug (it prefixes reason codes) and the permit scope must be a
/// bare http(s) origin, so a permit names exactly where data goes.
pub fn validate_web_provider(
    provider: &dyn WebSearchProvider,
) -> Result<(), WebProviderSelectionError> {
    let id = provider.provider_id();
    let invalid = |reason: String| WebProviderSelectionError::Invalid {
        id: id.to_string(),
        reason,
    };
    let id_ok = !id.is_empty()
        && id
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
        && !id.starts_with('-')
        && !id.ends_with('-');
    if !id_ok {
        return Err(invalid(
            "provider id must be a non-empty lower-case slug (a-z, 0-9, -)".into(),
        ));
    }
    let scope = provider.permit_scope();
    let host = scope
        .strip_prefix("https://")
        .or_else(|| scope.strip_prefix("http://"))
        .unwrap_or("");
    let origin_ok = !host.is_empty()
        && !host.contains(['/', '?', '#', '@'])
        && !host.chars().any(char::is_whitespace);
    if !origin_ok {
        return Err(invalid(format!(
            "permit scope must be a bare http(s) origin, got '{scope}'"
        )));
    }
    Ok(())
}
