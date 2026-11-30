//! P8 / R10 qualification: a fixed known-good and a fixed known-bad candidate
//! traverse the campaign adapter's pre-effect admission, the real permitted
//! `forge-executor` execution, evaluation, canonical export, import and a COLD
//! reopen (fresh store handles, state rebuilt from disk, no re-execution);
//! the bad candidate is preserved as evidence, rejected, and never promoted.
//!
//! Every negative witness is its own test and refuses through an existing
//! owner (verification-policy `approval_matches` / `evaluate_policy` /
//! `issue_execution_permit`, the executor readback, the memory import log or
//! the Forge `promote` path), not through adapter-only state.
mod common;

use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use forge_engine::{EditOp, ForgeConfig, ForgeStore, StructuredPatch};
use forge_pilot::campaign::{
    admit_pre_effect, import_campaign_evidence, reopen_run_state, verdict, verify_evidence,
    verify_permit, verify_reopened_bundle, verify_staged_intent, ApprovalTerms, CampaignBinding,
    CampaignError, CampaignInputs, CampaignReview, CampaignRunState, CampaignVerdict, ReviewedIds,
    UnknownReason, CAMPAIGN_BINDING_SCHEMA_V1, CAMPAIGN_REVIEW_FILE,
};
use forge_pilot::forge_executor::{
    ForgeExecutorIntentV1, FORGE_EXECUTOR_EVIDENCE_FILE, FORGE_EXECUTOR_INTENT_FILE,
    FORGE_EXECUTOR_INTENT_SCHEMA_V1, FORGE_EXECUTOR_RESULT_FILE,
};
use semantic_memory::MemoryStore;
use semantic_memory_forge::PromotionState;
use verification_policy::{ApprovalRecord, PolicySnapshot};

const NAMESPACE: &str = "p8-r10-campaign";
const TARGET: &str = "p8-r10:add";
const MISSION_REF: &str =
    "contract:0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
const OTHER_MISSION_REF: &str =
    "contract:fedcba9876543210fedcba9876543210fedcba9876543210fedcba9876543210";
const ATTACHMENT: &str = "42";
const EVALUATOR_ID: &str = "forge-executor/paired-patch-cargo";
const DATASET_PARTITION: &str = "patch-fixture/unit-tests";
const DATASET_BYTES: &[u8] = b"cargo-test:patch_fixture::tests::adds_numbers\n";
const ROUTE_ID: &str = "forge-executor/direct-unsandboxed-test-route";
const ROUTE_BYTES: &[u8] =
    b"forge-executor --toolchain-bin <sysroot>/bin <staged> <scratch>; env_clear PATH=/usr/bin; no sandbox (test route)";
const POLICY_VERSION: &str = "p8-r10-policy";
const OPENED_AT: &str = "2026-03-24T00:00:00Z";
const APPROVED_AT: &str = "2026-03-23T00:00:00Z";
const EXPIRES_AT: &str = "2026-03-30T00:00:00Z";
const NOW: &str = "2026-03-25T00:00:00Z";
const STALE_NOW: &str = "2026-04-01T00:00:00Z";
const GOOD_LINE: &str = "    a + b";
const BAD_LINE: &str = "    a + b +";
const NOOP_LINE: &str = "    a - b";

// ── Candidate staging ───────────────────────────────────────────────────

struct Candidate {
    _dir: tempfile::TempDir,
    source: PathBuf,
    fixture: PathBuf,
    staged: PathBuf,
    scratch: PathBuf,
    review_dir: PathBuf,
    patch: StructuredPatch,
    policy: PolicySnapshot,
    evaluator: Vec<u8>,
    binding: CampaignBinding,
    reviewed: ReviewedIds,
}

impl Candidate {
    fn fixture(&self) -> PathBuf {
        self.fixture.clone()
    }

    fn inputs(&self) -> CampaignInputs<'_> {
        CampaignInputs {
            namespace: NAMESPACE,
            target_key: TARGET,
            mission_contract_ref: MISSION_REF,
            mission_attachment_id: ATTACHMENT,
            source_root: &self.source,
            fixture_root: &self.fixture,
            patch: &self.patch,
            evaluator_id: EVALUATOR_ID,
            evaluator_bytes: &self.evaluator,
            dataset_partition: DATASET_PARTITION,
            dataset_bytes: DATASET_BYTES,
            policy: &self.policy,
            route_id: ROUTE_ID,
            route_descriptor: ROUTE_BYTES,
        }
    }
}

fn candidate_patch(fixture_line: &str, patch_id: u128) -> StructuredPatch {
    let dir = tempfile::tempdir().unwrap();
    let (_fixture, mut patch) = common::write_patch_fixture(dir.path());
    patch.patch_id = uuid::Uuid::from_u128(patch_id);
    let EditOp::Replace { lines, .. } = &mut patch.edits[0].ops[0] else {
        panic!("fixture patch is a single Replace");
    };
    *lines = vec![fixture_line.to_string()];
    patch
}

fn copy_tree(from: &Path, to: &Path) {
    std::fs::create_dir_all(to).unwrap();
    for entry in std::fs::read_dir(from).unwrap() {
        let entry = entry.unwrap();
        let target = to.join(entry.file_name());
        if entry.file_type().unwrap().is_dir() {
            copy_tree(&entry.path(), &target);
        } else {
            std::fs::copy(entry.path(), target).unwrap();
        }
    }
}

fn tree(root: &Path) -> Vec<(PathBuf, Vec<u8>)> {
    let mut out = Vec::new();
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        for entry in std::fs::read_dir(&dir).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                stack.push(path);
            } else {
                out.push((path.clone(), std::fs::read(&path).unwrap()));
            }
        }
    }
    out.sort();
    out
}

fn evaluator_bytes() -> Vec<u8> {
    std::fs::read(env!("CARGO_BIN_EXE_forge-executor")).unwrap()
}

fn policy() -> PolicySnapshot {
    PolicySnapshot::permissive(POLICY_VERSION, "2026-03-01T00:00:00Z")
}

fn terms() -> ApprovalTerms<'static> {
    ApprovalTerms {
        opened_at: OPENED_AT,
        approver: "operator",
        approved_at: APPROVED_AT,
        expires_at: EXPIRES_AT,
        rationale: "reviewed exact campaign binding",
    }
}

