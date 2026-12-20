//! Config loading, validation, redaction, and atomic apply planning.

use aidens_contracts::{MemoryModeV1, ReportLevelV1};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};
use thiserror::Error;

pub const REDACTION_MASK: &str = "********";

/// Tool bundles that send data off the machine (Keenable web search and
/// fetch). Kept equal to `aidens_tool_kit::WEB_TOOL_BUNDLES` by a CLI test.
pub const NETWORK_TOOL_BUNDLES: &[&str] = &["web-search", "web-fetch"];

/// Network policy for configs that enable [`NETWORK_TOOL_BUNDLES`]: network
/// tools are registered, and each call still needs a scoped permit.
pub const PERMIT_GATED_NETWORK_POLICY: &str = "permit-gated";

/// The only profile allowed to enable network tools.
pub const NETWORK_TOOL_PROFILE_ID: &str = "research-workbench";

/// Web search provider used when `tools.web_provider` is not set (and the
/// `AIDENS_WEB_PROVIDER` environment variable does not name another).
pub const DEFAULT_WEB_PROVIDER_ID: &str = "keenable";

/// Web search providers `tools.web_provider` may name. Kept equal to
/// `aidens_tool_kit::WEB_PROVIDER_IDS` by a CLI test.
pub const WEB_PROVIDER_IDS: &[&str] = &[DEFAULT_WEB_PROVIDER_ID];

/// True when the config enables a network tool bundle.
pub fn enables_network_tool_bundles(tools: &ToolsConfigV1) -> bool {
    tools
        .enabled_bundles
        .iter()
        .any(|bundle| NETWORK_TOOL_BUNDLES.contains(&bundle.as_str()))
}

fn is_network_tool_profile(profile_id: Option<&str>) -> bool {
    matches!(
        profile_id
            .map(|id| id.trim().to_ascii_lowercase())
            .as_deref(),
        Some("research-workbench" | "research")
    )
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AiDENsConfigV1 {
    pub app_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub profile_id: Option<String>,
    pub provider: ProviderConfigV1,
    #[serde(default)]
    pub tools: ToolsConfigV1,
    #[serde(default)]
    pub security: SecurityConfigV1,
    #[serde(default)]
    pub receipts: EventLogConfigV1,
    #[serde(default, skip_serializing_if = "MemoryConfigV1::is_empty")]
    pub memory: MemoryConfigV1,
    #[serde(default, skip_serializing_if = "BudgetConfigV1::is_empty")]
    pub budget: BudgetConfigV1,
    pub memory_mode: MemoryModeV1,
    pub receipt_level: ReportLevelV1,
}

/// Largest turn deadline a config may ask for. A turn is one prompt through
/// to its answer, including every provider call and tool round trip.
pub const MAX_TURN_DEADLINE_SECONDS: u64 = 3_600;

/// Per-turn limits. Every field is optional; an absent field keeps the
/// runner default. Values are bounded so a config cannot remove the limit.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct BudgetConfigV1 {
    /// Wall-clock limit for one turn, in seconds (1..=3600). Local models
    /// that reason before answering usually need more than the 30 s default.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub turn_deadline_seconds: Option<u64>,
}

