//! Concrete workspace-confinement and effect-signature control plane implementing [`ControlPlane`].
//!
//! Enforces fail-closed path confinement inside an admitted workspace root, blocks sensitive host
//! and repository paths (`.ssh`, `/etc/shadow`, `/etc/passwd`, `.git/hooks`, `.git/config`), gates
//! write/execute/network/process actions according to a typed [`WorkspaceGuardPolicy`], and binds
//! every decision ID to a deterministic [`effect_signature::EffectSignature`] BLAKE3 hash.

use std::collections::BTreeSet;
use std::path::{Component, Path, PathBuf};

use chrono::Utc;
use effect_signature::{effect_signature_hash, EffectSignature};
use serde::{Deserialize, Serialize};

use crate::control_plane::ControlPlane;
use crate::error::{Error, Result};
use crate::receipt::{Action, ActionType, SecurityDecision, SecurityMechanism, Subject};

/// Sensitive path substrings unconditionally denied by default.
const DEFAULT_FORBIDDEN_COMPONENTS: &[&str] = &[
    "/etc/passwd",
    "/etc/shadow",
    "/etc/sudoers",
    ".ssh",
    ".gnupg",
    ".git/hooks",
    ".git/config",
];

/// Declarative policy enforced by [`WorkspacePolicyControlPlane`].
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WorkspaceGuardPolicy {
    /// Admitted workspace directory root; relative paths are resolved against this root and `..`
    /// escapes outside it are denied.
    pub workspace_root: PathBuf,
    /// Allow `ActionType::FileWrite` inside `workspace_root`.
    pub allow_writes: bool,
    /// Allow `ActionType::FileExecute` or `ActionType::ProcessSpawn` for allowlisted binaries.
    pub allow_process_exec: bool,
    /// Allowlisted binary paths or names when `allow_process_exec` is true.
    pub allowed_binaries: BTreeSet<String>,
    /// Allow `ActionType::NetworkConnect` to loopback (`127.0.0.1` / `localhost`).
    pub allow_loopback_network: bool,
    /// Additional forbidden path fragments.
    pub extra_forbidden_fragments: Vec<String>,
}

impl WorkspaceGuardPolicy {
    /// Construct a read-only workspace policy (no writes, no network, no process execution).
    pub fn read_only(workspace_root: impl Into<PathBuf>) -> Self {
        Self {
            workspace_root: workspace_root.into(),
            allow_writes: false,
            allow_process_exec: false,
            allowed_binaries: BTreeSet::new(),
            allow_loopback_network: false,
            extra_forbidden_fragments: Vec::new(),
        }
    }

    /// Construct a bounded coding-workspace policy allowing in-workspace reads/writes and
    /// explicit allowlisted binaries, while still blocking escapes, external network, and syscalls.
    pub fn bounded_coding(
        workspace_root: impl Into<PathBuf>,
        allowed_binaries: impl IntoIterator<Item = String>,
    ) -> Self {
        Self {
            workspace_root: workspace_root.into(),
            allow_writes: true,
            allow_process_exec: true,
            allowed_binaries: allowed_binaries.into_iter().collect(),
            allow_loopback_network: false,
            extra_forbidden_fragments: Vec::new(),
        }
    }
}

/// Concrete [`ControlPlane`] enforcing [`WorkspaceGuardPolicy`] and recording effect-signature
/// bound [`SecurityDecision`] receipts.
#[derive(Debug)]
pub struct WorkspacePolicyControlPlane {
    policy: WorkspaceGuardPolicy,
    initialized: bool,
    normalized_root: PathBuf,
    audit_log: Vec<SecurityDecision>,
}

impl WorkspacePolicyControlPlane {
    /// Create a new uninitialized control plane for `policy`.
    pub fn new(policy: WorkspaceGuardPolicy) -> Self {
        let normalized_root = normalize_lexical(&policy.workspace_root);
        Self {
            policy,
            initialized: false,
            normalized_root,
            audit_log: Vec::new(),
        }
    }

    /// Inspect all decisions evaluated during this control plane's lifetime.
    pub fn audit_log(&self) -> &[SecurityDecision] {
        &self.audit_log
    }

