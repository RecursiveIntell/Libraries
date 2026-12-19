//! Forge-primitives cluster (typed-patch + sandbox-workspace + check-runner +
//! effect-signature) plus llm-output-parser: turn raw local-model text into a
//! policy-validated structured patch, apply it in a throwaway sandbox copy of
//! the project, run the project's check there, and return a typed verdict with
//! an effect signature per failing line. The fixture on disk is never touched.
//!
//! # Execution is explicit
//!
//! The check script (`check.sh`) sources project files that a model patch may
//! have rewritten, so running it is running model-authored text as a program.
//! This crate therefore never executes anything unless the caller passes a
//! [`LoopConfig`] that says how. The default config **refuses** to run
//! ([`LoopError::Containment`]); the only way to execute on the host is the
//! deliberately named [`LoopConfig::unsandboxed_host_dev`], intended for trusted
//! local fixtures. Prefer a container backend for anything else.

use check_runner::{BackendConfig, ExecutionBackend, ExecutionBackendKind, HostBackend};
use effect_signature::{effect_signature_hash, EffectSignature, LocatedEffect};
use sandbox_workspace::{prepare_workspace, LocalPatchFs};
use std::path::{Path, PathBuf};
use typed_patch::{apply_patch, validate_patch, PatchPolicy, StructuredPatch};

#[derive(Debug)]
pub enum LoopError {
    Parse(String),
    Policy(Vec<String>),
    Apply(String),
    Run(String),
    /// Execution was refused because no containment was configured, or the
    /// requested containment is unavailable. Nothing was run.
    Containment(String),
}

#[derive(Debug)]
pub struct LoopVerdict {
    pub passed: bool,
    pub lines_changed: usize,
    pub effects: Vec<LocatedEffect>,
    pub effect_hashes: Vec<String>,
    pub check_stdout: String,
}

pub fn default_policy() -> PatchPolicy {
    PatchPolicy {
        forbidden_paths: vec!["check.sh".into()],
        allow_test_modifications: false,
        max_files_changed: 3,
        max_total_lines_changed: 20,
        max_lines_changed_per_file: 10,
    }
}

/// How the check command is allowed to execute.
#[derive(Debug, Clone)]
pub enum Execution {
    /// Refuse to run anything. The default.
    Refuse,
    /// Run through a container backend selected by `check-runner`; refuses if no
    /// container runtime is usable (never falls back to the host).
    Container(BackendConfig),
    /// Run `sh check.sh` directly on the host in a copied workspace, with no
    /// isolation from the host user's files, network, or processes.
    UnsandboxedHost(BackendConfig),
}

/// Caller-supplied execution configuration for [`run_loop_with`].
#[derive(Debug, Clone)]
pub struct LoopConfig {
    pub execution: Execution,
}

impl Default for LoopConfig {
    /// Refuses to execute. Choose a backend explicitly.
    fn default() -> Self {
        Self {
            execution: Execution::Refuse,
        }
    }
}

impl LoopConfig {
    /// Requested execution basis for verdict identity. This is not proof of
    /// the selected runtime, actual image bytes, or ambient toolchain state.
    /// Those must be established independently before stronger reuse claims.
    pub fn evaluation_basis(&self) -> serde_json::Value {
        let (kind, config) = match &self.execution {
            Execution::Refuse => return serde_json::json!({"kind": "refuse"}),
            Execution::Container(config) => ("container", config),
            Execution::UnsandboxedHost(config) => ("unsandboxed_host", config),
        };
        let BackendConfig {
            mode,
            execution_backend_preference,
            container_runtime_preference,
            sealed_allow_host_backend,
            rust_image,
            command_timeout_secs,
            memory_limit,
            cpu_limit,
        } = config;
        serde_json::json!({
            "kind": kind,
            "mode": mode,
            "execution_backend_preference": execution_backend_preference,
            "container_runtime_preference": container_runtime_preference,
            "sealed_allow_host_backend": sealed_allow_host_backend,
            "rust_image": rust_image,
            "command_timeout_secs": command_timeout_secs,
            "memory_limit": memory_limit,
            "cpu_limit": cpu_limit,
        })
    }

    /// Run in a container. Fails with [`LoopError::Containment`] when the
    /// `check-runner` container backend is unavailable; it never degrades to
    /// host execution.
    pub fn container(config: BackendConfig) -> Self {
        Self {
            execution: Execution::Container(config),
        }
    }

