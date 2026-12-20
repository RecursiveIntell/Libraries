//! AgentGuard — policy decision types and a workspace policy evaluation plane.
//!
//! The crate provides typed subjects, actions and decisions plus the concrete
//! [`WorkspacePolicyControlPlane`] policy evaluation plane (path confinement in an admitted
//! workspace root, allowlisted binaries, loopback-network gate, sensitive-path denial).
//!
//! It is **not an operating-system sandbox**. No Landlock, seccomp, cgroup v2, BPF LSM or eBPF
//! enforcement is installed, and issued [`SecurityDecision`] records carry an empty `mechanisms`
//! list. Decisions are one-shot authorization records bound to the issued subject/action and
//! expire after a short TTL.
//!
//! # Linux only
//!
//! Workspace-policy initialization requires Linux and an existing workspace directory.
//!
//! # Example
//!
//! ```ignore
//! use agent_guard::{AgentGuard, Subject, Action, ActionType};
//!
//! let mut guard = AgentGuard::new();
//! guard.initialize()?;
//! ```

#![cfg_attr(not(target_os = "linux"), allow(dead_code))]

mod control_plane;
mod error;
mod receipt;
pub mod workspace_plane;

pub use control_plane::ControlPlane;
pub use error::{Error, Result};
pub use receipt::{Action, ActionType, SecurityDecision, SecurityMechanism, Subject};
pub use workspace_plane::{WorkspaceGuardPolicy, WorkspacePolicyControlPlane};

#[cfg(test)]
use chrono::Utc;
use std::sync::atomic::{AtomicBool, Ordering};

/// AgentGuard security manager.
///
/// This is the main entry point for the agent-guard crate. It provides
/// a unified interface to Linux security mechanisms.
///
/// # Platform Support
///
/// This struct is only available on Linux. On other platforms, all methods
/// will return errors indicating the platform is unsupported.
#[derive(Debug)]
pub struct AgentGuard {
    initialized: AtomicBool,
}

impl AgentGuard {
    /// Create a new AgentGuard instance.
    #[cfg(target_os = "linux")]
    pub fn new() -> Self {
        Self {
            initialized: AtomicBool::new(false),
        }
    }

    /// Create a new AgentGuard instance (non-Linux stub).
    #[cfg(not(target_os = "linux"))]
    pub fn new() -> Self {
        Self {
            initialized: AtomicBool::new(false),
        }
    }

    /// Mark the guard ready for policy evaluation.
    ///
    /// This installs no kernel security mechanism; it only flips the readiness flag. On
    /// non-Linux platforms it returns an error.
    pub fn initialize(&mut self) -> Result<()> {
        #[cfg(target_os = "linux")]
        {
            self.initialized.store(true, Ordering::SeqCst);
            Ok(())
        }

        #[cfg(not(target_os = "linux"))]
        {
            Err(Error::InvalidConfig(
                "AgentGuard is only available on Linux".to_string(),
            ))
        }
    }

    /// Check if the guard is initialized.
    pub fn is_initialized(&self) -> bool {
        self.initialized.load(Ordering::SeqCst)
    }

    /// Evaluate an action through an injected [`ControlPlane`], requiring both this guard and the
    /// plane to be initialized.
    pub fn evaluate_with<C: ControlPlane>(
        &self,
        plane: &mut C,
        subject: &Subject,
        action: &Action,
    ) -> Result<SecurityDecision> {
        if !self.is_initialized() || !plane.is_initialized() {
            return Err(Error::NotInitialized);
        }
        plane.evaluate(subject, action)
    }

    /// Evaluate and enforce an action in one fail-closed step through an injected [`ControlPlane`].
    pub fn enforce_with<C: ControlPlane>(
        &self,
        plane: &mut C,
        subject: &Subject,
        action: &Action,
    ) -> Result<SecurityDecision> {
        let decision = self.evaluate_with(plane, subject, action)?;
        plane.enforce(&decision)?;
        Ok(decision)
    }