/// Stage a candidate: origin source, a byte-identical staged fixture, the
/// bound intent, and the persisted review (case, plan, approval).
fn prepare(line: &str, patch_id: u128, policy: PolicySnapshot) -> Candidate {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let origin = root.join("origin");
    let staged = root.join("staged");
    let scratch = root.join("scratch");
    let review_dir = root.join("review");
    for path in [&origin, &staged, &scratch, &review_dir] {
        std::fs::create_dir_all(path).unwrap();
    }
    let (source, _) = common::write_patch_fixture(&origin);
    copy_tree(&source, &staged.join("patch-fixture"));
    let patch = candidate_patch(line, patch_id);
    let evaluator = evaluator_bytes();
    let mut candidate = Candidate {
        _dir: dir,
        source,
        fixture: staged.join("patch-fixture"),
        staged,
        scratch,
        review_dir,
        patch,
        policy,
        evaluator,
        binding: placeholder_binding(),
        reviewed: placeholder_ids(),
    };
    let binding = CampaignBinding::bind(&candidate.inputs()).unwrap();
    let (review, reviewed) = CampaignReview::prepare(&binding, &terms()).unwrap();
    review.write_to(&candidate.review_dir).unwrap();
    let intent = ForgeExecutorIntentV1 {
        schema: FORGE_EXECUTOR_INTENT_SCHEMA_V1.into(),
        request_id: binding.request_id().unwrap(),
        target_key: TARGET.into(),
        scope_namespace: NAMESPACE.into(),
        fixture_dir: "patch-fixture".into(),
        patch: candidate.patch.clone(),
    };
    std::fs::write(
        candidate.staged.join(FORGE_EXECUTOR_INTENT_FILE),
        serde_json::to_vec(&intent).unwrap(),
    )
    .unwrap();
    candidate.binding = binding;
    candidate.reviewed = reviewed;
    candidate
}

fn placeholder_binding() -> CampaignBinding {
    CampaignBinding {
        schema: CAMPAIGN_BINDING_SCHEMA_V1.into(),
        namespace: String::new(),
        target_key: String::new(),
        mission_contract_ref: String::new(),
        mission_attachment_id: String::new(),
        source_tree_digest: String::new(),
        fixture_digest: String::new(),
        patch_hash: String::new(),
        evaluator_id: String::new(),
        evaluator_digest: String::new(),
        dataset_partition: String::new(),
        dataset_digest: String::new(),
        policy_version: String::new(),
        policy_digest: String::new(),
        route_id: String::new(),
        route_digest: String::new(),
    }
}

fn placeholder_ids() -> ReviewedIds {
    ReviewedIds {
        case_id: stack_ids::VerificationCaseId::new("placeholder"),
        plan_id: stack_ids::CheckPlanId::new("placeholder"),
        approval_record_id: stack_ids::ApprovalRecordId::new("placeholder"),
    }
}

fn good() -> Candidate {
    prepare(GOOD_LINE, 0x8_01, policy())
}

fn admit(candidate: &Candidate, now: &str) -> Result<(), CampaignError> {
    admit_pre_effect(
        &candidate.review_dir,
        &candidate.reviewed,
        &candidate.inputs(),
        now,
    )
    .map(|_| ())
}

fn toolchain_bin() -> PathBuf {
    let rustc = std::env::var("RUSTC").unwrap_or_else(|_| "rustc".into());
    let output = std::process::Command::new(rustc)
        .args(["--print", "sysroot"])
        .output()
        .unwrap();
    assert!(output.status.success());
    PathBuf::from(String::from_utf8(output.stdout).unwrap().trim()).join("bin")
}

fn execute_once(candidate: &Candidate) -> std::process::Output {
    std::process::Command::new(env!("CARGO_BIN_EXE_forge-executor"))
        .env_clear()
        .env("PATH", "/usr/bin")
        .args([
            "--toolchain-bin".to_string(),
            toolchain_bin().display().to_string(),
            candidate.staged.display().to_string(),
            candidate.scratch.display().to_string(),
        ])
        .output()
        .unwrap()
}

// ── Shared real executions (run once per test process) ───────────────────

struct Executed {
    candidate: Candidate,
    exit_code: Option<i32>,
}

struct Runs {
    good: Executed,
    bad: Executed,
    noop: Executed,
    failed: Executed,
}

/// Pre-effect: persisted review read back, ids and reviewed-artifact bytes
/// recomputed, permit minted by the owners, nothing started in scratch. Only
/// then is the executor launched.
fn execute_admitted(candidate: Candidate, inject_drift_after_admission: bool) -> Executed {
    assert!(matches!(
        reopen_run_state(&candidate.scratch, &candidate.binding).unwrap(),
        CampaignRunState::NeverStarted
    ));
    let admission = admit_pre_effect(
        &candidate.review_dir,
        &candidate.reviewed,
        &candidate.inputs(),
        NOW,
    )
    .unwrap();
    assert_eq!(
        admission.request_id,
        candidate.binding.request_id().unwrap()
    );
    assert_eq!(admission.permit.case_id(), &candidate.reviewed.case_id);
    assert_eq!(admission.permit.plan_id(), &candidate.reviewed.plan_id);
    if inject_drift_after_admission {
        // The staged tree drifts after admission; the staged-intent check
        // catches it. The executor is still launched on purpose, to
        // materialise a real `failed` record for the reopen test.
        std::fs::remove_file(candidate.fixture().join("Cargo.toml")).unwrap();
        assert!(matches!(
            verify_staged_intent(&candidate.staged, &candidate.binding),
            Err(CampaignError::StagedIntentMismatch("fixture_digest"))
        ));
    } else {
        verify_staged_intent(&candidate.staged, &candidate.binding).unwrap();
    }
    let output = execute_once(&candidate);
    Executed {
        exit_code: output.status.code(),
        candidate,
    }
}

fn runs() -> &'static Runs {
    static RUNS: OnceLock<Runs> = OnceLock::new();
    RUNS.get_or_init(|| Runs {
        good: execute_admitted(prepare(GOOD_LINE, 0x8_01, policy()), false),
        bad: execute_admitted(prepare(BAD_LINE, 0x8_02, policy()), false),
        noop: execute_admitted(prepare(NOOP_LINE, 0x8_03, policy()), false),
        failed: execute_admitted(prepare(GOOD_LINE, 0x8_04, policy()), true),
    })
}

fn completed(
    executed: &Executed,
) -> (
    forge_pilot::forge_executor::ForgeExecutorResultV1,
    forge_pilot::forge_executor::ForgeExecutorEvidenceV1,
) {
    // Cold: the binding is read back from the persisted review, not memory.
    let review = CampaignReview::read_from(&executed.candidate.review_dir).unwrap();
    match reopen_run_state(&executed.candidate.scratch, &review.binding).unwrap() {
        CampaignRunState::Completed { result, evidence } => (result, *evidence),
        other => panic!("expected completed, got {other:?}"),
    }
}

fn open_stores(dir: &Path) -> (ForgeStore, MemoryStore) {
    (
        common::open_forge_store(dir),
        common::open_memory_store(dir),
    )
}

fn assert_no_promotion(forge: &ForgeStore) {
    let error = forge_engine::promote(forge, TARGET, &ForgeConfig::default()).unwrap_err();
    assert_eq!(error.kind(), "promotion_failed", "{error:?}");
    assert_eq!(forge.count_promotions().unwrap(), 0);
    assert!(forge.get_latest_promotion().unwrap().is_none());
}

// ── Positive qualification ───────────────────────────────────────────────

