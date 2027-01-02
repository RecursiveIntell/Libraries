//! Workspace policy decision plane implementing [`ControlPlane`].
//!
//! Evaluates a typed [`WorkspaceGuardPolicy`] against a [`Subject`] and [`Action`]: path resources
//! must resolve inside the initialized workspace root without traversing symlinks, sensitive host
//! and repository paths (`.ssh`, `/etc/shadow`, `/etc/passwd`, `.git/hooks`, `.git/config`) are
//! denied in any spelling and any case, and write/execute/network/process actions are gated by the
//! policy.
//!
//! This is a **policy decision plane, not an OS sandbox**: it installs no Landlock, seccomp,
//! cgroup, BPF-LSM or eBPF enforcement, and decisions record no such mechanism. Decisions are
//! one-shot authorization records bound to the issued subject/action, expire after a short TTL,
//! and cannot be fabricated, altered or replayed through [`ControlPlane::enforce`].

use std::collections::BTreeSet;
use std::path::{Component, Path, PathBuf};

use chrono::Utc;
use effect_signature::{effect_signature_hash, EffectSignature};
use serde::{Deserialize, Serialize};

use crate::control_plane::ControlPlane;
use crate::error::{Error, Result};
use crate::receipt::{Action, ActionType, SecurityDecision, Subject};

/// Lifetime of an issued decision: it must be enforced promptly after evaluation.
const DECISION_TTL_SECONDS: i64 = 300;
/// Maximum tolerated clock skew for a decision timestamp in the future.
const MAX_FUTURE_SKEW_SECONDS: i64 = 30;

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
    /// Additional forbidden path fragments, compared like the built-in ones: with the resource as
    /// it was given, and with the path it resolves to regardless of case.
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