    /// Create a security decision for a subject and action.
    #[cfg(test)]
    fn make_decision(&self, subject: &Subject, action: &Action) -> SecurityDecision {
        let decision_id = format!("guard-{}-{}", subject.name, Utc::now().timestamp());
        SecurityDecision {
            decision_id,
            subject: subject.clone(),
            action: action.clone(),
            allowed: true,
            reason: "Allowed by AgentGuard control plane".to_string(),
            timestamp: Utc::now(),
            mechanisms: vec![],
        }
    }
}

impl Default for AgentGuard {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_agent_guard_new() {
        let guard = AgentGuard::new();
        assert!(!guard.is_initialized());
    }

    #[test]
    #[cfg(target_os = "linux")]
    fn test_agent_guard_initialize() {
        let mut guard = AgentGuard::new();
        assert!(guard.initialize().is_ok());
        assert!(guard.is_initialized());
    }

    #[test]
    fn test_make_decision() {
        let guard = AgentGuard::new();
        let subject = Subject {
            pid: Some(1234),
            name: "test-agent".to_string(),
            cgroup_path: None,
        };
        let action = Action {
            action_type: ActionType::FileRead,
            resource: "/etc/passwd".to_string(),
            metadata: None,
        };
        let decision = guard.make_decision(&subject, &action);
        assert!(decision.allowed);
        assert_eq!(decision.subject.name, "test-agent");
    }

    #[test]
    #[cfg(target_os = "linux")]
    fn test_workspace_policy_control_plane_confines_paths_and_blocks_escapes() {
        let mut guard = AgentGuard::new();
        guard.initialize().unwrap();

        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let workspace_root = std::env::temp_dir().join(format!(
            "agent-guard-lib-test-{}-{nanos}",
            std::process::id()
        ));
        std::fs::create_dir_all(&workspace_root).unwrap();
        let policy = WorkspaceGuardPolicy::bounded_coding(
            workspace_root.clone(),
            vec!["/usr/bin/cargo".to_string()],
        );
        let mut plane = WorkspacePolicyControlPlane::new(policy);
        plane.initialize().unwrap();

        let subject = Subject {
            pid: Some(4242),
            name: "coding-worker".to_string(),
            cgroup_path: Some("/sys/fs/cgroup/agents/worker-1".to_string()),
        };

        // 1. In-workspace write succeeds.
        let ok_write = Action {
            action_type: ActionType::FileWrite,
            resource: "src/lib.rs".to_string(),
            metadata: None,
        };
        let d1 = guard.enforce_with(&mut plane, &subject, &ok_write).unwrap();
        assert!(d1.allowed);

        // 2. Traversal outside workspace fails closed.
        let escape_read = Action {
            action_type: ActionType::FileRead,
            resource: "../../etc/hostname".to_string(),
            metadata: None,
        };
        assert!(guard
            .enforce_with(&mut plane, &subject, &escape_read)
            .is_err());

        // 3. Sensitive `.git/hooks` inside workspace is still blocked!
        let hook_write = Action {
            action_type: ActionType::FileWrite,
            resource: ".git/hooks/pre-commit".to_string(),
            metadata: None,
        };
        assert!(guard
            .enforce_with(&mut plane, &subject, &hook_write)
            .is_err());

        // 4. Allowlisted binary passes; unallowlisted binary fails closed.
        let cargo_exec = Action {
            action_type: ActionType::ProcessSpawn,
            resource: "/usr/bin/cargo".to_string(),
            metadata: None,
        };
        assert!(guard
            .enforce_with(&mut plane, &subject, &cargo_exec)
            .is_ok());

        let bash_exec = Action {
            action_type: ActionType::ProcessSpawn,
            resource: "/bin/bash".to_string(),
            metadata: None,
        };
        assert!(guard
            .enforce_with(&mut plane, &subject, &bash_exec)
            .is_err());
        assert_eq!(plane.audit_log().len(), 5);
        std::fs::remove_dir_all(&workspace_root).ok();
    }

    #[test]
    #[cfg(not(target_os = "linux"))]
    fn test_agent_guard_not_available() {
        let mut guard = AgentGuard::new();
        let result = guard.initialize();
        assert!(result.is_err());
    }
}