    /// **Executes the (possibly model-patched) project scripts as host shell
    /// with the current user's privileges.** The workspace is a throwaway copy,
    /// which protects the fixture from being modified, but it does NOT contain
    /// what the script does. Use only for trusted local fixtures and tests.
    pub fn unsandboxed_host_dev() -> Self {
        Self {
            execution: Execution::UnsandboxedHost(BackendConfig {
                mode: "dev".into(),
                execution_backend_preference: "host".into(),
                container_runtime_preference: "none".into(),
                sealed_allow_host_backend: true,
                rust_image: String::new(),
                command_timeout_secs: 20,
                memory_limit: "512m".into(),
                cpu_limit: "1".into(),
            }),
        }
    }
}

/// Extract a StructuredPatch from messy model output.
pub fn parse_patch(raw: &str) -> Result<StructuredPatch, LoopError> {
    let v =
        llm_output_parser::parse_json_value(raw).map_err(|e| LoopError::Parse(format!("{e:?}")))?;
    serde_json::from_value(v).map_err(|e| LoopError::Parse(e.to_string()))
}

fn parse_effects(stdout: &str) -> Vec<LocatedEffect> {
    // check.sh convention: "<file>:<line>: <message>"
    stdout
        .lines()
        .filter_map(|l| {
            let mut it = l.splitn(3, ':');
            let file = it.next()?;
            let line: u32 = it.next()?.trim().parse().ok()?;
            let msg = it.next()?.trim().to_string();
            let class = msg
                .split_whitespace()
                .next()
                .unwrap_or("unknown")
                .to_string();
            Some(LocatedEffect {
                file: Some(PathBuf::from(file)),
                line: Some(line),
                col: None,
                message: msg,
                sig: EffectSignature {
                    check_kind: "test".into(),
                    outcome: "fail".into(),
                    severity: "error".into(),
                    message_class: class,
                    line_offset_from_edit: None,
                },
            })
        })
        .collect()
}

/// Convenience entry point that applies the default (refusing) configuration.
///
/// It never executes. Call [`run_loop_with`] with an explicit [`LoopConfig`] to
/// run a check.
pub async fn run_loop(
    fixture: &Path,
    raw_model_output: &str,
    policy: &PatchPolicy,
) -> Result<LoopVerdict, LoopError> {
    run_loop_with(fixture, raw_model_output, policy, &LoopConfig::default()).await
}

pub async fn run_loop_with(
    fixture: &Path,
    raw_model_output: &str,
    policy: &PatchPolicy,
    config: &LoopConfig,
) -> Result<LoopVerdict, LoopError> {
    // Decide containment BEFORE anything touches disk or runs.
    let backend: Box<dyn ExecutionBackend> = match &config.execution {
        Execution::Refuse => {
            return Err(LoopError::Containment(
                "no execution backend configured; refusing to run a model-patched check".into(),
            ))
        }
        Execution::UnsandboxedHost(cfg) => Box::new(HostBackend::new_socket_free(cfg)),
        Execution::Container(cfg) => {
            let selected = check_runner::select_backend(cfg)
                .map_err(|e| LoopError::Containment(format!("{e}")))?;
            if selected.kind() != ExecutionBackendKind::Container {
                return Err(LoopError::Containment(
                    "container execution requested but a container backend was not selected".into(),
                ));
            }
            selected
        }
    };
    let patch = parse_patch(raw_model_output)?;
    let vr = validate_patch(&patch, policy);
    if !vr.ok {
        return Err(LoopError::Policy(
            vr.violations.iter().map(|v| v.message.clone()).collect(),
        ));
    }
    let ws = prepare_workspace(fixture).map_err(|e| LoopError::Apply(e.to_string()))?;
    let fs = LocalPatchFs::new(&ws.host_path);
    let attribution = apply_patch(&patch, &fs).map_err(|e| LoopError::Apply(e.to_string()))?;
    let out = backend
        .run_command(&ws.host_path, "sh", &["check.sh"], &[], 20)
        .await
        .map_err(|e| LoopError::Run(e.to_string()))?;
    let effects = parse_effects(&out.stdout);
    let effect_hashes = effects
        .iter()
        .map(|e| effect_signature_hash(&e.sig))
        .collect();
    Ok(LoopVerdict {
        passed: out.exit_code == 0,
        lines_changed: attribution.mappings.values().map(|v| v.len()).sum(),
        effects,
        effect_hashes,
        check_stdout: out.stdout,
    })
}