    fn classify_action(&self, subject: &Subject, action: &Action) -> (bool, String, String) {
        for forbidden in DEFAULT_FORBIDDEN_COMPONENTS.iter().copied().chain(
            self.policy
                .extra_forbidden_fragments
                .iter()
                .map(String::as_str),
        ) {
            if !forbidden.is_empty() && action.resource.contains(forbidden) {
                return (
                    false,
                    "forbidden_sensitive_resource".to_string(),
                    format!(
                        "Resource '{}' matches forbidden rule '{}'",
                        action.resource, forbidden
                    ),
                );
            }
        }

        match action.action_type {
            ActionType::FileRead => match self.verify_within_workspace(&action.resource) {
                Ok(resolved) => (
                    true,
                    "workspace_read_allowed".to_string(),
                    format!("Read confined within workspace: {}", resolved.display()),
                ),
                Err(reason) => (false, "workspace_escape_denied".to_string(), reason),
            },
            ActionType::FileWrite => {
                if !self.policy.allow_writes {
                    return (
                        false,
                        "write_disabled_by_policy".to_string(),
                        format!(
                            "Subject '{}' denied write under read-only policy",
                            subject.name
                        ),
                    );
                }
                match self.verify_within_workspace(&action.resource) {
                    Ok(resolved) => (
                        true,
                        "workspace_write_allowed".to_string(),
                        format!("Write confined within workspace: {}", resolved.display()),
                    ),
                    Err(reason) => (false, "workspace_escape_denied".to_string(), reason),
                }
            }
            ActionType::FileExecute | ActionType::ProcessSpawn => {
                if !self.policy.allow_process_exec {
                    return (
                        false,
                        "process_exec_disabled".to_string(),
                        "Process execution and spawn disabled by workspace policy".to_string(),
                    );
                }
                if self.policy.allowed_binaries.contains(&action.resource) {
                    (
                        true,
                        "binary_allowlisted".to_string(),
                        format!("Binary '{}' explicitly allowlisted", action.resource),
                    )
                } else {
                    (
                        false,
                        "binary_not_allowlisted".to_string(),
                        format!("Binary '{}' is not in allowed_binaries", action.resource),
                    )
                }
            }
            ActionType::NetworkConnect => {
                let is_loopback = action.resource.starts_with("127.0.0.1:")
                    || action.resource.starts_with("localhost:")
                    || action.resource == "127.0.0.1"
                    || action.resource == "localhost";
                if self.policy.allow_loopback_network && is_loopback {
                    (
                        true,
                        "loopback_connect_allowed".to_string(),
                        format!("Loopback connection permitted to '{}'", action.resource),
                    )
                } else {
                    (
                        false,
                        "network_connect_denied".to_string(),
                        format!("Outbound network access denied for '{}'", action.resource),
                    )
                }
            }
            ActionType::NetworkBind | ActionType::SystemCall | ActionType::CgroupModify => (
                false,
                "privileged_operation_denied".to_string(),
                format!(
                    "Privileged action {:?} on '{}' denied by fail-closed policy",
                    action.action_type, action.resource
                ),
            ),
        }
    }

    fn verify_within_workspace(&self, raw_resource: &str) -> std::result::Result<PathBuf, String> {
        if raw_resource.trim().is_empty() {
            return Err("Empty resource path".to_string());
        }
        let candidate = Path::new(raw_resource);
        let combined = if candidate.is_absolute() {
            normalize_lexical(candidate)
        } else {
            normalize_lexical(&self.normalized_root.join(candidate))
        };

        if combined.starts_with(&self.normalized_root) {
            Ok(combined)
        } else {
            Err(format!(
                "Path '{}' resolves outside workspace root '{}'",
                raw_resource,
                self.normalized_root.display()
            ))
        }
    }
}

fn normalize_lexical(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for comp in path.components() {
        match comp {
            Component::CurDir => {}
            Component::ParentDir => {
                let _ = out.pop();
            }
            other => out.push(other.as_os_str()),
        }
    }
    out
}

impl ControlPlane for WorkspacePolicyControlPlane {
    fn initialize(&mut self) -> Result<()> {
        #[cfg(not(target_os = "linux"))]
        {
            return Err(Error::InvalidConfig(
                "WorkspacePolicyControlPlane is only available on Linux".to_string(),
            ));
        }

        #[cfg(target_os = "linux")]
        {
            if self.policy.workspace_root.as_os_str().is_empty() {
                return Err(Error::InvalidConfig(
                    "workspace_root must not be empty".to_string(),
                ));
            }
            self.normalized_root = normalize_lexical(&self.policy.workspace_root);
            self.initialized = true;
            Ok(())
        }
    }

    fn is_initialized(&self) -> bool {
        self.initialized
    }

    fn evaluate(&mut self, subject: &Subject, action: &Action) -> Result<SecurityDecision> {
        if !self.initialized {
            return Err(Error::NotInitialized);
        }

        let (allowed, message_class, reason) = self.classify_action(subject, action);
        let effect_sig = EffectSignature {
            check_kind: "agent_guard.workspace_policy".to_string(),
            outcome: if allowed { "allow" } else { "deny" }.to_string(),
            severity: if allowed { "info" } else { "high" }.to_string(),
            message_class,
            line_offset_from_edit: None,
        };
        let sig_hash = effect_signature_hash(&effect_sig);
        let resource_hash = blake3::hash(action.resource.as_bytes()).to_hex();
        let decision_id = format!(
            "guard-v1-{}-{}-{}",
            subject.name,
            &sig_hash[..16],
            &resource_hash.as_str()[..12]
        );

        let mut mechanisms = vec![SecurityMechanism::Landlock { ruleset_id: 1 }];
        if let Some(cgroup_path) = &subject.cgroup_path {
            mechanisms.push(SecurityMechanism::CgroupV2 {
                path: cgroup_path.clone(),
            });
        }

        let decision = SecurityDecision {
            decision_id,
            subject: subject.clone(),
            action: action.clone(),
            allowed,
            reason,
            timestamp: Utc::now(),
            mechanisms,
        };
        self.audit_log.push(decision.clone());
        Ok(decision)
    }

    fn enforce(&mut self, decision: &SecurityDecision) -> Result<()> {
        if !self.initialized {
            return Err(Error::NotInitialized);
        }
        if decision.allowed {
            Ok(())
        } else {
            Err(Error::SecurityOperation(format!(
                "Action denied by decision {}: {}",
                decision.decision_id, decision.reason
            )))
        }
    }

    fn shutdown(&mut self) -> Result<()> {
        self.initialized = false;
        Ok(())
    }
}
