//! R10 thin, versioned campaign adapter.
//!
//! The adapter is **not** an authority, an evidence store or a schema owner.
//! It only *binds* the identities of one fixed candidate campaign — mission
//! contract reference, source tree, fixture, patch, evaluator, dataset
//! partition, policy and route — into one closed, deterministic value
//! ([`CampaignBinding`]) and carries that value through the owners that
//! already exist:
//!
//! - `verification-policy`: the binding reference is the exact
//!   `reviewed_artifact_refs` of the [`ApprovalRecord`]; the execution permit
//!   is minted only by `evaluate_policy` → `issue_execution_permit`;
//! - `forge_executor`: the binding reference is the executor `request_id`, so
//!   it is echoed by the result record, the evidence record and (through the
//!   existing bundle builder's plan description) the canonical bundle;
//! - `export`: canonical V3 export/import and reopen, unchanged.
//!
//! Nothing here persists campaign truth. [`CampaignReview`] is the *prepared
//! case/plan/approval* file a reviewer reads before consumption; it contains
//! only existing owner types and is never read back as evidence.
//!
//! Mission contracts are owned by Ares: only the opaque `contract:<64hex>`
//! reference and the kanban attachment id are carried and compared here.

use std::collections::BTreeMap;
use std::io::Write;
use std::path::{Path, PathBuf};

use forge_engine::{ExperimentEvidenceBundle, StructuredPatch};
use serde::{Deserialize, Serialize};
use stack_ids::{ApprovalRecordId, AttemptId, CheckPlanId, ScopeKey, TraceCtx, VerificationCaseId};
use verification_control::{
    CaseRegion, CheckMethod, CheckPlan, PromotionClass, ReversibilityClass, VerificationCase,
    VerificationCaseClass,
};
use verification_policy::{
    approval_matches, evaluate_policy, policy_as_of, ApprovalRecord, ApprovalScope,
    ExecutionPermit, PolicySnapshot,
};

use crate::forge_executor::{
    load_intent, read_evidence, read_result, EvidenceReadError, ForgeExecutorEvidenceV1,
    ForgeExecutorResultV1, ResultReadback, FORGE_EXECUTOR_RESULT_FILE,
};

/// Exact schema identifier of [`CampaignBinding`].
pub const CAMPAIGN_BINDING_SCHEMA_V1: &str = "forge-pilot.campaign-binding/v1";
/// Exact schema identifier of [`CampaignReview`].
pub const CAMPAIGN_REVIEW_SCHEMA_V1: &str = "forge-pilot.campaign-review/v1";
/// File name of the persisted review inside a review directory.
pub const CAMPAIGN_REVIEW_FILE: &str = "campaign-review.json";
/// Prefix of the binding reference carried in approvals, executor request ids
/// and canonical bundles.
pub const CAMPAIGN_BINDING_REF_PREFIX: &str = "campaign-binding:";
/// Upper bound on a review file the adapter will parse.
pub const MAX_REVIEW_BYTES: u64 = 1024 * 1024;

const CHECK_NAMES: [&str; 3] = ["fmt", "clippy", "test"];
const EXECUTION_INPUT_SCHEMA: &str = "campaign_execution_input_v1";

