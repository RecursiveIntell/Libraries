#![allow(clippy::expect_used, clippy::unwrap_used)]
//! Public-surface witnesses for `aidens:patch-verify:1`.
//!
//! These run through `ToolRegistryV1` + `ToolDispatcher` exactly as a caller
//! would. Nothing here uses the trusted host-dev configuration: the only
//! execution basis reachable from the public API is `Refuse` (default) or a
//! `container` request, which must fail closed in this environment.

use aidens_contracts::{CanonicalToolSideEffectClass, PermitGrantV1};
use aidens_permit_kit::PermitPolicyV1;
use aidens_tool_kit::{PatchVerifier, ToolDispatcher, ToolInvocationError, ToolRegistryV1};
use serde_json::json;
use std::path::Path;

const TOOL: &str = "aidens:patch-verify:1";

const CHECK_SH: &str = r#"#!/bin/sh
. ./lib.sh
echo run >> '__CANARY__'
fail=0
[ "$(add 2 3)" = "5" ] || { echo "lib.sh:2: add(2,3) expected 5 got $(add 2 3)"; fail=1; }
[ "$(mul 4 5)" = "20" ] || { echo "lib.sh:3: mul(4,5) expected 20 got $(mul 4 5)"; fail=1; }
exit $fail
"#;

const LIB_SH: &str =
    "# tiny library under test\nadd() { echo $(($1 - $2)); }\nmul() { echo $(($1 * $2)); }\n";

const GOOD_PATCH: &str = r#"{"patch_id":"6f1c2a52-8a7e-4e0a-9d43-0a6c1e2f9b11","summary":"fix add","notes":[],"edits":[{"path":"lib.sh","mode":"Modify","ops":[{"Replace":{"range":{"start":2,"end_exclusive":3},"lines":["add() { echo $(($1 + $2)); }"]}}]}]}"#;

/// A project whose check script appends one line to `canary` per execution.
/// The canary lives outside the project, so a line in it is proof a check ran.
fn project_with_canary(canary: &Path) -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("lib.sh"), LIB_SH).unwrap();
    std::fs::write(
        dir.path().join("check.sh"),
        CHECK_SH.replace("__CANARY__", &canary.display().to_string()),
    )
    .unwrap();
    dir
}

fn canary_runs(canary: &Path) -> usize {
    std::fs::read_to_string(canary)
        .map(|text| text.lines().count())
        .unwrap_or(0)
}

fn permitted_dispatcher(root: &Path, verifier: PatchVerifier) -> ToolDispatcher {
    let mut registry = ToolRegistryV1::default();
    registry
        .register_patch_verify(root, verifier)
        .expect("register patch-verify");
    let grant = PermitGrantV1::scoped(
        CanonicalToolSideEffectClass::Admin,
        TOOL,
        root.canonicalize().unwrap().display().to_string(),
        "public-surface-test",
    );
    ToolDispatcher::new(registry).with_permit_policy(PermitPolicyV1::default().with_grant(grant))
}

fn refusal_reasons(error: &anyhow::Error) -> Vec<String> {
    error
        .downcast_ref::<ToolInvocationError>()
        .map(|e| e.receipt().reason_codes.clone())
        .unwrap_or_default()
}