#[tokio::test]
async fn campaign_fixed_candidate_roundtrip() {
    let runs = runs();
    assert_eq!(runs.good.exit_code, Some(0));
    assert_eq!(runs.bad.exit_code, Some(0));

    let (good_result, good_evidence) = completed(&runs.good);
    let (bad_result, bad_evidence) = completed(&runs.bad);
    assert_eq!(verdict(&good_result), CampaignVerdict::Accepted);
    assert!(
        good_result.improvements.unwrap_or(0) >= 1,
        "{good_result:?}"
    );
    assert_eq!(good_result.regressions, Some(0));
    assert_eq!(verdict(&bad_result), CampaignVerdict::Rejected);
    assert!(bad_result.regressions.unwrap_or(0) >= 1, "{bad_result:?}");
    assert_ne!(good_evidence.run_id, bad_evidence.run_id);
    assert_ne!(good_evidence.patch_hash, bad_evidence.patch_hash);
    // Source identity: the engine's own source hash equals the bound digest.
    assert_eq!(
        good_evidence.source_hash,
        runs.good.candidate.binding.fixture_digest
    );
    assert_eq!(
        good_evidence.source_hash,
        runs.good.candidate.binding.source_tree_digest
    );

    let scratch_before = [
        tree(&runs.good.candidate.scratch),
        tree(&runs.bad.candidate.scratch),
    ];
    let review_before = tree(&runs.good.candidate.review_dir);

    // Export + import, then drop every handle.
    let stores = tempfile::tempdir().unwrap();
    {
        let (forge, memory) = open_stores(stores.path());
        for (executed, evidence) in [(&runs.good, &good_evidence), (&runs.bad, &bad_evidence)] {
            let imported =
                import_campaign_evidence(&executed.candidate.binding, evidence, &forge, &memory)
                    .await
                    .unwrap();
            assert_eq!(imported.import_result.status, "complete");
            assert!(!imported.import_result.was_duplicate);
        }
    }

    // COLD reopen: new handles, nothing carried over in memory.
    let (forge, memory) = open_stores(stores.path());
    for (executed, evidence, result) in [
        (&runs.good, &good_evidence, &good_result),
        (&runs.bad, &bad_evidence, &bad_result),
    ] {
        let reopened = forge_pilot::reopen_imported_run(&memory, NAMESPACE, &evidence.run_id, 50)
            .await
            .unwrap()
            .unwrap_or_else(|| panic!("imported run must reopen from the memory owner"));
        let diff = reopened.experiment_diff.as_ref().unwrap();
        assert_eq!(Some(diff.improvements), result.improvements);
        assert_eq!(Some(diff.regressions), result.regressions);
        verify_reopened_bundle(&executed.candidate.binding, &reopened).unwrap();
        // The owner never marks an imported candidate as promoted or, for the
        // rejected one, as eligible.
        assert!(!matches!(
            reopened.promotion_state,
            Some(PromotionState::Promoted { .. })
        ));
    }
    let bad_reopened =
        forge_pilot::reopen_imported_run(&memory, NAMESPACE, &bad_evidence.run_id, 50)
            .await
            .unwrap()
            .unwrap();
    assert!(!matches!(
        bad_reopened.promotion_state,
        Some(PromotionState::Eligible | PromotionState::Promoted { .. })
    ));
    // The bad candidate is preserved as evidence (not dropped) and the real
    // promote path refuses; nothing is promoted.
    assert_eq!(
        memory
            .query_projection_imports(Some(NAMESPACE), 10)
            .await
            .unwrap()
            .iter()
            .filter(|row| row.status == "complete")
            .count(),
        2
    );
    assert_no_promotion(&forge);

    // Reopen reconstructed state from disk only; nothing was re-run.
    assert_eq!(tree(&runs.good.candidate.scratch), scratch_before[0]);
    assert_eq!(tree(&runs.bad.candidate.scratch), scratch_before[1]);
    assert_eq!(tree(&runs.good.candidate.review_dir), review_before);
}

#[test]
fn reopen_reconstructs_completed_failed_unknown_and_never_started_without_replay() {
    let runs = runs();
    assert_eq!(runs.failed.exit_code, Some(1));
    let binding = &runs.failed.candidate.binding;
    let before = tree(&runs.failed.candidate.scratch);
    match reopen_run_state(&runs.failed.candidate.scratch, binding).unwrap() {
        CampaignRunState::Failed { error_kind } => {
            assert_eq!(error_kind, "unsupported_fixture");
        }
        other => panic!("expected failed, got {other:?}"),
    }
    assert_eq!(tree(&runs.failed.candidate.scratch), before);

    let dir = tempfile::tempdir().unwrap();
    // Never started.
    let never = dir.path().join("never");
    std::fs::create_dir_all(&never).unwrap();
    assert!(matches!(
        reopen_run_state(&never, binding).unwrap(),
        CampaignRunState::NeverStarted
    ));
    // Unknown: reserved but empty.
    let empty = dir.path().join("empty");
    std::fs::create_dir_all(&empty).unwrap();
    std::fs::File::create(empty.join(FORGE_EXECUTOR_RESULT_FILE)).unwrap();
    assert!(matches!(
        reopen_run_state(&empty, binding).unwrap(),
        CampaignRunState::Unknown(UnknownReason::ResultUnreadable)
    ));
    // Unknown: torn.
    let torn = dir.path().join("torn");
    std::fs::create_dir_all(&torn).unwrap();
    std::fs::write(
        torn.join(FORGE_EXECUTOR_RESULT_FILE),
        br#"{"schema":"forge-pilot.forge-executor-result/v2","status":"compl"#,
    )
    .unwrap();
    assert!(matches!(
        reopen_run_state(&torn, binding).unwrap(),
        CampaignRunState::Unknown(UnknownReason::ResultUnreadable)
    ));
    // Completed (good run) reopens intact.
    let (result, evidence) = completed(&runs.good);
    assert_eq!(verdict(&result), CampaignVerdict::Accepted);
    assert_eq!(
        evidence.request_id,
        runs.good.candidate.binding.request_id().unwrap()
    );
}

#[test]
fn run_state_of_another_campaign_is_refused_not_adopted() {
    let runs = runs();
    // A result produced for the good campaign must not reopen as the bad one.
    let error =
        reopen_run_state(&runs.good.candidate.scratch, &runs.bad.candidate.binding).unwrap_err();
    assert_eq!(error, CampaignError::ResultBindingMismatch("request_id"));
}

// ── Negative witnesses: bound identities ─────────────────────────────────

#[test]
fn control_unchanged_inputs_are_admitted() {
    let candidate = good();
    admit(&candidate, NOW).unwrap();
    candidate.binding.verify(&candidate.inputs()).unwrap();
    assert!(candidate
        .binding
        .reference()
        .unwrap()
        .starts_with("campaign-binding:"));
}