/// Concrete [`ControlPlane`] evaluating [`WorkspaceGuardPolicy`] and recording effect-signature
/// bound [`SecurityDecision`] records.
///
/// It is a decision plane: no kernel enforcement is installed and issued decisions carry an empty
/// mechanism list.
#[derive(Debug)]
pub struct WorkspacePolicyControlPlane {
    policy: WorkspaceGuardPolicy,
    initialized: bool,
    /// Canonical workspace root after [`ControlPlane::initialize`]; lexical before initialization.
    normalized_root: PathBuf,
    audit_log: Vec<SecurityDecision>,
    consumed_decisions: BTreeSet<String>,
    /// Decision freshness bound in seconds (private; tests may lower it).
    decision_ttl_seconds: i64,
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
            consumed_decisions: BTreeSet::new(),
            decision_ttl_seconds: DECISION_TTL_SECONDS,
        }
    }

    /// Inspect all decisions evaluated during this control plane's lifetime.
    pub fn audit_log(&self) -> &[SecurityDecision] {
        &self.audit_log
    }

    fn forbidden_fragments(&self) -> impl Iterator<Item = &str> {
        DEFAULT_FORBIDDEN_COMPONENTS
            .iter()
            .copied()
            .chain(
                self.policy
                    .extra_forbidden_fragments
                    .iter()
                    .map(String::as_str),
            )
            .filter(|fragment| !fragment.is_empty())
    }

    /// The forbidden fragment that the resolved path runs into below the workspace root, if any.
    ///
    /// The path no longer holds the `.`, `..` and doubled slashes of the request. Case is folded
    /// because some file systems ignore it. A root that itself lies in such a place was the
    /// operator's choice, so the match has to reach past it.
    fn forbidden_in_resolved(&self, resolved: &Path) -> Option<&str> {
        let root_len = fold_case(&self.normalized_root.to_string_lossy()).len();
        let path = fold_case(&resolved.to_string_lossy());
        self.forbidden_fragments().find(|fragment| {
            let fragment = fold_case(fragment);
            path.rfind(&fragment)
                .is_some_and(|start| start + fragment.len() > root_len)
        })
    }

    /// Resolve a file resource, or say why it may not be touched.
    fn admit_file(&self, resource: &str) -> std::result::Result<PathBuf, (String, String)> {
        let resolved = self
            .verify_within_workspace(resource)
            .map_err(|reason| ("workspace_escape_denied".to_string(), reason))?;
        match self.forbidden_in_resolved(&resolved) {
            Some(rule) => Err(forbidden_resource(resource, rule)),
            None => Ok(resolved),
        }
    }

    fn classify_action(&self, subject: &Subject, action: &Action) -> (bool, String, String) {
        if let Some(rule) = self
            .forbidden_fragments()
            .find(|fragment| action.resource.contains(fragment))
        {
            let (class, reason) = forbidden_resource(&action.resource, rule);
            return (false, class, reason);
        }

        match action.action_type {
            ActionType::FileRead => match self.admit_file(&action.resource) {
                Ok(resolved) => (
                    true,
                    "workspace_read_allowed".to_string(),
                    format!("Read confined within workspace: {}", resolved.display()),
                ),
                Err((class, reason)) => (false, class, reason),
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
                match self.admit_file(&action.resource) {
                    Ok(resolved) => (
                        true,
                        "workspace_write_allowed".to_string(),
                        format!("Write confined within workspace: {}", resolved.display()),
                    ),
                    Err((class, reason)) => (false, class, reason),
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
        let raw = Path::new(raw_resource);

        // Turn the requested resource into a relative path under the canonical root. Absolute
        // resources must already sit under the root lexically; relative resources may not escape it
        // with `..`.
        let relative = if raw.is_absolute() {
            let absolute = normalize_absolute_lexical(raw);
            absolute
                .strip_prefix(&self.normalized_root)
                .map_err(|_| {
                    format!(
                        "Path '{}' resolves outside workspace root '{}'",
                        raw_resource,
                        self.normalized_root.display()
                    )
                })?
                .to_path_buf()
        } else {
            normalize_relative_within_root(raw)
                .map_err(|reason| format!("Path '{}' rejected: {reason}", raw_resource))?
        };

        // Walk the relative path one component at a time, refusing any symlink component. Missing
        // trailing components are allowed (a write target may not exist yet), but every existing
        // component must be a real, non-symlink entry under the root. The caller is responsible for
        // re-validating at open time: this check does not bind the object identity against a
        // concurrent swap between decision and use.
        let mut current = self.normalized_root.clone();
        for component in relative.components() {
            match component {
                Component::Normal(part) => {
                    let next = current.join(part);
                    match std::fs::symlink_metadata(&next) {
                        Ok(metadata) => {
                            if metadata.file_type().is_symlink() {
                                return Err(format!(
                                    "Path '{}' traverses symlink component '{}'",
                                    raw_resource,
                                    next.display()
                                ));
                            }
                            current = next;
                        }
                        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                            current = next;
                        }
                        Err(error) => {
                            return Err(format!(
                                "Path '{}' cannot be inspected at '{}': {error}",
                                raw_resource,
                                next.display()
                            ));
                        }
                    }
                }
                _ => return Err(format!("Path '{}' has an invalid component", raw_resource)),
            }
        }

        if current.starts_with(&self.normalized_root) {
            Ok(current)
        } else {
            Err(format!(
                "Path '{}' resolves outside workspace root '{}'",
                raw_resource,
                self.normalized_root.display()
            ))
        }
    }
}

fn forbidden_resource(resource: &str, rule: &str) -> (String, String) {
    (
        "forbidden_sensitive_resource".to_string(),
        format!("Resource '{resource}' matches forbidden rule '{rule}'"),
    )
}

/// Upper then lower case, so letters that only meet in upper case (such as the long s) fold too.
fn fold_case(text: &str) -> String {
    text.chars()
        .flat_map(char::to_uppercase)
        .flat_map(char::to_lowercase)
        .collect()
}

/// Lexical normalization used before initialization (the root is canonicalized in `initialize`).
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

/// Normalize an absolute path lexically (`/a/../b` -> `/b`).
fn normalize_absolute_lexical(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for comp in path.components() {
        match comp {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            Component::Prefix(prefix) => out.push(prefix.as_os_str()),
            Component::RootDir => out.push(Component::RootDir.as_os_str()),
            Component::Normal(part) => out.push(part),
        }
    }
    out
}

/// Normalize a relative path, rejecting any `..` that would climb above the workspace root.
fn normalize_relative_within_root(path: &Path) -> std::result::Result<PathBuf, &'static str> {
    let mut out = PathBuf::new();
    for comp in path.components() {
        match comp {
            Component::CurDir => {}
            Component::ParentDir => {
                if !out.pop() {
                    return Err("parent-directory traversal above workspace root");
                }
            }
            Component::Normal(part) => out.push(part),
            Component::RootDir | Component::Prefix(_) => {
                return Err("absolute path component in relative resource");
            }
        }
    }
    Ok(out)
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
            let root = std::fs::canonicalize(&self.policy.workspace_root).map_err(|error| {
                Error::InvalidConfig(format!(
                    "workspace_root '{}' is not an accessible directory: {error}",
                    self.policy.workspace_root.display()
                ))
            })?;
            let metadata = std::fs::metadata(&root).map_err(|error| {
                Error::InvalidConfig(format!(
                    "workspace_root '{}' cannot be inspected: {error}",
                    root.display()
                ))
            })?;
            if !metadata.is_dir() {
                return Err(Error::InvalidConfig(format!(
                    "workspace_root '{}' must be a directory",
                    root.display()
                )));
            }
            self.normalized_root = root;
            self.consumed_decisions.clear();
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
        let sequence = self.audit_log.len() + 1;
        let decision_id = format!(
            "guard-v1-{sequence}-{}-{}-{}",
            subject.name,
            &sig_hash[..16],
            &resource_hash.as_str()[..12]
        );

        // No kernel enforcement backend is installed, so no mechanism is recorded. Recording a
        // mechanism here would claim enforcement that did not happen.
        let mechanisms = Vec::new();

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

        // Custody: the decision must be one this plane issued, byte-for-byte as issued.
        let recorded = self
            .audit_log
            .iter()
            .rev()
            .find(|issued| issued.decision_id == decision.decision_id)
            .ok_or_else(|| {
                Error::SecurityOperation(format!(
                    "Unknown or fabricated security decision '{}'",
                    decision.decision_id
                ))
            })?;
        if recorded != decision {
            return Err(Error::SecurityOperation(format!(
                "Decision '{}' does not match the issued record",
                decision.decision_id
            )));
        }

        // Freshness: decisions expire so a stale authorization cannot be applied later.
        let age_seconds = Utc::now()
            .signed_duration_since(decision.timestamp)
            .num_seconds();
        if age_seconds > self.decision_ttl_seconds {
            return Err(Error::SecurityOperation(format!(
                "Decision '{}' expired ({}s old, ttl {}s)",
                decision.decision_id, age_seconds, self.decision_ttl_seconds
            )));
        }
        if age_seconds < -MAX_FUTURE_SKEW_SECONDS {
            return Err(Error::SecurityOperation(format!(
                "Decision '{}' is timestamped {}s in the future",
                decision.decision_id, -age_seconds
            )));
        }

        if !decision.allowed {
            return Err(Error::SecurityOperation(format!(
                "Action denied by decision {}: {}",
                decision.decision_id, decision.reason
            )));
        }

        // One-shot: an allowed decision cannot be replayed.
        if !self.consumed_decisions.insert(decision.decision_id.clone()) {
            return Err(Error::SecurityOperation(format!(
                "Decision '{}' was already enforced",
                decision.decision_id
            )));
        }
        Ok(())
    }

    fn shutdown(&mut self) -> Result<()> {
        self.initialized = false;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::error::Error;
    use std::fs;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn temp_dir(tag: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir =
            std::env::temp_dir().join(format!("agent-guard-{tag}-{}-{nanos}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn plane_for(root: &Path) -> WorkspacePolicyControlPlane {
        let policy = WorkspaceGuardPolicy::bounded_coding(
            root.to_path_buf(),
            vec!["/usr/bin/cargo".to_string()],
        );
        let mut plane = WorkspacePolicyControlPlane::new(policy);
        plane.initialize().unwrap();
        plane
    }

    fn subject() -> Subject {
        Subject {
            pid: Some(1),
            name: "test-agent".to_string(),
            cgroup_path: None,
        }
    }

    fn action(kind: ActionType, resource: &str) -> Action {
        Action {
            action_type: kind,
            resource: resource.to_string(),
            metadata: None,
        }
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn symlink_parent_escape_is_denied() {
        let root = temp_dir("root-parent");
        let outside = temp_dir("outside-parent");
        fs::write(outside.join("secret.txt"), "secret").unwrap();
        std::os::unix::fs::symlink(&outside, root.join("link")).unwrap();

        let mut plane = plane_for(&root);
        let decision = plane
            .evaluate(&subject(), &action(ActionType::FileRead, "link/secret.txt"))
            .unwrap();
        assert!(!decision.allowed);
        assert!(
            decision.reason.contains("symlink"),
            "reason: {}",
            decision.reason
        );
        assert!(plane.enforce(&decision).is_err());

        fs::remove_dir_all(&root).ok();
        fs::remove_dir_all(&outside).ok();
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn symlink_leaf_is_denied() {
        let root = temp_dir("root-leaf");
        let outside = temp_dir("outside-leaf");
        let secret = outside.join("secret.txt");
        fs::write(&secret, "secret").unwrap();
        std::os::unix::fs::symlink(&secret, root.join("file-link")).unwrap();

        let mut plane = plane_for(&root);
        let decision = plane
            .evaluate(&subject(), &action(ActionType::FileRead, "file-link"))
            .unwrap();
        assert!(!decision.allowed);
        assert!(
            decision.reason.contains("symlink"),
            "reason: {}",
            decision.reason
        );

        fs::remove_dir_all(&root).ok();
        fs::remove_dir_all(&outside).ok();
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn parent_traversal_and_absolute_outside_are_denied() {
        let root = temp_dir("root-traversal");
        let mut plane = plane_for(&root);

        let traversal = plane
            .evaluate(&subject(), &action(ActionType::FileRead, "../escape.txt"))
            .unwrap();
        assert!(!traversal.allowed);

        let absolute = plane
            .evaluate(&subject(), &action(ActionType::FileRead, "/etc/hostname"))
            .unwrap();
        assert!(!absolute.allowed);

        fs::remove_dir_all(&root).ok();
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn sensitive_paths_are_denied_in_every_spelling() {
        let root = temp_dir("root-spelling");
        let mut plane = plane_for(&root);
        let absolute = format!("{}//.git//config", root.display());

        for resource in [
            ".git/hooks/pre-commit",
            ".git//hooks/pre-commit",
            ".git/./hooks/pre-commit",
            ".git/x/../config",
            "./.GIT/Config",
            "vendor/lib/.git//config",
            "home/.SSH/id",
            &absolute,
        ] {
            for kind in [ActionType::FileRead, ActionType::FileWrite] {
                let decision = plane.evaluate(&subject(), &action(kind, resource)).unwrap();
                assert!(!decision.allowed, "{resource}");
                assert!(
                    decision.reason.contains("forbidden rule"),
                    "{resource}: {}",
                    decision.reason
                );
            }
        }
        for resource in ["src/lib.rs", ".github/workflows/ci.yml", ".gitignore"] {
            let decision = plane
                .evaluate(&subject(), &action(ActionType::FileWrite, resource))
                .unwrap();
            assert!(decision.allowed, "{resource}: {}", decision.reason);
        }

        fs::remove_dir_all(&root).ok();
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_policy_fragment_is_denied_in_every_spelling() {
        let root = temp_dir("root-fragment");
        let mut policy = WorkspaceGuardPolicy::bounded_coding(root.clone(), Vec::new());
        policy.extra_forbidden_fragments = vec!["deploy/Keys".to_string()];
        let mut plane = WorkspacePolicyControlPlane::new(policy);
        plane.initialize().unwrap();

        for resource in ["deploy/Keys/a", "deploy//keys/a", "deploy/b/../KEYS"] {
            let decision = plane
                .evaluate(&subject(), &action(ActionType::FileWrite, resource))
                .unwrap();
            assert!(!decision.allowed, "{resource}");
        }

        fs::remove_dir_all(&root).ok();
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_root_below_a_sensitive_name_stays_usable() {
        let parent = temp_dir("root-below");
        let root = parent.join(".ssh-tools");
        fs::create_dir_all(&root).unwrap();
        let mut plane = plane_for(&root);

        let plain = plane
            .evaluate(&subject(), &action(ActionType::FileWrite, "src/main.rs"))
            .unwrap();
        assert!(plain.allowed, "{}", plain.reason);
        let nested = plane
            .evaluate(&subject(), &action(ActionType::FileWrite, ".Ssh/key"))
            .unwrap();
        assert!(!nested.allowed);

        fs::remove_dir_all(&parent).ok();
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn fabricated_decision_is_rejected() {
        let root = temp_dir("root-fabricated");
        let mut plane = plane_for(&root);
        let fake = SecurityDecision {
            decision_id: "guard-v1-1-test-agent-fake-fake".to_string(),
            subject: subject(),
            action: action(ActionType::FileRead, "inside.txt"),
            allowed: true,
            reason: "allowed by caller".to_string(),
            timestamp: Utc::now(),
            mechanisms: Vec::new(),
        };
        let Err(error) = plane.enforce(&fake) else {
            panic!("fabricated decision must be rejected");
        };
        assert!(
            matches!(error, Error::SecurityOperation(_)),
            "unexpected error: {error}"
        );

        fs::remove_dir_all(&root).ok();
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn altered_decision_is_rejected_and_original_remains_usable() {
        let root = temp_dir("root-altered");
        let mut plane = plane_for(&root);
        let issued = plane
            .evaluate(&subject(), &action(ActionType::FileRead, "inside.txt"))
            .unwrap();
        assert!(issued.allowed);

        let mut altered = issued.clone();
        altered.action.resource = "other.txt".to_string();
        assert!(plane.enforce(&altered).is_err());
        assert!(plane.enforce(&issued).is_ok());

        fs::remove_dir_all(&root).ok();
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn replay_of_allowed_decision_is_rejected() {
        let root = temp_dir("root-replay");
        let mut plane = plane_for(&root);
        let issued = plane
            .evaluate(&subject(), &action(ActionType::FileRead, "inside.txt"))
            .unwrap();
        assert!(issued.allowed);
        plane.enforce(&issued).unwrap();
        let Err(error) = plane.enforce(&issued) else {
            panic!("replay must be rejected");
        };
        assert!(matches!(error, Error::SecurityOperation(_)));

        fs::remove_dir_all(&root).ok();
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn expired_decision_is_rejected() {
        let root = temp_dir("root-expired");
        let mut plane = plane_for(&root);
        plane.decision_ttl_seconds = -1;
        let issued = plane
            .evaluate(&subject(), &action(ActionType::FileRead, "inside.txt"))
            .unwrap();
        let Err(error) = plane.enforce(&issued) else {
            panic!("expired decision must be rejected");
        };
        assert!(error.to_string().contains("expired"), "error: {error}");

        fs::remove_dir_all(&root).ok();
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn decisions_record_no_uninstalled_mechanisms() {
        let root = temp_dir("root-mechanisms");
        let mut plane = plane_for(&root);
        let issued = plane
            .evaluate(&subject(), &action(ActionType::FileRead, "inside.txt"))
            .unwrap();
        assert!(issued.mechanisms.is_empty());

        fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn initialize_rejects_missing_or_non_directory_root() {
        let missing = std::env::temp_dir().join(format!(
            "agent-guard-missing-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let mut plane = WorkspacePolicyControlPlane::new(WorkspaceGuardPolicy::read_only(&missing));
        assert!(matches!(plane.initialize(), Err(Error::InvalidConfig(_))));

        let file = std::env::temp_dir().join(format!(
            "agent-guard-file-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::write(&file, "not a directory").unwrap();
        let mut plane = WorkspacePolicyControlPlane::new(WorkspaceGuardPolicy::read_only(&file));
        assert!(matches!(plane.initialize(), Err(Error::InvalidConfig(_))));
        fs::remove_file(&file).ok();
    }
}