/// Typed refusals. Every variant is decided before an effect unless noted.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum CampaignError {
    #[error("campaign field `{0}` is empty or malformed")]
    InvalidField(&'static str),
    #[error("campaign binding schema is not {CAMPAIGN_BINDING_SCHEMA_V1}")]
    SchemaMismatch,
    #[error("campaign input changed since binding: {0}")]
    InputChanged(&'static str),
    #[error("the patch has no effective edit")]
    EmptyPatch,
    #[error("input unreadable: {0}")]
    Io(String),
    #[error("review file is missing, not a regular file, oversize or malformed: {0}")]
    ReviewUnreadable(String),
    #[error("review file already exists; reviews are never overwritten")]
    ReviewExists,
    #[error("persisted review identity differs from the reviewed identity: {0}")]
    ReviewIdentityMismatch(&'static str),
    #[error("approval does not carry exactly the binding reference as reviewed artifact")]
    ApprovalNotBound,
    #[error("approval does not cover the case, plan and scope at the consumption instant")]
    ApprovalRejected,
    #[error("no unambiguous valid policy applies at {0}")]
    PolicyUnavailable(String),
    #[error("owner refused to issue an execution permit: {0}")]
    PermitRefused(&'static str),
    #[error("issued permit differs from the reviewed identity: {0}")]
    PermitMismatch(&'static str),
    #[error("staged intent differs from the reviewed campaign: {0}")]
    StagedIntentMismatch(&'static str),
    #[error("result or evidence does not belong to this campaign: {0}")]
    ResultBindingMismatch(&'static str),
    #[error("evidence does not belong to this campaign: {0}")]
    EvidenceBindingMismatch(&'static str),
    #[error("owner error: {0}")]
    Owner(String),
}

/// Actual inputs a binding is built from and re-verified against at use time.
#[derive(Debug, Clone)]
pub struct CampaignInputs<'a> {
    pub namespace: &'a str,
    pub target_key: &'a str,
    /// Opaque `contract:<64hex>` reference owned by Ares.
    pub mission_contract_ref: &'a str,
    /// Opaque kanban attachment id the contract was attached under.
    pub mission_attachment_id: &'a str,
    /// Frozen origin of the source tree the patch applies to.
    pub source_root: &'a Path,
    /// The staged fixture the executor will actually run.
    pub fixture_root: &'a Path,
    pub patch: &'a StructuredPatch,
    pub evaluator_id: &'a str,
    /// The evaluator's own bytes (for the native lane: the executor binary).
    pub evaluator_bytes: &'a [u8],
    pub dataset_partition: &'a str,
    pub dataset_bytes: &'a [u8],
    pub policy: &'a PolicySnapshot,
    pub route_id: &'a str,
    pub route_descriptor: &'a [u8],
}

/// The closed, versioned identity set of one campaign candidate. Plain data:
/// it grants nothing and is only meaningful next to the owners that carry it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CampaignBinding {
    pub schema: String,
    pub namespace: String,
    pub target_key: String,
    pub mission_contract_ref: String,
    pub mission_attachment_id: String,
    pub source_tree_digest: String,
    pub fixture_digest: String,
    pub patch_hash: String,
    pub evaluator_id: String,
    pub evaluator_digest: String,
    pub dataset_partition: String,
    pub dataset_digest: String,
    pub policy_version: String,
    pub policy_digest: String,
    pub route_id: String,
    pub route_digest: String,
}

impl CampaignBinding {
    /// Build the binding from the actual inputs.
    pub fn bind(inputs: &CampaignInputs<'_>) -> Result<Self, CampaignError> {
        check_inputs(inputs)?;
        let source_tree_digest = tree_digest(inputs.source_root)?;
        let fixture_digest = tree_digest(inputs.fixture_root)?;
        Ok(Self {
            schema: CAMPAIGN_BINDING_SCHEMA_V1.into(),
            namespace: inputs.namespace.into(),
            target_key: inputs.target_key.into(),
            mission_contract_ref: inputs.mission_contract_ref.into(),
            mission_attachment_id: inputs.mission_attachment_id.into(),
            source_tree_digest,
            fixture_digest,
            patch_hash: patch_hash(inputs.patch)?,
            evaluator_id: inputs.evaluator_id.into(),
            evaluator_digest: blake3_hex(inputs.evaluator_bytes),
            dataset_partition: inputs.dataset_partition.into(),
            dataset_digest: blake3_hex(inputs.dataset_bytes),
            policy_version: inputs.policy.policy_version.clone(),
            policy_digest: policy_digest(inputs.policy)?,
            route_id: inputs.route_id.into(),
            route_digest: blake3_hex(inputs.route_descriptor),
        })
    }

    /// Recompute every digest from the actual inputs at use time; refuse on
    /// the first mismatch.
    pub fn verify(&self, inputs: &CampaignInputs<'_>) -> Result<(), CampaignError> {
        if self.schema != CAMPAIGN_BINDING_SCHEMA_V1 {
            return Err(CampaignError::SchemaMismatch);
        }
        check_inputs(inputs)?;
        if self.namespace != inputs.namespace {
            return Err(CampaignError::InputChanged("namespace"));
        }
        if self.target_key != inputs.target_key {
            return Err(CampaignError::InputChanged("target_key"));
        }
        if self.mission_contract_ref != inputs.mission_contract_ref {
            return Err(CampaignError::InputChanged("mission_contract_ref"));
        }
        if self.mission_attachment_id != inputs.mission_attachment_id {
            return Err(CampaignError::InputChanged("mission_attachment_id"));
        }
        if self.source_tree_digest != tree_digest(inputs.source_root)? {
            return Err(CampaignError::InputChanged("source_tree_digest"));
        }
        if self.fixture_digest != tree_digest(inputs.fixture_root)? {
            return Err(CampaignError::InputChanged("fixture_digest"));
        }
        if self.patch_hash != patch_hash(inputs.patch)? {
            return Err(CampaignError::InputChanged("patch_hash"));
        }
        if self.evaluator_id != inputs.evaluator_id {
            return Err(CampaignError::InputChanged("evaluator_id"));
        }
        if self.evaluator_digest != blake3_hex(inputs.evaluator_bytes) {
            return Err(CampaignError::InputChanged("evaluator_digest"));
        }
        if self.dataset_partition != inputs.dataset_partition {
            return Err(CampaignError::InputChanged("dataset_partition"));
        }
        if self.dataset_digest != blake3_hex(inputs.dataset_bytes) {
            return Err(CampaignError::InputChanged("dataset_digest"));
        }
        if self.policy_version != inputs.policy.policy_version {
            return Err(CampaignError::InputChanged("policy_version"));
        }
        if self.policy_digest != policy_digest(inputs.policy)? {
            return Err(CampaignError::InputChanged("policy_digest"));
        }
        if self.route_id != inputs.route_id {
            return Err(CampaignError::InputChanged("route_id"));
        }
        if self.route_digest != blake3_hex(inputs.route_descriptor) {
            return Err(CampaignError::InputChanged("route_digest"));
        }
        Ok(())
    }

    /// Deterministic digest of the closed binding (struct field order).
    pub fn digest(&self) -> Result<String, CampaignError> {
        let bytes =
            serde_json::to_vec(self).map_err(|error| CampaignError::Owner(error.to_string()))?;
        Ok(blake3_hex(&bytes))
    }

    /// The exact reference carried as `reviewed_artifact_refs`, executor
    /// `request_id` and bundle plan description.
    pub fn reference(&self) -> Result<String, CampaignError> {
        Ok(format!("{CAMPAIGN_BINDING_REF_PREFIX}{}", self.digest()?))
    }

    /// Executor request id for this campaign: exactly the binding reference.
    pub fn request_id(&self) -> Result<String, CampaignError> {
        self.reference()
    }

    /// Owner-admitted execution input for the campaign plan. A permit admits
    /// exactly this value, never only a plan id.
    pub fn execution_input(&self) -> Result<serde_json::Value, CampaignError> {
        Ok(serde_json::json!({
            "schema_version": EXECUTION_INPUT_SCHEMA,
            "binding_ref": self.reference()?,
            "patch_hash": self.patch_hash,
            "source_tree_digest": self.source_tree_digest,
            "fixture_digest": self.fixture_digest,
            "evaluator_digest": self.evaluator_digest,
        }))
    }
}

fn check_inputs(inputs: &CampaignInputs<'_>) -> Result<(), CampaignError> {
    for (name, value) in [
        ("namespace", inputs.namespace),
        ("target_key", inputs.target_key),
        ("evaluator_id", inputs.evaluator_id),
        ("dataset_partition", inputs.dataset_partition),
        ("route_id", inputs.route_id),
    ] {
        if value.trim().is_empty() {
            return Err(CampaignError::InvalidField(name));
        }
    }
    if !is_contract_ref(inputs.mission_contract_ref) {
        return Err(CampaignError::InvalidField("mission_contract_ref"));
    }
    if inputs.mission_attachment_id.is_empty()
        || !inputs
            .mission_attachment_id
            .bytes()
            .all(|byte| byte.is_ascii_digit())
    {
        return Err(CampaignError::InvalidField("mission_attachment_id"));
    }
    if inputs.policy.policy_version.trim().is_empty() {
        return Err(CampaignError::InvalidField("policy_version"));
    }
    if inputs.evaluator_bytes.is_empty() {
        return Err(CampaignError::InvalidField("evaluator_bytes"));
    }
    if inputs.dataset_bytes.is_empty() {
        return Err(CampaignError::InvalidField("dataset_bytes"));
    }
    if inputs.route_descriptor.is_empty() {
        return Err(CampaignError::InvalidField("route_descriptor"));
    }
    if inputs.patch.edits.is_empty() || inputs.patch.edits.iter().any(|edit| edit.ops.is_empty()) {
        return Err(CampaignError::EmptyPatch);
    }
    Ok(())
}

/// `contract:` followed by exactly 64 lowercase hex characters.
fn is_contract_ref(value: &str) -> bool {
    value.strip_prefix("contract:").is_some_and(|hex| {
        hex.len() == 64
            && hex
                .bytes()
                .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
    })
}

fn blake3_hex(bytes: &[u8]) -> String {
    blake3::hash(bytes).to_hex().to_string()
}

/// Same identity the Forge engine records as `patch_hash`: blake3 of the
/// serialized structured patch. Cross-checked against engine evidence.
pub fn patch_hash(patch: &StructuredPatch) -> Result<String, CampaignError> {
    let bytes =
        serde_json::to_vec(patch).map_err(|error| CampaignError::Owner(error.to_string()))?;
    Ok(blake3_hex(&bytes))
}

fn policy_digest(policy: &PolicySnapshot) -> Result<String, CampaignError> {
    let bytes =
        serde_json::to_vec(policy).map_err(|error| CampaignError::Owner(error.to_string()))?;
    Ok(blake3_hex(&bytes))
}

/// Strict content identity of a frozen regular-file tree, byte-compatible with
/// the Forge engine's `source_hash` (so an executor's `source_hash` for a
/// fixture equals this digest of that fixture). Symlinks and special files are
/// refused, never skipped.
pub fn tree_digest(root: &Path) -> Result<String, CampaignError> {
    let io = |error: std::io::Error| CampaignError::Io(error.to_string());
    if !root.is_dir() {
        return Err(CampaignError::Io(format!(
            "{} is not a directory",
            root.display()
        )));
    }
    // Ordered by `PathBuf` (component-wise), exactly as the engine orders.
    let mut files = BTreeMap::new();
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        for entry in std::fs::read_dir(&dir).map_err(io)? {
            let path = entry.map_err(io)?.path();
            let kind = std::fs::symlink_metadata(&path).map_err(io)?.file_type();
            if kind.is_dir() {
                stack.push(path);
            } else if kind.is_file() {
                let relative = path
                    .strip_prefix(root)
                    .map_err(|error| CampaignError::Io(error.to_string()))?
                    .to_path_buf();
                files.insert(relative, path);
            } else {
                return Err(CampaignError::Io("non-regular source entry refused".into()));
            }
        }
    }
    let mut hasher = blake3::Hasher::new();
    for (relative, path) in files {
        let name = relative
            .to_str()
            .ok_or_else(|| CampaignError::Io("non-UTF8 source path refused".into()))?;
        let bytes = std::fs::read(&path).map_err(io)?;
        hasher.update(&(name.len() as u64).to_le_bytes());
        hasher.update(name.as_bytes());
        hasher.update(&(bytes.len() as u64).to_le_bytes());
        hasher.update(&bytes);
    }
    Ok(hasher.finalize().to_hex().to_string())
}

/// Identities the reviewer approved. Generated ids found later must equal
/// these exactly.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReviewedIds {
    pub case_id: VerificationCaseId,
    pub plan_id: CheckPlanId,
    pub approval_record_id: ApprovalRecordId,
}

/// Terms of the human approval a review is prepared with.
#[derive(Debug, Clone)]
pub struct ApprovalTerms<'a> {
    pub opened_at: &'a str,
    pub approver: &'a str,
    pub approved_at: &'a str,
    pub expires_at: &'a str,
    pub rationale: &'a str,
}

/// Prepared case, plan and approval persisted for review and consumption.
/// Existing owner types only; never an evidence record.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CampaignReview {
    pub schema: String,
    pub binding: CampaignBinding,
    pub case: VerificationCase,
    pub plan: CheckPlan,
    pub approval: ApprovalRecord,
}

impl CampaignReview {
    /// Prepare the case, plan and approval for `binding` through the
    /// existing constructors. Returns the ids the reviewer must read back.
    pub fn prepare(
        binding: &CampaignBinding,
        terms: &ApprovalTerms<'_>,
    ) -> Result<(Self, ReviewedIds), CampaignError> {
        let case = VerificationCase::new(
            VerificationCaseClass::ThinExport,
            CaseRegion {
                namespace: binding.namespace.clone(),
                scope_key: Some(ScopeKey::namespace_only(binding.namespace.clone())),
                target_key: binding.target_key.clone(),
                region_id: None,
                region_digest_id: None,
                claim_version_id: None,
                as_of_recorded_at: None,
            },
            TraceCtx::generate(),
            AttemptId::generate(),
            terms.opened_at,
            false,
            false,
        );
        let plan = CheckPlan::new(
            case.case_id.clone(),
            CheckMethod::PairedPatch,
            CHECK_NAMES.iter().map(|name| (*name).to_string()).collect(),
            PromotionClass::P2,
            ReversibilityClass::ReversibleScoped,
            true,
            false,
            false,
            "campaign fixed-candidate paired patch",
            binding.execution_input()?,
        );
        let approval = ApprovalRecord::new(
            binding.policy_version.clone(),
            Some(case.case_id.clone()),
            Some(plan.plan_id.clone()),
            ApprovalScope {
                namespace: binding.namespace.clone(),
                target_key: Some(binding.target_key.clone()),
                method: Some(CheckMethod::PairedPatch),
                promotion_class: Some(PromotionClass::P2),
                expires_at: Some(terms.expires_at.into()),
                reusable: false,
            },
            terms.approver,
            terms.approved_at,
            vec![binding.reference()?],
            terms.rationale,
        );
        let ids = ReviewedIds {
            case_id: case.case_id.clone(),
            plan_id: plan.plan_id.clone(),
            approval_record_id: approval.approval_record_id.clone(),
        };
        let review = Self {
            schema: CAMPAIGN_REVIEW_SCHEMA_V1.into(),
            binding: binding.clone(),
            case,
            plan,
            approval,
        };
        Ok((review, ids))
    }

    /// Persist the review with `create_new`; an existing review is never
    /// replaced.
    pub fn write_to(&self, dir: &Path) -> Result<PathBuf, CampaignError> {
        let bytes =
            serde_json::to_vec(self).map_err(|error| CampaignError::Owner(error.to_string()))?;
        let path = dir.join(CAMPAIGN_REVIEW_FILE);
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&path)
            .map_err(|error| match error.kind() {
                std::io::ErrorKind::AlreadyExists => CampaignError::ReviewExists,
                _ => CampaignError::Io(error.to_string()),
            })?;
        file.write_all(&bytes)
            .and_then(|()| file.sync_all())
            .map_err(|error| CampaignError::Io(error.to_string()))?;
        Ok(path)
    }

    /// Read the persisted review back from disk.
    pub fn read_from(dir: &Path) -> Result<Self, CampaignError> {
        let unreadable = |reason: &str| CampaignError::ReviewUnreadable(reason.to_string());
        let path = dir.join(CAMPAIGN_REVIEW_FILE);
        let metadata =
            std::fs::symlink_metadata(&path).map_err(|error| unreadable(&error.to_string()))?;
        if !metadata.file_type().is_file()
            || metadata.len() == 0
            || metadata.len() > MAX_REVIEW_BYTES
        {
            return Err(unreadable("not a bounded regular file"));
        }
        let bytes = std::fs::read(&path).map_err(|error| unreadable(&error.to_string()))?;
        let review: Self =
            serde_json::from_slice(&bytes).map_err(|error| unreadable(&error.to_string()))?;
        if review.schema != CAMPAIGN_REVIEW_SCHEMA_V1 {
            return Err(unreadable("schema"));
        }
        Ok(review)
    }
}