#[test]
fn changed_patch_refuses_before_any_effect() {
    let candidate = good();
    let other = candidate_patch(BAD_LINE, 0x8_01);
    let mut inputs = candidate.inputs();
    inputs.patch = &other;
    assert_eq!(
        candidate.binding.verify(&inputs).unwrap_err(),
        CampaignError::InputChanged("patch_hash")
    );
    assert_eq!(
        admit_pre_effect(&candidate.review_dir, &candidate.reviewed, &inputs, NOW).unwrap_err(),
        CampaignError::InputChanged("patch_hash")
    );
    // Owner-level: a permit admits exactly the reviewed execution input, never
    // a substituted patch.
    let admission = admit_pre_effect(
        &candidate.review_dir,
        &candidate.reviewed,
        &candidate.inputs(),
        NOW,
    )
    .unwrap();
    let substituted = CampaignBinding::bind(&inputs).unwrap();
    assert!(admission
        .permit
        .admits_input(&candidate.binding.execution_input().unwrap()));
    assert!(!admission
        .permit
        .admits_input(&substituted.execution_input().unwrap()));
    // A staged intent carrying the substituted patch is refused too.
    let intent_path = candidate.staged.join(FORGE_EXECUTOR_INTENT_FILE);
    let mut intent: ForgeExecutorIntentV1 =
        serde_json::from_slice(&std::fs::read(&intent_path).unwrap()).unwrap();
    intent.patch = other;
    std::fs::write(&intent_path, serde_json::to_vec(&intent).unwrap()).unwrap();
    assert_eq!(
        verify_staged_intent(&candidate.staged, &candidate.binding).unwrap_err(),
        CampaignError::StagedIntentMismatch("patch_hash")
    );
}

#[test]
fn staged_intent_identity_fields_are_all_checked() {
    let candidate = good();
    verify_staged_intent(&candidate.staged, &candidate.binding).unwrap();
    let intent_path = candidate.staged.join(FORGE_EXECUTOR_INTENT_FILE);
    let original: ForgeExecutorIntentV1 =
        serde_json::from_slice(&std::fs::read(&intent_path).unwrap()).unwrap();
    for (field, edit) in [
        (
            "request_id",
            Box::new(|i: &mut ForgeExecutorIntentV1| i.request_id = "campaign-binding:x".into())
                as Box<dyn Fn(&mut ForgeExecutorIntentV1)>,
        ),
        (
            "target_key",
            Box::new(|i| i.target_key = "other:target".into()),
        ),
        (
            "scope_namespace",
            Box::new(|i| i.scope_namespace = "other-namespace".into()),
        ),
    ] {
        let mut intent = original.clone();
        edit(&mut intent);
        std::fs::write(&intent_path, serde_json::to_vec(&intent).unwrap()).unwrap();
        assert_eq!(
            verify_staged_intent(&candidate.staged, &candidate.binding).unwrap_err(),
            CampaignError::StagedIntentMismatch(field)
        );
    }
}

#[test]
fn changed_source_refuses_before_any_effect() {
    let candidate = good();
    std::fs::write(
        candidate.source.join("src/lib.rs"),
        "pub fn add(a: i32, b: i32) -> i32 {\n    a * b\n}\n",
    )
    .unwrap();
    assert_eq!(
        admit(&candidate, NOW).unwrap_err(),
        CampaignError::InputChanged("source_tree_digest")
    );
}

#[test]
fn changed_staged_fixture_refuses_before_any_effect() {
    let candidate = good();
    std::fs::write(candidate.fixture().join("src/extra.rs"), "// drift\n").unwrap();
    assert_eq!(
        admit(&candidate, NOW).unwrap_err(),
        CampaignError::InputChanged("fixture_digest")
    );
}

#[test]
fn changed_evaluator_digest_refuses_before_any_effect() {
    let candidate = good();
    let mut tampered = candidate.evaluator.clone();
    tampered.push(0);
    let mut inputs = candidate.inputs();
    inputs.evaluator_bytes = &tampered;
    assert_eq!(
        admit_pre_effect(&candidate.review_dir, &candidate.reviewed, &inputs, NOW).unwrap_err(),
        CampaignError::InputChanged("evaluator_digest")
    );
    let mut renamed = candidate.inputs();
    renamed.evaluator_id = "forge-executor/other";
    assert_eq!(
        candidate.binding.verify(&renamed).unwrap_err(),
        CampaignError::InputChanged("evaluator_id")
    );
}

#[test]
fn changed_mission_ref_refuses_before_any_effect() {
    let candidate = good();
    let mut inputs = candidate.inputs();
    inputs.mission_contract_ref = OTHER_MISSION_REF;
    assert_eq!(
        admit_pre_effect(&candidate.review_dir, &candidate.reviewed, &inputs, NOW).unwrap_err(),
        CampaignError::InputChanged("mission_contract_ref")
    );
    let mut attachment = candidate.inputs();
    attachment.mission_attachment_id = "43";
    assert_eq!(
        candidate.binding.verify(&attachment).unwrap_err(),
        CampaignError::InputChanged("mission_attachment_id")
    );
    // Free text is not a mission reference.
    for bad in ["", "contract:abc", "mission-1", &MISSION_REF.to_uppercase()] {
        let mut inputs = candidate.inputs();
        inputs.mission_contract_ref = bad;
        assert_eq!(
            CampaignBinding::bind(&inputs).unwrap_err(),
            CampaignError::InvalidField("mission_contract_ref"),
            "{bad:?}"
        );
    }
    for bad in ["attachment-7", ""] {
        let mut inputs = candidate.inputs();
        inputs.mission_attachment_id = bad;
        assert_eq!(
            CampaignBinding::bind(&inputs).unwrap_err(),
            CampaignError::InvalidField("mission_attachment_id"),
            "{bad:?}"
        );
    }
}

#[test]
fn changed_dataset_policy_and_route_refuse_before_any_effect() {
    let candidate = good();
    let mut inputs = candidate.inputs();
    inputs.dataset_bytes = b"cargo-test:other\n";
    assert_eq!(
        candidate.binding.verify(&inputs).unwrap_err(),
        CampaignError::InputChanged("dataset_digest")
    );
    let mut inputs = candidate.inputs();
    inputs.dataset_partition = "patch-fixture/other";
    assert_eq!(
        candidate.binding.verify(&inputs).unwrap_err(),
        CampaignError::InputChanged("dataset_partition")
    );
    let mut loosened = candidate.policy.clone();
    loosened.blocked_promotions_when_degraded = false;
    let mut inputs = candidate.inputs();
    inputs.policy = &loosened;
    assert_eq!(
        candidate.binding.verify(&inputs).unwrap_err(),
        CampaignError::InputChanged("policy_digest")
    );
    let mut renumbered = candidate.policy.clone();
    renumbered.policy_version = "other-version".into();
    let mut inputs = candidate.inputs();
    inputs.policy = &renumbered;
    assert_eq!(
        candidate.binding.verify(&inputs).unwrap_err(),
        CampaignError::InputChanged("policy_version")
    );
    let mut inputs = candidate.inputs();
    inputs.route_descriptor = b"other route";
    assert_eq!(
        candidate.binding.verify(&inputs).unwrap_err(),
        CampaignError::InputChanged("route_digest")
    );
    let mut inputs = candidate.inputs();
    inputs.route_id = "other-route";
    assert_eq!(
        candidate.binding.verify(&inputs).unwrap_err(),
        CampaignError::InputChanged("route_id")
    );
}