#[tokio::test(flavor = "multi_thread")]
async fn default_refuses_before_any_execution_and_leaves_no_canary() {
    let work = tempfile::tempdir().unwrap();
    let canary = work.path().join("canary.log");
    let project = project_with_canary(&canary);
    let dispatcher = permitted_dispatcher(project.path(), PatchVerifier::refusing());

    let err = dispatcher
        .invoke(TOOL, json!({ "raw_patch": GOOD_PATCH }))
        .await
        .expect_err("default execution must refuse");
    let reasons = refusal_reasons(&err);
    assert!(
        reasons.contains(&"patch-verify-execution-refused".to_string()),
        "expected typed refusal, got {reasons:?}"
    );
    assert_eq!(
        canary_runs(&canary),
        0,
        "a refused verification must not execute the check"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn container_request_fails_closed_with_typed_containment_error() {
    let work = tempfile::tempdir().unwrap();
    let canary = work.path().join("canary.log");
    let project = project_with_canary(&canary);
    let backend = check_runner::BackendConfig {
        mode: "sealed_local".into(),
        execution_backend_preference: "container".into(),
        container_runtime_preference: "podman".into(),
        sealed_allow_host_backend: false,
        rust_image: String::new(),
        command_timeout_secs: 20,
        memory_limit: "512m".into(),
        cpu_limit: "1".into(),
    };
    let dispatcher = permitted_dispatcher(project.path(), PatchVerifier::container(backend));

    let err = dispatcher
        .invoke(TOOL, json!({ "raw_patch": GOOD_PATCH }))
        .await
        .expect_err("container is not available at this pin; must fail closed");
    let reasons = refusal_reasons(&err);
    assert!(
        reasons.contains(&"patch-verify-containment-unavailable".to_string()),
        "expected containment failure, got {reasons:?}"
    );
    assert_eq!(
        canary_runs(&canary),
        0,
        "no host fallback may run the check"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn container_without_an_image_is_refused_before_any_run() {
    let work = tempfile::tempdir().unwrap();
    let canary = work.path().join("canary.log");
    let project = project_with_canary(&canary);
    let backend = check_runner::BackendConfig {
        mode: "sealed_local".into(),
        execution_backend_preference: "container".into(),
        container_runtime_preference: "podman".into(),
        sealed_allow_host_backend: false,
        rust_image: String::new(),
        command_timeout_secs: 20,
        memory_limit: "512m".into(),
        cpu_limit: "1".into(),
    };
    let dispatcher = permitted_dispatcher(project.path(), PatchVerifier::container(backend));

    let err = dispatcher
        .invoke(TOOL, json!({ "raw_patch": GOOD_PATCH }))
        .await
        .expect_err("a container request with no image must be refused");
    let reasons = refusal_reasons(&err);
    assert!(
        reasons.contains(&"patch-verify-containment-unavailable".to_string()),
        "expected typed containment refusal, got {reasons:?}"
    );
    // The adapter's own image guard must be the refusal source, not the owner
    // fallthrough (which would also refuse, but only after building a backend).
    assert!(
        err.to_string().contains("no image configured"),
        "the image guard must refuse before the owner is reached: {err}"
    );
    assert_eq!(canary_runs(&canary), 0, "nothing may run without an image");
}

#[tokio::test(flavor = "multi_thread")]
async fn invocation_without_a_permit_is_blocked_before_the_executor() {
    let work = tempfile::tempdir().unwrap();
    let canary = work.path().join("canary.log");
    let project = project_with_canary(&canary);
    let mut registry = ToolRegistryV1::default();
    registry
        .register_patch_verify(project.path(), PatchVerifier::refusing())
        .unwrap();
    let dispatcher = ToolDispatcher::new(registry);

    let err = dispatcher
        .invoke(TOOL, json!({ "raw_patch": GOOD_PATCH }))
        .await
        .expect_err("admin-class verification needs a scoped permit");
    assert!(
        err.to_string().contains("permit"),
        "expected permit requirement, got: {err}"
    );
    assert_eq!(canary_runs(&canary), 0);
}

#[tokio::test(flavor = "multi_thread")]
async fn missing_raw_patch_is_a_schema_failure_not_a_run() {
    let work = tempfile::tempdir().unwrap();
    let canary = work.path().join("canary.log");
    let project = project_with_canary(&canary);
    let dispatcher = permitted_dispatcher(project.path(), PatchVerifier::refusing());

    let err = dispatcher
        .invoke(TOOL, json!({ "summary": "no patch" }))
        .await
        .expect_err("input without raw_patch must fail schema validation");
    assert!(
        err.to_string().contains("schema validation"),
        "expected schema failure, got: {err}"
    );
    assert_eq!(canary_runs(&canary), 0);
}

#[tokio::test(flavor = "multi_thread")]
async fn descriptor_is_admin_class_and_declares_refusal_default() {
    let mut registry = ToolRegistryV1::default();
    let project = tempfile::tempdir().unwrap();
    registry
        .register_patch_verify(project.path(), PatchVerifier::refusing())
        .unwrap();
    let descriptor = registry.descriptor(TOOL).expect("descriptor registered");
    assert_eq!(descriptor.risk_class, CanonicalToolSideEffectClass::Admin);
    assert!(!descriptor.read_only);
    assert!(registry.can_execute(TOOL));
}