/// Everything proven before the first effect.
#[derive(Debug)]
pub struct PreEffectAdmission {
    /// Minted only by `evaluate_policy` → `issue_execution_permit`.
    pub permit: ExecutionPermit,
    pub review: CampaignReview,
    pub request_id: String,
}

/// Pre-effect admission. In order: read the persisted review back; recompute
/// the binding from the actual inputs; require the persisted ids to equal the
/// reviewed ids; require the approval to carry exactly the binding reference;
/// resolve the policy; let the owners decide approval and mint the permit;
/// require the generated permit identity to equal the reviewed identity.
pub fn admit_pre_effect(
    review_dir: &Path,
    reviewed: &ReviewedIds,
    inputs: &CampaignInputs<'_>,
    now: &str,
) -> Result<PreEffectAdmission, CampaignError> {
    let review = CampaignReview::read_from(review_dir)?;
    review.binding.verify(inputs)?;
    let reference = review.binding.reference()?;

    if review.case.case_id != reviewed.case_id {
        return Err(CampaignError::ReviewIdentityMismatch("case_id"));
    }
    if review.plan.plan_id != reviewed.plan_id || review.plan.case_id != reviewed.case_id {
        return Err(CampaignError::ReviewIdentityMismatch("plan_id"));
    }
    if review.approval.approval_record_id != reviewed.approval_record_id {
        return Err(CampaignError::ReviewIdentityMismatch("approval_record_id"));
    }
    if review.approval.case_id.as_ref() != Some(&reviewed.case_id) {
        return Err(CampaignError::ReviewIdentityMismatch("approval.case_id"));
    }
    if review.approval.plan_id.as_ref() != Some(&reviewed.plan_id) {
        return Err(CampaignError::ReviewIdentityMismatch("approval.plan_id"));
    }
    if review.approval.policy_version != review.binding.policy_version {
        return Err(CampaignError::ReviewIdentityMismatch(
            "approval.policy_version",
        ));
    }
    if review.approval.reviewed_artifact_refs != [reference.clone()] {
        return Err(CampaignError::ApprovalNotBound);
    }
    if review.plan.input != review.binding.execution_input()? {
        return Err(CampaignError::ReviewIdentityMismatch("plan.input"));
    }

    // The owner decides whether the approval still covers case, plan, scope
    // and expiry at the *consumption* instant (the decision itself is
    // evaluated at the case's `opened_at`).
    if !approval_matches(&review.approval, &review.case, &review.plan, now) {
        return Err(CampaignError::ApprovalRejected);
    }

    let snapshot = policy_as_of(std::slice::from_ref(inputs.policy), now)
        .ok_or_else(|| CampaignError::PolicyUnavailable(now.into()))?;
    let approvals = std::slice::from_ref(&review.approval);
    let decision = evaluate_policy(
        snapshot,
        &review.case,
        &review.plan,
        approvals,
        false,
        false,
    );
    let permit = decision
        .issue_execution_permit(&review.case, &review.plan, approvals)
        .map_err(|error| CampaignError::PermitRefused(error.kind()))?;

    verify_permit(&permit, reviewed, &review.binding)?;
    let request_id = review.binding.request_id()?;
    Ok(PreEffectAdmission {
        permit,
        review,
        request_id,
    })
}