#[test]
fn binding_with_foreign_schema_or_unknown_fields_refuses() {
    let candidate = good();
    let mut foreign = candidate.binding.clone();
    foreign.schema = "forge-pilot.campaign-binding/v0".into();
    assert_eq!(
        foreign.verify(&candidate.inputs()).unwrap_err(),
        CampaignError::SchemaMismatch
    );
    let mut value = serde_json::to_value(&candidate.binding).unwrap();
    value["extra"] = serde_json::json!("x");
    assert!(serde_json::from_value::<CampaignBinding>(value).is_err());
}

#[test]
fn binding_digest_is_deterministic_and_covers_every_field() {
    let candidate = good();
    let again = CampaignBinding::bind(&candidate.inputs()).unwrap();
    assert_eq!(again, candidate.binding);
    assert_eq!(again.digest().unwrap(), candidate.binding.digest().unwrap());
    let mut changed = candidate.binding.clone();
    changed.target_key = "other:target".into();
    assert_ne!(
        changed.digest().unwrap(),
        candidate.binding.digest().unwrap()
    );
    let mut changed = candidate.binding.clone();
    changed.patch_hash.push('0');
    assert_ne!(
        changed.reference().unwrap(),
        candidate.binding.reference().unwrap()
    );
}

#[test]
fn empty_and_noop_patches_are_refused_or_yield_no_gain() {
    let candidate = good();
    let mut empty = candidate_patch(GOOD_LINE, 0x8_05);
    empty.edits.clear();
    let mut inputs = candidate.inputs();
    inputs.patch = &empty;
    assert_eq!(
        CampaignBinding::bind(&inputs).unwrap_err(),
        CampaignError::EmptyPatch
    );
    let mut no_ops = candidate_patch(GOOD_LINE, 0x8_06);
    no_ops.edits[0].ops.clear();
    let mut inputs = candidate.inputs();
    inputs.patch = &no_ops;
    assert_eq!(
        CampaignBinding::bind(&inputs).unwrap_err(),
        CampaignError::EmptyPatch
    );
    assert_eq!(
        candidate.binding.verify(&inputs).unwrap_err(),
        CampaignError::EmptyPatch
    );

    // A syntactically non-empty patch that changes nothing executes to no
    // gain: not accepted, and nothing is promoted.
    let runs = runs();
    let (result, _evidence) = completed(&runs.noop);
    assert_eq!(result.improvements, Some(0));
    assert_eq!(result.regressions, Some(0));
    assert_eq!(verdict(&result), CampaignVerdict::NoGain);
    let stores = tempfile::tempdir().unwrap();
    let (forge, _memory) = open_stores(stores.path());
    assert_no_promotion(&forge);
}

#[test]
fn verdict_requires_executed_checks_and_no_regression() {
    let (good_result, _) = completed(&runs().good);
    assert_eq!(verdict(&good_result), CampaignVerdict::Accepted);
    let mut unexecuted = good_result.clone();
    unexecuted.candidate_checks_ran = Some(false);
    assert_eq!(verdict(&unexecuted), CampaignVerdict::Rejected);
    let mut regressed = good_result.clone();
    regressed.regressions = Some(1);
    assert_eq!(verdict(&regressed), CampaignVerdict::Rejected);
    let mut flat = good_result.clone();
    flat.improvements = Some(0);
    assert_eq!(verdict(&flat), CampaignVerdict::NoGain);
}

// ── Negative witnesses: namespace ────────────────────────────────────────

#[tokio::test]
async fn wrong_namespace_refuses_everywhere() {
    let candidate = good();
    let mut inputs = candidate.inputs();
    inputs.namespace = "other-namespace";
    assert_eq!(
        admit_pre_effect(&candidate.review_dir, &candidate.reviewed, &inputs, NOW).unwrap_err(),
        CampaignError::InputChanged("namespace")
    );
    let mut inputs = candidate.inputs();
    inputs.target_key = "other:target";
    assert_eq!(
        candidate.binding.verify(&inputs).unwrap_err(),
        CampaignError::InputChanged("target_key")
    );

    // Evidence from another namespace / target is not this campaign's.
    let runs = runs();
    let (_, evidence) = completed(&runs.good);
    let binding = &runs.good.candidate.binding;
    let mut foreign = evidence.clone();
    foreign.scope_namespace = "other-namespace".into();
    assert_eq!(
        verify_evidence(binding, &foreign).unwrap_err(),
        CampaignError::EvidenceBindingMismatch("scope_namespace")
    );
    let mut foreign = evidence.clone();
    foreign.target_key = "other:target".into();
    assert_eq!(
        verify_evidence(binding, &foreign).unwrap_err(),
        CampaignError::EvidenceBindingMismatch("target_key")
    );
    let mut foreign = evidence.clone();
    foreign.patch_hash = "0".repeat(64);
    assert_eq!(
        verify_evidence(binding, &foreign).unwrap_err(),
        CampaignError::EvidenceBindingMismatch("patch_hash")
    );
    let mut foreign = evidence.clone();
    foreign.source_hash = "0".repeat(64);
    assert_eq!(
        verify_evidence(binding, &foreign).unwrap_err(),
        CampaignError::EvidenceBindingMismatch("source_hash")
    );
    let mut foreign = evidence.clone();
    foreign.request_id = "campaign-binding:other".into();
    assert_eq!(
        verify_evidence(binding, &foreign).unwrap_err(),
        CampaignError::EvidenceBindingMismatch("request_id")
    );

    // Owner-level: the imported run is invisible from any other namespace.
    let stores = tempfile::tempdir().unwrap();
    let (forge, memory) = open_stores(stores.path());
    import_campaign_evidence(binding, &evidence, &forge, &memory)
        .await
        .unwrap();
    assert!(
        forge_pilot::reopen_imported_run(&memory, "other-namespace", &evidence.run_id, 50)
            .await
            .unwrap()
            .is_none()
    );
    assert!(
        forge_pilot::reopen_imported_run(&memory, NAMESPACE, &evidence.run_id, 50)
            .await
            .unwrap()
            .is_some()
    );
}

#[tokio::test]
async fn import_refuses_evidence_that_does_not_belong_to_the_campaign() {
    let runs = runs();
    let (_, bad_evidence) = completed(&runs.bad);
    let stores = tempfile::tempdir().unwrap();
    let (forge, memory) = open_stores(stores.path());
    // Bad run's evidence offered under the good campaign's binding.
    let error =
        import_campaign_evidence(&runs.good.candidate.binding, &bad_evidence, &forge, &memory)
            .await
            .unwrap_err();
    assert_eq!(error, CampaignError::EvidenceBindingMismatch("request_id"));
    assert!(memory
        .query_projection_imports(Some(NAMESPACE), 10)
        .await
        .unwrap()
        .is_empty());
}