impl BudgetConfigV1 {
    pub fn is_empty(&self) -> bool {
        self.turn_deadline_seconds.is_none()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProviderConfigV1 {
    pub kind: String,
    pub model: Option<String>,
    pub api_key: Option<String>,
    pub base_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mock_response: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct ToolsConfigV1 {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sandbox_root: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub enabled_bundles: Vec<String>,
    /// Provider behind `web-search` and `web-fetch` (default `keenable`).
    /// Switching provider changes the permit scope, so a new permit is needed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub web_provider: Option<String>,
}

impl ToolsConfigV1 {
    /// The configured web provider id, or the default (`keenable`). The
    /// runtime may still take `AIDENS_WEB_PROVIDER` when this is unset.
    pub fn web_provider_id(&self) -> &str {
        self.web_provider
            .as_deref()
            .unwrap_or(DEFAULT_WEB_PROVIDER_ID)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct EventLogConfigV1 {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub store_root: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct MemoryConfigV1 {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub store_root: Option<String>,
}

impl MemoryConfigV1 {
    pub fn is_empty(&self) -> bool {
        self.store_root.is_none()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SecurityConfigV1 {
    pub approval_mode: String,
    pub network_policy: String,
    pub write_policy: String,
}

impl Default for SecurityConfigV1 {
    fn default() -> Self {
        Self {
            approval_mode: "require-side-effects".into(),
            network_policy: "disabled".into(),
            write_policy: "approval-required".into(),
        }
    }
}

#[derive(Debug, Error)]
pub enum ConfigError {
    #[error("failed to read config at {path}: {source}")]
    Read {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("failed to parse config at {path}: {reason}")]
    ParseToml { path: PathBuf, reason: String },
    #[error("failed to render config as toml: {0}")]
    RenderToml(String),
    #[error("app_id must not be empty")]
    EmptyAppId,
    #[error("provider kind must not be empty")]
    EmptyProviderKind,
    #[error("dangerous or unsupported config field at {path}: {reason}")]
    DangerousField { path: String, reason: String },
    #[error("provider secret is not allowed for provider kind {kind}")]
    ProviderSecretNotAllowed { kind: String },
    #[error("provider endpoint is not allowed: {reason}")]
    ProviderEndpointNotAllowed { reason: String },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConfigLoadOutcomeV1 {
    pub path: PathBuf,
    pub canonical_path: PathBuf,
    pub source_fingerprint: String,
    pub reason_codes: Vec<String>,
    pub config: AiDENsConfigV1,
}

impl AiDENsConfigV1 {
    pub fn safe_default(app_id: impl Into<String>) -> Self {
        Self {
            app_id: app_id.into(),
            profile_id: Some("chat-only".into()),
            provider: ProviderConfigV1 {
                kind: "disabled".into(),
                model: None,
                api_key: None,
                base_url: None,
                mock_response: None,
            },
            tools: ToolsConfigV1::default(),
            security: SecurityConfigV1::default(),
            receipts: EventLogConfigV1::default(),
            memory: MemoryConfigV1::default(),
            budget: BudgetConfigV1::default(),
            memory_mode: MemoryModeV1::Disabled,
            receipt_level: ReportLevelV1::Standard,
        }
    }

    pub fn validate(&self) -> Result<(), ConfigError> {
        if self.app_id.trim().is_empty() {
            return Err(ConfigError::EmptyAppId);
        }
        if self.provider.kind.trim().is_empty() {
            return Err(ConfigError::EmptyProviderKind);
        }
        let provider_kind = self.provider.kind.trim().to_ascii_lowercase();
        if self.provider.api_key.is_some()
            && matches!(
                provider_kind.as_str(),
                "disabled" | "mock" | "local" | "ollama"
            )
        {
            return Err(ConfigError::ProviderSecretNotAllowed {
                kind: self.provider.kind.clone(),
            });
        }
        if let Some(base_url) = self.provider.base_url.as_deref() {
            validate_provider_base_url(base_url)?;
        }
        validate_security_defaults(self)?;
        if let Some(seconds) = self.budget.turn_deadline_seconds {
            if seconds == 0 || seconds > MAX_TURN_DEADLINE_SECONDS {
                return Err(ConfigError::DangerousField {
                    path: "budget.turn_deadline_seconds".into(),
                    reason: format!(
                        "turn deadline must be between 1 and {MAX_TURN_DEADLINE_SECONDS} seconds"
                    ),
                });
            }
        }
        Ok(())
    }

    pub fn redacted(&self) -> Self {
        let mut copy = self.clone();
        if copy.provider.api_key.is_some() {
            copy.provider.api_key = Some(REDACTION_MASK.into());
        }
        if let Some(base_url) = copy.provider.base_url.as_deref() {
            copy.provider.base_url = Some(redact_url_auth(base_url));
        }
        copy
    }

    pub fn redacted_json(&self) -> Result<Value, serde_json::Error> {
        let mut value = serde_json::to_value(self)?;
        redact_sensitive_json(&mut value, None);
        Ok(value)
    }

    pub fn to_toml_string(&self) -> Result<String, ConfigError> {
        toml::to_string_pretty(self).map_err(|e| ConfigError::RenderToml(e.to_string()))
    }
}

pub fn load_config_file(path: impl AsRef<Path>) -> Result<ConfigLoadOutcomeV1, ConfigError> {
    let path = path.as_ref().to_path_buf();
    let contents = std::fs::read_to_string(&path).map_err(|source| ConfigError::Read {
        path: path.clone(),
        source,
    })?;
    let raw_toml = contents
        .parse::<toml::Value>()
        .map_err(|e| ConfigError::ParseToml {
            path: path.clone(),
            reason: e.to_string(),
        })?;
    reject_unknown_dangerous_fields(&raw_toml)?;
    let config =
        toml::from_str::<AiDENsConfigV1>(&contents).map_err(|e| ConfigError::ParseToml {
            path: path.clone(),
            reason: e.to_string(),
        })?;
    config.validate()?;
    let canonical_path = path.canonicalize().map_err(|source| ConfigError::Read {
        path: path.clone(),
        source,
    })?;
    let source_fingerprint = format!("sha256:{}", hex_sha256(contents.as_bytes()));
    Ok(ConfigLoadOutcomeV1 {
        path,
        canonical_path,
        source_fingerprint,
        reason_codes: vec![
            "config-source-canonicalized".into(),
            "config-fingerprint-sha256".into(),
        ],
        config,
    })
}

pub fn redacted_json_value(mut value: Value) -> Value {
    redact_sensitive_json(&mut value, None);
    value
}

fn redact_sensitive_json(value: &mut Value, key: Option<&str>) {
    match value {
        Value::Object(map) => {
            for (child_key, child_value) in map {
                redact_sensitive_json(child_value, Some(child_key));
            }
        }
        Value::Array(items) => {
            for item in items {
                redact_sensitive_json(item, key);
            }
        }
        Value::String(text) => {
            if key.is_some_and(is_sensitive_key) || looks_like_secret_value(text) {
                *text = REDACTION_MASK.into();
            } else {
                *text = redact_url_auth(text);
            }
        }
        Value::Null | Value::Bool(_) | Value::Number(_) => {}
    }
}

fn is_sensitive_key(key: &str) -> bool {
    let key = key
        .chars()
        .filter(|ch| ch.is_ascii_alphanumeric())
        .collect::<String>()
        .to_ascii_lowercase();
    key.contains("api_key")
        || key.contains("apikey")
        || key.contains("token")
        || key.contains("secret")
        || key.contains("password")
        || key.contains("credential")
        || key.contains("accesskey")
        || key.contains("privatekey")
        || key.contains("authorization")
        || key.contains("bearer")
        || key == "auth"
}

fn looks_like_secret_value(value: &str) -> bool {
    let lower = value.to_ascii_lowercase();
    lower.starts_with("sk-")
        || lower.starts_with("xoxb-")
        || lower.starts_with("ghp_")
        || lower.starts_with("github_pat_")
        || lower.starts_with("bearer ")
}

fn redact_url_auth(value: &str) -> String {
    let Some((scheme, rest)) = value.split_once("://") else {
        return value.to_string();
    };
    let Some((_, host_and_path)) = rest.split_once('@') else {
        return value.to_string();
    };
    format!("{scheme}://{REDACTION_MASK}@{host_and_path}")
}

fn reject_unknown_dangerous_fields(value: &toml::Value) -> Result<(), ConfigError> {
    fn walk(path: &str, value: &toml::Value) -> Result<(), ConfigError> {
        match value {
            toml::Value::Table(table) => {
                for (key, child) in table {
                    let child_path = if path.is_empty() {
                        key.clone()
                    } else {
                        format!("{path}.{key}")
                    };
                    if is_sensitive_key(key) && child_path != "provider.api_key" {
                        return Err(ConfigError::DangerousField {
                            path: child_path,
                            reason: "secret-like keys are only accepted at provider.api_key".into(),
                        });
                    }
                    walk(&child_path, child)?;
                }
            }
            toml::Value::Array(items) => {
                for (index, item) in items.iter().enumerate() {
                    walk(&format!("{path}[{index}]"), item)?;
                }
            }
            toml::Value::String(text) => {
                if looks_like_secret_value(text) && path != "provider.api_key" {
                    return Err(ConfigError::DangerousField {
                        path: path.into(),
                        reason: "secret-like values are only accepted at provider.api_key".into(),
                    });
                }
            }
            toml::Value::Integer(_)
            | toml::Value::Float(_)
            | toml::Value::Boolean(_)
            | toml::Value::Datetime(_) => {}
        }
        Ok(())
    }
    walk("", value)
}

fn validate_provider_base_url(base_url: &str) -> Result<(), ConfigError> {
    if !(base_url.starts_with("http://") || base_url.starts_with("https://")) {
        return Err(ConfigError::ProviderEndpointNotAllowed {
            reason: "only http or https endpoints are accepted".into(),
        });
    }
    if base_url
        .split_once("://")
        .and_then(|(_, rest)| rest.split_once('@'))
        .is_some()
    {
        return Err(ConfigError::ProviderEndpointNotAllowed {
            reason: "embedded endpoint credentials are not allowed".into(),
        });
    }
    Ok(())
}

fn validate_security_defaults(config: &AiDENsConfigV1) -> Result<(), ConfigError> {
    if config.security.write_policy != "approval-required" {
        return Err(ConfigError::DangerousField {
            path: "security.write_policy".into(),
            reason: "write/admin behavior requires approval-required policy".into(),
        });
    }
    let network_policy = config.security.network_policy.as_str();
    if !matches!(
        network_policy,
        "disabled" | "local-only" | PERMIT_GATED_NETWORK_POLICY
    ) {
        return Err(ConfigError::DangerousField {
            path: "security.network_policy".into(),
            reason: "network policy must be disabled or local-only in supported-local configs, or permit-gated for the research profile's web tools"
                .into(),
        });
    }
    if let Some(provider) = config.tools.web_provider.as_deref() {
        if !WEB_PROVIDER_IDS.contains(&provider) {
            return Err(ConfigError::DangerousField {
                path: "tools.web_provider".into(),
                reason: format!(
                    "unknown web provider '{provider}'; known providers: {}",
                    WEB_PROVIDER_IDS.join(", ")
                ),
            });
        }
    }
    let network_bundles = enables_network_tool_bundles(&config.tools);
    let network_profile = is_network_tool_profile(config.profile_id.as_deref());
    if (network_bundles || network_policy == PERMIT_GATED_NETWORK_POLICY) && !network_profile {
        return Err(ConfigError::DangerousField {
            path: "tools.enabled_bundles".into(),
            reason: format!(
                "web-search, web-fetch and the permit-gated network policy are only available to the {NETWORK_TOOL_PROFILE_ID} profile"
            ),
        });
    }
    if network_bundles && network_policy != PERMIT_GATED_NETWORK_POLICY {
        return Err(ConfigError::DangerousField {
            path: "security.network_policy".into(),
            reason: "web-search and web-fetch send queries and URLs to Keenable; set network_policy = \"permit-gated\" to enable them".into(),
        });
    }
    Ok(())
}

fn hex_sha256(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn redacts_api_key() {
        let cfg = AiDENsConfigV1 {
            app_id: "app".into(),
            provider: ProviderConfigV1 {
                kind: "openai".into(),
                model: None,
                api_key: Some("secret".into()),
                base_url: None,
                mock_response: None,
            },
            profile_id: None,
            tools: ToolsConfigV1::default(),
            security: SecurityConfigV1::default(),
            receipts: EventLogConfigV1::default(),
            memory: MemoryConfigV1::default(),
            budget: BudgetConfigV1::default(),
            memory_mode: MemoryModeV1::Disabled,
            receipt_level: ReportLevelV1::Full,
        };
        assert_eq!(
            cfg.redacted().provider.api_key.as_deref(),
            Some(REDACTION_MASK)
        );
    }

    #[test]
    fn redacted_json_hides_secret_values_and_url_auth() {
        let cfg = AiDENsConfigV1 {
            app_id: "app".into(),
            provider: ProviderConfigV1 {
                kind: "openai".into(),
                model: Some("model".into()),
                api_key: Some("sk-secret".into()),
                base_url: Some("https://user:pass@example.com/v1".into()),
                mock_response: None,
            },
            profile_id: None,
            tools: ToolsConfigV1::default(),
            security: SecurityConfigV1::default(),
            receipts: EventLogConfigV1::default(),
            memory: MemoryConfigV1::default(),
            budget: BudgetConfigV1::default(),
            memory_mode: MemoryModeV1::Disabled,
            receipt_level: ReportLevelV1::Full,
        };

        let rendered = serde_json::to_string(&cfg.redacted_json().unwrap()).unwrap();
        assert!(!rendered.contains("sk-secret"));
        assert!(!rendered.contains("user:pass"));
        assert!(rendered.contains(REDACTION_MASK));
    }

    #[test]
    fn redacted_json_hides_adversarial_secret_keys_and_values() {
        let value = serde_json::json!({
            "api-key": "sk-test-value",
            "nested": {
                "authorization": "Bearer abc123",
                "privateKey": "ghp_should_not_render"
            },
            "array": [
                {"credential": "xoxb-credential"}
            ],
            "safe": "not secret"
        });

        let rendered = redacted_json_value(value).to_string();

        assert!(!rendered.contains("sk-test-value"));
        assert!(!rendered.contains("Bearer abc123"));
        assert!(!rendered.contains("ghp_should_not_render"));
        assert!(!rendered.contains("xoxb-credential"));
        assert!(rendered.contains("not secret"));
        assert!(rendered.contains(REDACTION_MASK));
    }

    #[test]
    fn safe_default_is_valid_and_provider_disabled() {
        let cfg = AiDENsConfigV1::safe_default("agent");

        assert!(cfg.validate().is_ok());
        assert_eq!(cfg.provider.kind, "disabled");
        assert_eq!(cfg.memory_mode, MemoryModeV1::Disabled);
    }

    #[test]
    fn config_round_trips_through_toml_file() {
        let dir = std::env::temp_dir().join(format!("aidens-config-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("aidens.toml");
        let cfg = AiDENsConfigV1 {
            app_id: "agent".into(),
            provider: ProviderConfigV1 {
                kind: "openai".into(),
                model: Some("gpt-test".into()),
                api_key: Some("sk-secret".into()),
                base_url: Some("https://api.openai.com/v1".into()),
                mock_response: None,
            },
            profile_id: Some("coding-agent".into()),
            tools: ToolsConfigV1 {
                sandbox_root: Some(".".into()),
                enabled_bundles: vec!["safe-coding".into()],
                web_provider: None,
            },
            security: SecurityConfigV1::default(),
            receipts: EventLogConfigV1 {
                store_root: Some("target/aidens-receipts/agent".into()),
            },
            memory: MemoryConfigV1 {
                store_root: Some("target/aidens-memory/agent".into()),
            },
            budget: BudgetConfigV1::default(),
            memory_mode: MemoryModeV1::Optional,
            receipt_level: ReportLevelV1::Full,
        };
        std::fs::write(&path, cfg.to_toml_string().unwrap()).unwrap();

        let loaded = load_config_file(&path).unwrap();

        assert_eq!(loaded.config, cfg);
        assert_eq!(loaded.path, path);
        assert!(loaded.canonical_path.is_absolute());
        assert!(loaded.source_fingerprint.starts_with("sha256:"));
        assert!(loaded
            .reason_codes
            .contains(&"config-source-canonicalized".into()));
        let _ = std::fs::remove_file(&path);
        let _ = std::fs::remove_dir(&dir);
    }

    #[test]
    fn dangerous_unknown_secret_fields_are_rejected_before_deserialize_ignore() {
        let dir = std::env::temp_dir().join(format!(
            "aidens-config-dangerous-test-{}",
            std::process::id()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("aidens.toml");
        std::fs::write(
            &path,
            r#"
app_id = "agent"
memory_mode = "disabled"
receipt_level = "standard"
slack_token = "xoxb-hidden"

[provider]
kind = "mock"
mock_response = "ok"
"#,
        )
        .unwrap();

        let error = load_config_file(&path).unwrap_err();

        assert!(matches!(error, ConfigError::DangerousField { .. }));
        let _ = std::fs::remove_file(&path);
        let _ = std::fs::remove_dir(&dir);
    }

    #[test]
    fn provider_secrets_and_endpoint_credentials_are_rejected() {
        let mut cfg = AiDENsConfigV1::safe_default("agent");
        cfg.provider.kind = "mock".into();
        cfg.provider.api_key = Some("sk-secret".into());
        assert!(matches!(
            cfg.validate(),
            Err(ConfigError::ProviderSecretNotAllowed { .. })
        ));

        cfg.provider.kind = "openai".into();
        cfg.provider.api_key = Some("sk-secret".into());
        cfg.provider.base_url = Some("https://user:pass@example.com/v1".into());
        assert!(matches!(
            cfg.validate(),
            Err(ConfigError::ProviderEndpointNotAllowed { .. })
        ));
    }

    #[test]
    fn unsafe_write_or_network_defaults_are_rejected() {
        let mut cfg = AiDENsConfigV1::safe_default("agent");
        cfg.security.write_policy = "allow".into();
        assert!(matches!(
            cfg.validate(),
            Err(ConfigError::DangerousField { .. })
        ));

        cfg.security.write_policy = "approval-required".into();
        cfg.security.network_policy = "internet".into();
        assert!(matches!(
            cfg.validate(),
            Err(ConfigError::DangerousField { .. })
        ));
    }

    #[test]
    fn network_tools_need_the_research_profile_and_permit_gated_policy() {
        let mut cfg = AiDENsConfigV1::safe_default("agent");
        cfg.tools.enabled_bundles = vec!["repo-read".into(), "web-search".into()];
        cfg.profile_id = Some("research-workbench".into());
        assert!(matches!(
            cfg.validate(),
            Err(ConfigError::DangerousField { ref path, .. }) if path == "security.network_policy"
        ));

        cfg.security.network_policy = PERMIT_GATED_NETWORK_POLICY.into();
        assert!(cfg.validate().is_ok());

        for other in [
            "coding-agent",
            "memory-agent",
            "autonomous-daemon",
            "desktop-assistant",
        ] {
            cfg.profile_id = Some(other.into());
            assert!(matches!(
                cfg.validate(),
                Err(ConfigError::DangerousField { ref path, .. }) if path == "tools.enabled_bundles"
            ));
        }
        cfg.profile_id = None;
        assert!(cfg.validate().is_err());

        cfg.profile_id = Some("research-workbench".into());
        assert_eq!(cfg.tools.web_provider_id(), DEFAULT_WEB_PROVIDER_ID);
        cfg.tools.web_provider = Some("keenable".into());
        assert!(cfg.validate().is_ok());
        for unknown in ["bing", "", "Keenable"] {
            cfg.tools.web_provider = Some(unknown.into());
            assert!(matches!(
                cfg.validate(),
                Err(ConfigError::DangerousField { ref path, .. }) if path == "tools.web_provider"
            ));
        }

        let mut local = AiDENsConfigV1::safe_default("agent");
        local.profile_id = Some("coding-agent".into());
        local.security.network_policy = PERMIT_GATED_NETWORK_POLICY.into();
        assert!(local.validate().is_err());
        local.security.network_policy = "disabled".into();
        assert!(local.validate().is_ok());
    }

    #[test]
    fn safe_default_plan_config_matches_reference_interpreter() {
        let cfg = AiDENsConfigV1::safe_default("agent");
        let case = aidens_contracts::ReferenceCaseV1::new(
            aidens_contracts::ReferenceDomainV1::PlanConfig,
            "safe default plan config",
            serde_json::json!({
                "memory_mode": aidens_testkit::json_string(&cfg.memory_mode),
                "receipt_level": aidens_testkit::json_string(&cfg.receipt_level),
                "memory_store_configured": cfg.memory.store_root.is_some()
            }),
            serde_json::json!({}),
        )
        .with_memory_mode(cfg.memory_mode.clone())
        .with_receipt_level(cfg.receipt_level.clone());
        let durable_receipts_required = cfg.receipt_level != ReportLevelV1::Minimal;
        let memory_blocked =
            cfg.memory_mode == MemoryModeV1::Required && cfg.memory.store_root.is_none();
        let actual = serde_json::json!({
            "memory_mode": aidens_testkit::json_string(&cfg.memory_mode),
            "receipt_level": aidens_testkit::json_string(&cfg.receipt_level),
            "memory_store_configured": cfg.memory.store_root.is_some(),
            "durable_receipts_required": durable_receipts_required,
            "memory_blocked": memory_blocked,
            "reason_codes": [
                format!("memory-mode-{}", cfg.memory_mode),
                format!("receipt-level-{}", cfg.receipt_level)
            ]
        });
        let report = aidens_testkit::compare_case_to_actual(
            &case,
            "aidens-config::AiDENsConfigV1::safe_default",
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

    #[test]
    fn budget_turn_deadline_is_optional_and_round_trips() {
        let mut cfg = AiDENsConfigV1::safe_default("budget-app");
        assert!(cfg.budget.is_empty());
        assert!(!cfg.to_toml_string().unwrap().contains("[budget]"));
        cfg.budget.turn_deadline_seconds = Some(180);
        cfg.validate().unwrap();
        let text = cfg.to_toml_string().unwrap();
        assert!(text.contains("turn_deadline_seconds = 180"), "{text}");
        let parsed: AiDENsConfigV1 = toml::from_str(&text).unwrap();
        assert_eq!(parsed.budget.turn_deadline_seconds, Some(180));
    }

    #[test]
    fn budget_turn_deadline_outside_bounds_is_refused() {
        for bad in [0, MAX_TURN_DEADLINE_SECONDS + 1] {
            let mut cfg = AiDENsConfigV1::safe_default("budget-app");
            cfg.budget.turn_deadline_seconds = Some(bad);
            let err = cfg.validate().unwrap_err();
            assert!(
                matches!(&err, ConfigError::DangerousField { path, .. } if path == "budget.turn_deadline_seconds"),
                "{bad}: {err:?}"
            );
        }
        let mut cfg = AiDENsConfigV1::safe_default("budget-app");
        cfg.budget.turn_deadline_seconds = Some(MAX_TURN_DEADLINE_SECONDS);
        cfg.validate().unwrap();
    }
}