/// A permit issued by the policy owner must carry exactly the reviewed
/// identity and admit exactly the bound execution input.
pub fn verify_permit(
    permit: &ExecutionPermit,
    reviewed: &ReviewedIds,
    binding: &CampaignBinding,
) -> Result<(), CampaignError> {
    if permit.case_id() != &reviewed.case_id {
        return Err(CampaignError::PermitMismatch("case_id"));
    }
    if permit.plan_id() != &reviewed.plan_id {
        return Err(CampaignError::PermitMismatch("plan_id"));
    }
    if permit.scope().namespace() != binding.namespace
        || permit.scope().target_key() != binding.target_key
        || permit.scope().method() != CheckMethod::PairedPatch
    {
        return Err(CampaignError::PermitMismatch("scope"));
    }
    if !permit.admits_input(&binding.execution_input()?) {
        return Err(CampaignError::PermitMismatch("execution_input"));
    }
    Ok(())
}

/// Recompute the staged intent bytes against the admitted campaign before the
/// executor is launched: request id, target, namespace, patch and fixture
/// bytes must all be the reviewed ones.
pub fn verify_staged_intent(
    staged_root: &Path,
    binding: &CampaignBinding,
) -> Result<(), CampaignError> {
    let (intent, fixture) =
        load_intent(staged_root).map_err(|error| CampaignError::Owner(error.to_string()))?;
    if intent.request_id != binding.request_id()? {
        return Err(CampaignError::StagedIntentMismatch("request_id"));
    }
    if intent.target_key != binding.target_key {
        return Err(CampaignError::StagedIntentMismatch("target_key"));
    }
    if intent.scope_namespace != binding.namespace {
        return Err(CampaignError::StagedIntentMismatch("scope_namespace"));
    }
    if patch_hash(&intent.patch)? != binding.patch_hash {
        return Err(CampaignError::StagedIntentMismatch("patch_hash"));
    }
    if tree_digest(&fixture)? != binding.fixture_digest {
        return Err(CampaignError::StagedIntentMismatch("fixture_digest"));
    }
    Ok(())
}