// ── Negative witnesses: approval identity and authority ──────────────────

fn rewrite_review(candidate: &Candidate, edit: impl FnOnce(&mut CampaignReview)) {
    let mut review = CampaignReview::read_from(&candidate.review_dir).unwrap();
    edit(&mut review);
    std::fs::write(
        candidate.review_dir.join(CAMPAIGN_REVIEW_FILE),
        serde_json::to_vec(&review).unwrap(),
    )
    .unwrap();
}

#[test]
fn missing_or_unreadable_review_refuses_before_any_effect() {
    let candidate = good();
    std::fs::remove_file(candidate.review_dir.join(CAMPAIGN_REVIEW_FILE)).unwrap();
    assert!(matches!(
        admit(&candidate, NOW).unwrap_err(),
        CampaignError::ReviewUnreadable(_)
    ));
    std::fs::write(candidate.review_dir.join(CAMPAIGN_REVIEW_FILE), b"").unwrap();
    assert!(matches!(
        admit(&candidate, NOW).unwrap_err(),
        CampaignError::ReviewUnreadable(_)
    ));
    std::fs::write(
        candidate.review_dir.join(CAMPAIGN_REVIEW_FILE),
        b"{\"schema\":",
    )
    .unwrap();
    assert!(matches!(
        admit(&candidate, NOW).unwrap_err(),
        CampaignError::ReviewUnreadable(_)
    ));
}

#[test]
fn symlinked_or_non_regular_review_refuses() {
    let candidate = good();
    let path = candidate.review_dir.join(CAMPAIGN_REVIEW_FILE);
    let real = candidate.review_dir.join("real-review.json");
    std::fs::rename(&path, &real).unwrap();
    std::os::unix::fs::symlink(&real, &path).unwrap();
    assert!(matches!(
        admit(&candidate, NOW).unwrap_err(),
        CampaignError::ReviewUnreadable(_)
    ));
    std::fs::remove_file(&path).unwrap();
    std::fs::create_dir(&path).unwrap();
    assert!(matches!(
        admit(&candidate, NOW).unwrap_err(),
        CampaignError::ReviewUnreadable(_)
    ));
}

#[test]
fn review_is_never_overwritten_and_wrong_schema_is_refused() {
    let candidate = good();
    let review = CampaignReview::read_from(&candidate.review_dir).unwrap();
    assert_eq!(
        review.write_to(&candidate.review_dir).unwrap_err(),
        CampaignError::ReviewExists
    );
    rewrite_review(&candidate, |review| review.schema = "other/v1".into());
    assert!(matches!(
        admit(&candidate, NOW).unwrap_err(),
        CampaignError::ReviewUnreadable(_)
    ));
}

#[test]
fn substituted_approval_record_refuses_before_any_effect() {
    let candidate = good();
    // A different approval record (new id), otherwise exact for case and plan.
    rewrite_review(&candidate, |review| {
        let mut substitute = review.approval.clone();
        substitute.approval_record_id = stack_ids::ApprovalRecordId::generate();
        review.approval = substitute;
    });
    assert_eq!(
        admit(&candidate, NOW).unwrap_err(),
        CampaignError::ReviewIdentityMismatch("approval_record_id")
    );
}

#[test]
fn generated_ids_that_differ_from_reviewed_ids_refuse() {
    let candidate = good();
    let other = good();
    for (field, reviewed) in [
        (
            "case_id",
            ReviewedIds {
                case_id: other.reviewed.case_id.clone(),
                ..candidate.reviewed.clone()
            },
        ),
        (
            "plan_id",
            ReviewedIds {
                plan_id: other.reviewed.plan_id.clone(),
                ..candidate.reviewed.clone()
            },
        ),
        (
            "approval_record_id",
            ReviewedIds {
                approval_record_id: other.reviewed.approval_record_id.clone(),
                ..candidate.reviewed.clone()
            },
        ),
    ] {
        let error = admit_pre_effect(&candidate.review_dir, &reviewed, &candidate.inputs(), NOW)
            .unwrap_err();
        assert_eq!(error, CampaignError::ReviewIdentityMismatch(field));
    }
}

#[test]
fn approval_bound_to_other_case_or_plan_refuses() {
    let candidate = good();
    rewrite_review(&candidate, |review| {
        review.approval.case_id = Some(stack_ids::VerificationCaseId::generate());
    });
    assert_eq!(
        admit(&candidate, NOW).unwrap_err(),
        CampaignError::ReviewIdentityMismatch("approval.case_id")
    );
    let candidate = good();
    rewrite_review(&candidate, |review| {
        review.approval.plan_id = Some(stack_ids::CheckPlanId::generate());
    });
    assert_eq!(
        admit(&candidate, NOW).unwrap_err(),
        CampaignError::ReviewIdentityMismatch("approval.plan_id")
    );
    // The review's plan must be the reviewed plan, bound to the reviewed case.
    let candidate = good();
    rewrite_review(&candidate, |review| {
        review.plan.case_id = stack_ids::VerificationCaseId::generate();
    });
    assert_eq!(
        admit(&candidate, NOW).unwrap_err(),
        CampaignError::ReviewIdentityMismatch("plan_id")
    );
}

#[test]
fn missing_or_substituted_reviewed_artifact_refuses() {
    for refs in [
        Vec::<String>::new(),
        vec!["free text: reviewed".to_string()],
        vec![format!("campaign-binding:{}", "0".repeat(64))],
    ] {
        let candidate = good();
        rewrite_review(&candidate, |review| {
            review.approval.reviewed_artifact_refs = refs
        });
        assert_eq!(
            admit(&candidate, NOW).unwrap_err(),
            CampaignError::ApprovalNotBound
        );
    }
    // Exact, not "contains": the right reference plus an extra one is refused.
    let candidate = good();
    let reference = candidate.binding.reference().unwrap();
    rewrite_review(&candidate, |review| {
        review.approval.reviewed_artifact_refs = vec![reference.clone(), "extra".into()];
    });
    assert_eq!(
        admit(&candidate, NOW).unwrap_err(),
        CampaignError::ApprovalNotBound
    );
}

#[test]
fn review_plan_input_must_be_the_binding_execution_input() {
    let candidate = good();
    rewrite_review(&candidate, |review| {
        review.plan.input = serde_json::json!({"schema_version": "other"});
    });
    assert_eq!(
        admit(&candidate, NOW).unwrap_err(),
        CampaignError::ReviewIdentityMismatch("plan.input")
    );
}

