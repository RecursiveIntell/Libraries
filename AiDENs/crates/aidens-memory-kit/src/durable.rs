//! Durable, operator-owned memory root for the AiDENs CLI and run path.
//!
//! This module wraps the owner `semantic-memory` store through the existing
//! [`crate::CanonicalMemoryAdapter`]. It owns no storage format, no ID scheme,
//! and no permit issuance. Every failure is a typed error.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::{canonical_stack, CanonicalMemoryAdapter};

/// Which embedder backs a durable store. There is no silent fallback between
/// the two variants: the choice is explicit and recorded in receipts.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "kebab-case")]
pub enum EmbedderChoiceV1 {
    /// Production embedder: a running local Ollama with the named model.
    Ollama {
        base_url: String,
        model: String,
        dimensions: usize,
    },
    /// Deterministic hash embedder. Identity/count witnesses only; it makes
    /// NO semantic-quality claim.
    MockDeterministicNotSemantic { dimensions: usize },
}

impl EmbedderChoiceV1 {
    pub const PRODUCTION_BASE_URL: &'static str = "http://127.0.0.1:11434";
    pub const PRODUCTION_MODEL: &'static str = "nomic-embed-text";
    pub const PRODUCTION_DIMENSIONS: usize = 768;

    pub fn ollama_nomic_default() -> Self {
        Self::Ollama {
            base_url: Self::PRODUCTION_BASE_URL.into(),
            model: Self::PRODUCTION_MODEL.into(),
            dimensions: Self::PRODUCTION_DIMENSIONS,
        }
    }

    pub fn label(&self) -> &'static str {
        match self {
            Self::Ollama { .. } => "ollama",
            Self::MockDeterministicNotSemantic { .. } => "mock-deterministic-not-semantic",
        }
    }
}

/// Typed refusal/failure for durable memory operations.
#[derive(Debug, Error)]
pub enum DurableMemoryError {
    #[error("durable-memory-refused:{reason}")]
    Refused { reason: String },
    #[error("durable-memory-open-failed:{0}")]
    Open(String),
    #[error("durable-memory-operation-failed:{0}")]
    Operation(String),
}

/// Resolve the operator's canonical memory database paths from `$HOME`.
/// These must never be opened as an AiDENs durable root.
pub fn canonical_memory_refusal_paths() -> Result<Vec<PathBuf>, DurableMemoryError> {
    let home = std::env::var_os("HOME").ok_or_else(|| DurableMemoryError::Refused {
        reason: "home-unset-cannot-verify-canonical-refusal".into(),
    })?;
    let home = PathBuf::from(home);
    Ok(vec![
        home.join(".ares").join("semantic-memory.db"),
        home.join(".hermes").join("semantic-memory.db"),
    ])
}

/// Canonicalize the longest existing ancestor of `path`, then re-append the
/// remaining components. Not-yet-existing children and symlink aliases then
/// resolve to their real location before comparison.
fn resolve_for_comparison(path: &Path) -> Result<PathBuf, DurableMemoryError> {
    let absolute = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir()
            .map_err(|e| DurableMemoryError::Operation(format!("cwd:{e}")))?
            .join(path)
    };
    let mut existing = absolute.clone();
    let mut tail: Vec<std::ffi::OsString> = Vec::new();
    loop {
        match existing.canonicalize() {
            Ok(real) => {
                let mut out = real;
                for part in tail.iter().rev() {
                    out.push(part);
                }
                return Ok(out);
            }
            Err(_) => {
                let Some(name) = existing.file_name().map(|n| n.to_os_string()) else {
                    return Err(DurableMemoryError::Operation(format!(
                        "unresolvable-root:{}",
                        absolute.display()
                    )));
                };
                tail.push(name);
                if !existing.pop() {
                    return Err(DurableMemoryError::Operation(format!(
                        "unresolvable-root:{}",
                        absolute.display()
                    )));
                }
            }
        }
    }
}

/// Decide whether `root` may be opened as a durable AiDENs memory store.
///
/// Refuses (typed, no directory is created) when the root resolves to, or lies
/// inside, the operator's canonical memory paths. Symlinks and not-yet-existing
/// children are resolved before the comparison.
pub fn validate_durable_root(root: &Path) -> Result<PathBuf, DurableMemoryError> {
    let resolved = resolve_for_comparison(root)?;
    for canonical in canonical_memory_refusal_paths()? {
        let canonical_resolved = resolve_for_comparison(&canonical)?;
        if resolved == canonical_resolved || resolved.starts_with(&canonical_resolved) {
            return Err(DurableMemoryError::Refused {
                reason: format!("canonical-operator-memory-root:{}", canonical.display()),
            });
        }
    }
    Ok(root.to_path_buf())
}

/// One search hit, identified by the owner's fact id and namespace.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DurableHitV1 {
    pub fact_id: String,
    pub namespace: String,
    pub content: String,
}