/// Check that executor evidence belongs to this campaign.
pub fn verify_evidence(
    binding: &CampaignBinding,
    evidence: &ForgeExecutorEvidenceV1,
) -> Result<(), CampaignError> {
    if evidence.request_id != binding.request_id()? {
        return Err(CampaignError::EvidenceBindingMismatch("request_id"));
    }
    if evidence.scope_namespace != binding.namespace {
        return Err(CampaignError::EvidenceBindingMismatch("scope_namespace"));
    }
    if evidence.target_key != binding.target_key {
        return Err(CampaignError::EvidenceBindingMismatch("target_key"));
    }
    if evidence.patch_hash != binding.patch_hash {
        return Err(CampaignError::EvidenceBindingMismatch("patch_hash"));
    }
    if evidence.source_hash != binding.fixture_digest {
        return Err(CampaignError::EvidenceBindingMismatch("source_hash"));
    }
    Ok(())
}

/// Check that a bundle reopened from the memory owner still carries this
/// campaign's binding (patch hash and the binding reference in the bundle's
/// treatment description).
pub fn verify_reopened_bundle(
    binding: &CampaignBinding,
    bundle: &ExperimentEvidenceBundle,
) -> Result<(), CampaignError> {
    if bundle.patch_hash.as_deref() != Some(binding.patch_hash.as_str()) {
        return Err(CampaignError::EvidenceBindingMismatch("bundle patch_hash"));
    }
    let reference = binding.reference()?;
    let carries_reference = bundle
        .treatment
        .as_ref()
        .is_some_and(|treatment| treatment.patch_summary.contains(&reference));
    if !carries_reference {
        return Err(CampaignError::EvidenceBindingMismatch("binding reference"));
    }
    Ok(())
}