#[test]
fn stale_approval_is_refused_by_the_owner_at_consumption_time() {
    let candidate = good();
    // Control: valid at the consumption instant.
    admit(&candidate, NOW).unwrap();
    let review = CampaignReview::read_from(&candidate.review_dir).unwrap();
    assert!(verification_policy::approval_matches(
        &review.approval,
        &review.case,
        &review.plan,
        NOW
    ));
    // Expired between case opening and consumption.
    assert!(!verification_policy::approval_matches(
        &review.approval,
        &review.case,
        &review.plan,
        STALE_NOW
    ));
    assert_eq!(
        admit(&candidate, STALE_NOW).unwrap_err(),
        CampaignError::ApprovalRejected
    );
    // Not yet approved.
    assert_eq!(
        admit(&candidate, "2026-03-22T00:00:00Z").unwrap_err(),
        CampaignError::ApprovalRejected
    );
    // An approval without an expiry is no approval at all.
    let candidate = good();
    rewrite_review(&candidate, |review| review.approval.scope.expires_at = None);
    assert_eq!(
        admit(&candidate, NOW).unwrap_err(),
        CampaignError::ApprovalRejected
    );
}

#[test]
fn approval_scope_must_match_namespace_target_and_method() {
    for edit in [
        (|a: &mut ApprovalRecord| a.scope.namespace = "other-namespace".into())
            as fn(&mut ApprovalRecord),
        |a| a.scope.target_key = Some("other:target".into()),
        |a| a.scope.method = Some(verification_control::CheckMethod::ConservativeOracle),
        |a| a.scope.promotion_class = Some(verification_control::PromotionClass::P1),
    ] {
        let candidate = good();
        rewrite_review(&candidate, |review| edit(&mut review.approval));
        assert_eq!(
            admit(&candidate, NOW).unwrap_err(),
            CampaignError::ApprovalRejected
        );
    }
}

#[test]
fn approval_for_another_policy_version_refuses() {
    let candidate = good();
    rewrite_review(&candidate, |review| {
        review.approval.policy_version = "other-policy".into();
    });
    assert_eq!(
        admit(&candidate, NOW).unwrap_err(),
        CampaignError::ReviewIdentityMismatch("approval.policy_version")
    );
}

#[test]
fn policy_not_in_force_refuses_even_with_a_valid_approval() {
    let mut expired = policy();
    expired.effective_to = Some("2026-03-24T12:00:00Z".into());
    let candidate = prepare(GOOD_LINE, 0x8_01, expired);
    assert_eq!(
        admit(&candidate, NOW).unwrap_err(),
        CampaignError::PolicyUnavailable(NOW.into())
    );
}

#[test]
fn owner_denies_the_permit_when_policy_denies_the_method_or_requires_human_review() {
    use verification_policy::{ApprovalRequirement, AutonomyCeiling};
    // Method denied by the policy owner.
    let mut denied = policy();
    for rule in &mut denied.method_rules {
        if rule.method == verification_control::CheckMethod::PairedPatch {
            rule.allowed = false;
        }
    }
    let candidate = prepare(GOOD_LINE, 0x8_01, denied);
    assert_eq!(
        admit(&candidate, NOW).unwrap_err(),
        CampaignError::PermitRefused("method_denied")
    );
    // Human review for paired patch is owned by the native Forge lane: no
    // static approval record, however well formed, mints a permit here.
    let mut review_required = policy();
    for rule in &mut review_required.method_rules {
        if rule.method == verification_control::CheckMethod::PairedPatch {
            rule.approval_requirement = ApprovalRequirement::HumanReview;
        }
    }
    let candidate = prepare(GOOD_LINE, 0x8_01, review_required);
    assert_eq!(
        admit(&candidate, NOW).unwrap_err(),
        CampaignError::PermitRefused("approval_required")
    );
    // Autonomy ceiling below promotion-eligible.
    let mut capped = policy();
    capped.autonomy_ceiling = AutonomyCeiling::AdvisoryOnly;
    let candidate = prepare(GOOD_LINE, 0x8_01, capped);
    assert_eq!(
        admit(&candidate, NOW).unwrap_err(),
        CampaignError::PermitRefused("autonomy_denied")
    );
}

// ── Negative witnesses: evidence ─────────────────────────────────────────

#[tokio::test]
async fn duplicate_import_is_idempotent_and_not_double_counted() {
    let runs = runs();
    let (_, evidence) = completed(&runs.good);
    let binding = &runs.good.candidate.binding;
    let stores = tempfile::tempdir().unwrap();
    let (forge, memory) = open_stores(stores.path());
    let first = import_campaign_evidence(binding, &evidence, &forge, &memory)
        .await
        .unwrap();
    assert_eq!(first.import_result.status, "complete");
    let rows = |memory: &MemoryStore| {
        let memory = memory.clone();
        async move {
            memory
                .query_projection_imports(Some(NAMESPACE), 50)
                .await
                .unwrap()
                .iter()
                .filter(|row| row.status == "complete")
                .count()
        }
    };
    assert_eq!(rows(&memory).await, 1);
    let second = import_campaign_evidence(binding, &evidence, &forge, &memory)
        .await
        .unwrap();
    assert!(
        second.import_result.was_duplicate,
        "{:?}",
        second.import_result
    );
    assert_eq!(second.import_result.status, "already_imported");
    assert_eq!(
        rows(&memory).await,
        1,
        "duplicate import was double counted"
    );
    assert_no_promotion(&forge);
}

#[tokio::test]
async fn missing_evidence_yields_unknown_and_no_fabricated_support() {
    let runs = runs();
    let dir = tempfile::tempdir().unwrap();
    let copy = dir.path().join("scratch");
    copy_tree(&runs.good.candidate.scratch, &copy);
    assert!(copy.join(FORGE_EXECUTOR_EVIDENCE_FILE).is_file());
    std::fs::remove_file(copy.join(FORGE_EXECUTOR_EVIDENCE_FILE)).unwrap();
    assert!(matches!(
        reopen_run_state(&copy, &runs.good.candidate.binding).unwrap(),
        CampaignRunState::Unknown(UnknownReason::EvidenceMissing)
    ));
    // Unreadable (empty) evidence is also unknown, never completed.
    std::fs::File::create(copy.join(FORGE_EXECUTOR_EVIDENCE_FILE)).unwrap();
    assert!(matches!(
        reopen_run_state(&copy, &runs.good.candidate.binding).unwrap(),
        CampaignRunState::Unknown(UnknownReason::EvidenceMissing)
    ));
    // Evidence bound to another campaign is refused, not adopted.
    let other = dir.path().join("other");
    copy_tree(&runs.bad.candidate.scratch, &other);
    std::fs::copy(
        runs.good
            .candidate
            .scratch
            .join(FORGE_EXECUTOR_EVIDENCE_FILE),
        other.join(FORGE_EXECUTOR_EVIDENCE_FILE),
    )
    .unwrap();
    assert!(matches!(
        reopen_run_state(&other, &runs.bad.candidate.binding),
        Err(CampaignError::ResultBindingMismatch(_))
    ));

    // Nothing was imported and the owners hold no support or promotion.
    let stores = tempfile::tempdir().unwrap();
    let (forge, memory) = open_stores(stores.path());
    assert!(memory
        .query_projection_imports(Some(NAMESPACE), 10)
        .await
        .unwrap()
        .is_empty());
    assert!(
        forge_pilot::reopen_imported_run(&memory, NAMESPACE, "any-run", 50)
            .await
            .unwrap()
            .is_none()
    );
    assert_no_promotion(&forge);
}