/// Result of an as-of query over the owner runtime.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DurableAsOfResultV1 {
    pub valid_at: String,
    pub recorded_at_or_before: String,
    pub result_count: usize,
    pub results: Vec<String>,
    pub degraded: bool,
    pub degradation: Vec<String>,
}

/// Durable AiDENs memory handle. Wraps the owner adapter; holds no local truth.
pub struct DurableMemoryStore {
    root: PathBuf,
    embedder: EmbedderChoiceV1,
    adapter: CanonicalMemoryAdapter,
}

fn runtime_for_namespace(namespace: &str) -> canonical_stack::RuntimeConfig {
    crate::runtime_config_for_namespace(namespace)
}

impl DurableMemoryStore {
    pub fn open(root: &Path, embedder: EmbedderChoiceV1) -> Result<Self, DurableMemoryError> {
        let root = validate_durable_root(root)?;
        let base = crate::memory_config_for_root(root.clone());
        let runtime = runtime_for_namespace("aidens-durable");
        let adapter = match &embedder {
            EmbedderChoiceV1::Ollama {
                base_url,
                model,
                dimensions,
            } => {
                let mut config = base;
                config.embedding.ollama_url = base_url.clone();
                config.embedding.model = model.clone();
                config.embedding.dimensions = *dimensions;
                CanonicalMemoryAdapter::open(config, runtime)
            }
            EmbedderChoiceV1::MockDeterministicNotSemantic { dimensions } => {
                let mut config = base;
                config.embedding.dimensions = *dimensions;
                CanonicalMemoryAdapter::open_with_mock_embedder(config, runtime)
            }
        }
        .map_err(|e| DurableMemoryError::Open(e.to_string()))?;
        Ok(Self {
            root,
            embedder,
            adapter,
        })
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    pub fn embedder(&self) -> &EmbedderChoiceV1 {
        &self.embedder
    }

    /// Non-authoritative storage via the owner `add_fact` primitive.
    pub async fn add_fact(
        &self,
        namespace: &str,
        content: &str,
        source: Option<&str>,
    ) -> Result<String, DurableMemoryError> {
        self.adapter
            .store()
            .add_fact(namespace, content, source, None)
            .await
            .map_err(|e| DurableMemoryError::Operation(format!("add-fact:{e}")))
    }

    /// Namespace-scoped hybrid search over the owner store.
    pub async fn search(
        &self,
        namespace: &str,
        query: &str,
        top_k: usize,
    ) -> Result<Vec<DurableHitV1>, DurableMemoryError> {
        let results = self
            .adapter
            .store()
            .search(query, Some(top_k), Some(&[namespace]), None)
            .await
            .map_err(|e| DurableMemoryError::Operation(format!("search:{e}")))?;
        Ok(results
            .into_iter()
            .filter_map(|r| match r.source {
                semantic_memory::SearchSource::Fact { fact_id, namespace } => Some(DurableHitV1 {
                    fact_id,
                    namespace,
                    content: r.content,
                }),
                _ => None,
            })
            .collect())
    }

    /// Valid-time query through the owner runtime (`query_temporal`).
    ///
    /// The owner temporal leg reads claim/relation/episode projections; plain
    /// `add_fact` rows carry no valid-time, so they are not returned here.
    /// Callers must read `degraded`/`degradation` before presenting results.
    pub async fn as_of(
        &self,
        namespace: &str,
        query: &str,
        valid_at: &str,
        recorded_at_or_before: &str,
    ) -> Result<DurableAsOfResultV1, DurableMemoryError> {
        let scope = canonical_stack::Scope::new(namespace);
        let (results, trace) = self
            .adapter
            .query_temporal(query, Some(&scope), valid_at, recorded_at_or_before)
            .await
            .map_err(|e| DurableMemoryError::Operation(format!("as-of:{e}")))?;
        let mut degradation = Vec::new();
        if trace.is_degraded() {
            degradation.push("query-degraded".to_string());
        }
        if trace.has_temporal_downgrade() {
            degradation.push("temporal-downgrade".to_string());
        }
        Ok(DurableAsOfResultV1 {
            valid_at: valid_at.to_string(),
            recorded_at_or_before: recorded_at_or_before.to_string(),
            result_count: results.len(),
            results: results.into_iter().map(|r| r.content).collect(),
            degraded: !degradation.is_empty(),
            degradation,
        })
    }

    /// Supersede is governed; AiDENs cannot mint an owner permit, so this
    /// must always return a typed refusal.
    pub async fn supersede(
        &self,
        namespace: &str,
        old_fact_id: &str,
        content: &str,
    ) -> Result<String, DurableMemoryError> {
        let _ = (namespace, old_fact_id, content);
        Err(DurableMemoryError::Refused {
            reason: "supersede-requires-owner-operator-permit-aidens-cannot-mint".into(),
        })
    }
}