/// Canonical export/import of this campaign's evidence through the existing
/// owner path. Verifies the binding first; never promotes.
pub async fn import_campaign_evidence(
    binding: &CampaignBinding,
    evidence: &ForgeExecutorEvidenceV1,
    forge_store: &forge_engine::ForgeStore,
    memory_store: &semantic_memory::MemoryStore,
) -> Result<crate::export::RoundtripResult, CampaignError> {
    verify_evidence(binding, evidence)?;
    crate::export::import_executor_evidence(evidence, forge_store, memory_store)
        .await
        .map_err(|error| CampaignError::Owner(error.to_string()))
}

/// Why a run is neither completed nor failed nor never-started.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UnknownReason {
    /// Reserved but empty/torn/unparseable result: outcome unknown.
    ResultUnreadable,
    /// A completed result without readable evidence: nothing may be inferred.
    EvidenceMissing,
}

/// Reconstructed state of one run, read from disk only.
#[derive(Debug, Clone)]
pub enum CampaignRunState {
    NeverStarted,
    Unknown(UnknownReason),
    Failed {
        error_kind: String,
    },
    Completed {
        result: ForgeExecutorResultV1,
        evidence: Box<ForgeExecutorEvidenceV1>,
    },
}

/// Reconstruct the run state from `scratch` without re-running anything and
/// with every record bound to `binding`.
pub fn reopen_run_state(
    scratch: &Path,
    binding: &CampaignBinding,
) -> Result<CampaignRunState, CampaignError> {
    let request_id = binding.request_id()?;
    let check = |record: &ForgeExecutorResultV1| -> Result<(), CampaignError> {
        if record.request_id != request_id {
            return Err(CampaignError::ResultBindingMismatch("request_id"));
        }
        if record.scope_namespace != binding.namespace {
            return Err(CampaignError::ResultBindingMismatch("scope_namespace"));
        }
        if record.target_key != binding.target_key {
            return Err(CampaignError::ResultBindingMismatch("target_key"));
        }
        Ok(())
    };
    match read_result(&scratch.join(FORGE_EXECUTOR_RESULT_FILE)) {
        ResultReadback::Absent => Ok(CampaignRunState::NeverStarted),
        ResultReadback::TerminalUnknown => {
            Ok(CampaignRunState::Unknown(UnknownReason::ResultUnreadable))
        }
        ResultReadback::Failed(record) => {
            check(&record)?;
            Ok(CampaignRunState::Failed {
                error_kind: record.error_kind.unwrap_or_default(),
            })
        }
        ResultReadback::Completed(record) => {
            check(&record)?;
            match read_evidence(scratch, &record) {
                Ok(evidence) => {
                    verify_evidence(binding, &evidence)?;
                    Ok(CampaignRunState::Completed {
                        result: record,
                        evidence: Box::new(evidence),
                    })
                }
                Err(
                    EvidenceReadError::Absent
                    | EvidenceReadError::Unreadable
                    | EvidenceReadError::Malformed(_),
                ) => Ok(CampaignRunState::Unknown(UnknownReason::EvidenceMissing)),
                Err(EvidenceReadError::BindingMismatch(field)) => {
                    Err(CampaignError::ResultBindingMismatch(field))
                }
                Err(EvidenceReadError::NotCompleted) => {
                    Err(CampaignError::ResultBindingMismatch("status"))
                }
            }
        }
    }
}

/// Adapter-side classification of owner-reported counts. A pure function of
/// the executor result; promotion stays with the owners.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CampaignVerdict {
    /// Checks ran, at least one improvement, no regression.
    Accepted,
    /// Checks did not run cleanly or the candidate regressed.
    Rejected,
    /// Checks ran, nothing improved and nothing regressed.
    NoGain,
}

/// Classify a completed executor result.
pub fn verdict(result: &ForgeExecutorResultV1) -> CampaignVerdict {
    let improvements = result.improvements.unwrap_or(0);
    let regressions = result.regressions.unwrap_or(0);
    if !result.checks_ran() || regressions >= 1 {
        CampaignVerdict::Rejected
    } else if improvements >= 1 {
        CampaignVerdict::Accepted
    } else {
        CampaignVerdict::NoGain
    }
}