#[tokio::test]
async fn reopened_bundle_of_another_campaign_is_not_this_campaigns_evidence() {
    let runs = runs();
    let (_, evidence) = completed(&runs.good);
    let stores = tempfile::tempdir().unwrap();
    let (forge, memory) = open_stores(stores.path());
    import_campaign_evidence(&runs.good.candidate.binding, &evidence, &forge, &memory)
        .await
        .unwrap();
    let reopened = forge_pilot::reopen_imported_run(&memory, NAMESPACE, &evidence.run_id, 50)
        .await
        .unwrap()
        .unwrap();
    verify_reopened_bundle(&runs.good.candidate.binding, &reopened).unwrap();
    // Same bundle presented under the bad campaign's binding.
    assert_eq!(
        verify_reopened_bundle(&runs.bad.candidate.binding, &reopened).unwrap_err(),
        CampaignError::EvidenceBindingMismatch("bundle patch_hash")
    );
    // Same patch hash but a different binding reference (other mission).
    let mut rebound = runs.good.candidate.binding.clone();
    rebound.mission_contract_ref = OTHER_MISSION_REF.into();
    assert_eq!(
        verify_reopened_bundle(&rebound, &reopened).unwrap_err(),
        CampaignError::EvidenceBindingMismatch("binding reference")
    );
}

#[test]
fn permit_must_carry_the_reviewed_identity_and_input() {
    let candidate = good();
    let other = good();
    let admission = admit_pre_effect(
        &candidate.review_dir,
        &candidate.reviewed,
        &candidate.inputs(),
        NOW,
    )
    .unwrap();
    verify_permit(&admission.permit, &candidate.reviewed, &candidate.binding).unwrap();
    // A permit minted for another case/plan is not this campaign's permit.
    assert_eq!(
        verify_permit(&admission.permit, &other.reviewed, &candidate.binding).unwrap_err(),
        CampaignError::PermitMismatch("case_id")
    );
    let swapped_plan = ReviewedIds {
        plan_id: other.reviewed.plan_id.clone(),
        ..candidate.reviewed.clone()
    };
    assert_eq!(
        verify_permit(&admission.permit, &swapped_plan, &candidate.binding).unwrap_err(),
        CampaignError::PermitMismatch("plan_id")
    );
    for (what, edit) in [
        (
            "namespace",
            Box::new(|b: &mut CampaignBinding| b.namespace = "other-namespace".into())
                as Box<dyn Fn(&mut CampaignBinding)>,
        ),
        ("target", Box::new(|b| b.target_key = "other:target".into())),
    ] {
        let mut foreign = candidate.binding.clone();
        edit(&mut foreign);
        assert_eq!(
            verify_permit(&admission.permit, &candidate.reviewed, &foreign).unwrap_err(),
            CampaignError::PermitMismatch("scope"),
            "{what}"
        );
    }
    let mut substituted = candidate.binding.clone();
    substituted.patch_hash = "0".repeat(64);
    assert_eq!(
        verify_permit(&admission.permit, &candidate.reviewed, &substituted).unwrap_err(),
        CampaignError::PermitMismatch("execution_input")
    );
}

#[test]
fn non_regular_source_entries_are_refused_not_skipped() {
    let candidate = good();
    std::os::unix::fs::symlink("/etc/hostname", candidate.fixture().join("src/link.rs")).unwrap();
    assert!(matches!(
        forge_pilot::campaign::tree_digest(&candidate.fixture()),
        Err(CampaignError::Io(_))
    ));
    assert!(matches!(
        admit(&candidate, NOW).unwrap_err(),
        CampaignError::Io(_)
    ));
}

#[test]
fn permit_for_another_method_is_not_this_campaigns_permit() {
    use verification_control::{
        CaseRegion, CheckMethod, CheckPlan, PromotionClass, ReversibilityClass, VerificationCase,
        VerificationCaseClass,
    };
    let candidate = good();
    // Same namespace, target and exact input, but a different verification
    // method; the owner issues it, the adapter must still refuse it.
    let case = VerificationCase::new(
        VerificationCaseClass::ThinExport,
        CaseRegion {
            namespace: NAMESPACE.into(),
            scope_key: None,
            target_key: TARGET.into(),
            region_id: None,
            region_digest_id: None,
            claim_version_id: None,
            as_of_recorded_at: None,
        },
        stack_ids::TraceCtx::generate(),
        stack_ids::AttemptId::generate(),
        OPENED_AT,
        false,
        false,
    );
    let plan = CheckPlan::new(
        case.case_id.clone(),
        CheckMethod::ConservativeOracle,
        vec!["kernel_oracle".into()],
        PromotionClass::P2,
        ReversibilityClass::ReversibleScoped,
        true,
        false,
        false,
        "other method",
        candidate.binding.execution_input().unwrap(),
    );
    let decision = verification_policy::evaluate_policy(&policy(), &case, &plan, &[], false, false);
    let permit = decision.issue_execution_permit(&case, &plan, &[]).unwrap();
    let ids = ReviewedIds {
        case_id: case.case_id.clone(),
        plan_id: plan.plan_id.clone(),
        approval_record_id: candidate.reviewed.approval_record_id.clone(),
    };
    assert_eq!(
        verify_permit(&permit, &ids, &candidate.binding).unwrap_err(),
        CampaignError::PermitMismatch("scope")
    );
}

#[test]
fn result_of_another_namespace_or_target_with_the_right_request_id_is_refused() {
    let runs = runs();
    let binding = &runs.failed.candidate.binding;
    let request_id = binding.request_id().unwrap();
    let dir = tempfile::tempdir().unwrap();
    for (field, namespace, target) in [
        ("scope_namespace", "other-namespace", TARGET),
        ("target_key", NAMESPACE, "other:target"),
    ] {
        let scratch = dir.path().join(field);
        std::fs::create_dir_all(&scratch).unwrap();
        let record = serde_json::json!({
            "schema": forge_pilot::forge_executor::FORGE_EXECUTOR_RESULT_SCHEMA_V1,
            "request_id": request_id,
            "target_key": target,
            "scope_namespace": namespace,
            "status": "failed",
            "run_id": null,
            "improvements": null,
            "regressions": null,
            "baseline_checks_ran": null,
            "candidate_checks_ran": null,
            "error_kind": "unsupported_fixture",
        });
        std::fs::write(
            scratch.join(FORGE_EXECUTOR_RESULT_FILE),
            serde_json::to_vec(&record).unwrap(),
        )
        .unwrap();
        assert_eq!(
            reopen_run_state(&scratch, binding).unwrap_err(),
            CampaignError::ResultBindingMismatch(field)
        );
    }
}
