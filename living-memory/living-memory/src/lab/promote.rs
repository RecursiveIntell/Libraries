use std::collections::BTreeMap;

use rusqlite::OptionalExtension;

use crate::config::ForgeConfig;
use crate::error::{ForgeError, ForgeResult};
use crate::lab::emitters::AlgebraSpec;
use crate::lab::evaluate::ScoreVector;
use crate::lab::evidence::{
    AssessmentCategory, ContradictionState, ExperimentEvidenceBundle, ReceiptStorage, SampleSupport,
};
use crate::store::db::{EvalRunRow, PromotionRow};
use crate::store::ForgeStore;

/// BasisVersion — a promoted, immutable algebra version.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct BasisVersion {
    pub version_id: String,
    pub candidate_id: String,
    pub frozen_spec: AlgebraSpec,
    pub bounds: ParameterBounds,
    pub checksum: String,
    pub cea_fingerprint: Option<CausalFingerprint>,
    pub promoted_at: String,
}

/// Locked min/max per parameter.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct ParameterBounds {
    pub k_min: f64,
    pub k_max: f64,
    pub evidence_budget_min: usize,
    pub evidence_budget_max: usize,
    pub token_budget_min: usize,
    pub token_budget_max: usize,
}

impl Default for ParameterBounds {
    fn default() -> Self {
        Self {
            k_min: 1.0,
            k_max: 20.0,
            evidence_budget_min: 1,
            evidence_budget_max: 20,
            token_budget_min: 500,
            token_budget_max: 4000,
        }
    }
}

/// Causal fingerprint — frozen CEA fingerprint for drift detection.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct CausalFingerprint {
    pub dominant_edge_hashes: Vec<String>,
    pub checksum: String,
}

/// Graduation contract criteria.
pub struct GraduationContract {
    pub min_suite_pass_rate: f64,
    pub min_weighted_improvement: f64,
    pub max_stability_variance: f64,
    pub max_invariant_violations: usize,
    pub max_causal_drift: f64,
}

impl GraduationContract {
    pub fn from_config(config: &ForgeConfig) -> Self {
        Self {
            min_suite_pass_rate: config.lab.promotion_min_suite_pass_rate,
            min_weighted_improvement: config.lab.promotion_min_weighted_improvement,
            max_stability_variance: config.lab.archive.stability_variance_threshold,
            max_invariant_violations: 0,
            max_causal_drift: config.cea.causal_drift_warning_threshold,
        }
    }
}

// Reserved identity for an explicitly evaluated default algebra.
const INITIAL_BASELINE_ID: &str = "forge-default-baseline";

#[derive(Debug)]
struct CandidatePromotionSnapshot {
    cohort: BTreeMap<(String, String, i64), usize>,
    average_suite_pass_rate: f64,
    average_weighted_total: f64,
    stability_variance: f64,
    invariant_violations: usize,
    cea_fingerprint: Option<CausalFingerprint>,
}

/// Promote a candidate to a BasisVersion.
pub fn promote(
    store: &ForgeStore,
    candidate_id: &str,
    config: &ForgeConfig,
) -> ForgeResult<BasisVersion> {
    if candidate_id == INITIAL_BASELINE_ID {
        return Err(ForgeError::PromotionFailed {
            criterion: "baseline_candidate".into(),
            value: "the default baseline is a control, not a promotion candidate".into(),
        });
    }
    let already_promoted = store.with_conn(|conn| {
        Ok(conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM promotions WHERE candidate_id = ?1)",
            [candidate_id],
            |row| row.get::<_, bool>(0),
        )?)
    })?;
    if already_promoted {
        return Err(ForgeError::PromotionFailed {
            criterion: "already_promoted".into(),
            value: candidate_id.into(),
        });
    }
    let baseline = store.get_latest_promotion()?;
    let contract = GraduationContract::from_config(config);
    let snapshot = candidate_promotion_snapshot(store, candidate_id, config)?;
    enforce_graduation_contract(
        store,
        candidate_id,
        &contract,
        &snapshot,
        baseline.as_ref(),
        config,
    )?;

    // Get candidate spec
    let spec_json = store.get_candidate_spec(candidate_id)?;
    let spec: AlgebraSpec = serde_json::from_str(&spec_json)?;

    // Compute checksum
    let bounds = ParameterBounds::default();
    let bounds_json = serde_json::to_string(&bounds)?;
    let invariants_json = "{}"; // invariants are code-enforced, not data-enforced

    let content = format!("{spec_json}{bounds_json}{invariants_json}");
    let checksum = blake3::hash(content.as_bytes()).to_hex().to_string();

    // Assign version_id
    let count = store.count_promotions()?;
    let version_id = format!("v{:04}", count + 1);

    // Compute CEA fingerprint if CEA is enabled
    let cea_fingerprint = snapshot.cea_fingerprint.clone();

    let cea_fingerprint_json = cea_fingerprint
        .as_ref()
        .map(serde_json::to_string)
        .transpose()?;

    let now = chrono::Utc::now().to_rfc3339();

    // Transaction: insert promotion + update candidate status atomically.
    // If either step fails, neither takes effect.
    store.with_transaction(|tx| {
        let already_promoted: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM promotions WHERE candidate_id = ?1)",
            [candidate_id],
            |row| row.get(0),
        )?;
        if already_promoted {
            return Err(ForgeError::PromotionFailed {
                criterion: "already_promoted".into(),
                value: candidate_id.into(),
            });
        }
        let current_baseline: Option<String> = tx
            .query_row(
                "SELECT version_id FROM promotions ORDER BY version_id DESC LIMIT 1",
                [],
                |row| row.get(0),
            )
            .optional()?;
        if current_baseline.as_deref() != baseline.as_ref().map(|row| row.version_id.as_str()) {
            return Err(ForgeError::PromotionFailed {
                criterion: "baseline_changed".into(),
                value: "baseline changed during admission; re-evaluate".into(),
            });
        }
        tx.execute(
            "INSERT INTO promotions (version_id, candidate_id, frozen_spec_json, bounds_json, invariants_json, checksum, cea_fingerprint_json, promoted_at) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
            rusqlite::params![&version_id, candidate_id, &spec_json, &bounds_json, invariants_json, &checksum, cea_fingerprint_json.as_deref(), &now],
        )?;

        tx.execute(
            "UPDATE candidates SET status = ?1 WHERE candidate_id = ?2",
            rusqlite::params!["promoted", candidate_id],
        )?;

        Ok(())
    })?;

    Ok(BasisVersion {
        version_id,
        candidate_id: candidate_id.to_string(),
        frozen_spec: spec,
        bounds,
        checksum,
        cea_fingerprint,
        promoted_at: now,
    })
}

fn enforce_graduation_contract(
    store: &ForgeStore,
    candidate_id: &str,
    contract: &GraduationContract,
    snapshot: &CandidatePromotionSnapshot,
    baseline: Option<&PromotionRow>,
    config: &ForgeConfig,
) -> ForgeResult<()> {
    if [
        contract.min_suite_pass_rate,
        contract.min_weighted_improvement,
        contract.max_stability_variance,
        contract.max_causal_drift,
    ]
    .iter()
    .any(|value| !value.is_finite() || !(0.0..=1.0).contains(value))
        || contract.min_weighted_improvement == 0.0
    {
        return Err(ForgeError::Config(
            "promotion thresholds must be finite and in [0, 1], with positive improvement".into(),
        ));
    }
    if snapshot.average_suite_pass_rate < contract.min_suite_pass_rate {
        return Err(ForgeError::PromotionFailed {
            criterion: "suite_pass_rate".into(),
            value: format!(
                "{:.4} < {:.4}",
                snapshot.average_suite_pass_rate, contract.min_suite_pass_rate
            ),
        });
    }

    let baseline_average = baseline_weighted_total(store, snapshot, baseline, config)?;
    let weighted_improvement = snapshot.average_weighted_total - baseline_average;
    if weighted_improvement < contract.min_weighted_improvement {
        return Err(ForgeError::PromotionFailed {
            criterion: "weighted_improvement".into(),
            value: format!(
                "{:.4} < {:.4} (candidate_avg={:.4}, baseline_avg={:.4})",
                weighted_improvement,
                contract.min_weighted_improvement,
                snapshot.average_weighted_total,
                baseline_average
            ),
        });
    }

    if snapshot.stability_variance > contract.max_stability_variance {
        return Err(ForgeError::PromotionFailed {
            criterion: "stability_variance".into(),
            value: format!(
                "{:.4} > {:.4}",
                snapshot.stability_variance, contract.max_stability_variance
            ),
        });
    }

    if snapshot.invariant_violations > contract.max_invariant_violations {
        return Err(ForgeError::PromotionFailed {
            criterion: "invariant_violations".into(),
            value: snapshot.invariant_violations.to_string(),
        });
    }

    enforce_verification_evidence(store, candidate_id, config)?;

    if config.cea.enabled {
        enforce_causal_drift(baseline, contract, snapshot)?;
    }

    Ok(())
}

fn candidate_promotion_snapshot(
    store: &ForgeStore,
    candidate_id: &str,
    config: &ForgeConfig,
) -> ForgeResult<CandidatePromotionSnapshot> {
    let runs = store.get_eval_runs_for_candidate(candidate_id)?;
    if runs.is_empty() {
        return Err(ForgeError::PromotionFailed {
            criterion: "eval_runs".into(),
            value: "0".into(),
        });
    }

    let mut task_scores = BTreeMap::<&str, Vec<f64>>::new();
    let mut task_pass = BTreeMap::<&str, bool>::new();
    let mut repeat_scores = BTreeMap::<(&str, &str), Vec<f64>>::new();
    let mut cohort = BTreeMap::new();
    let mut invariant_violations = 0usize;

    for run in &runs {
        let scores: ScoreVector = serde_json::from_str(&run.scores_json)?;
        if [scores.correctness, scores.weighted_total]
            .iter()
            .any(|value| !value.is_finite() || !(0.0..=1.0).contains(value))
        {
            return Err(ForgeError::PromotionFailed {
                criterion: "invalid_score".into(),
                value: run.eval_id.clone(),
            });
        }
        let passed = (1.0 - scores.correctness).abs() <= f64::EPSILON;
        *task_pass.entry(&run.task_id).or_insert(true) &= passed;
        task_scores
            .entry(&run.task_id)
            .or_default()
            .push(scores.weighted_total);
        repeat_scores
            .entry((&run.task_id, &run.backend))
            .or_default()
            .push(scores.weighted_total);
        *cohort
            .entry((run.task_id.clone(), run.backend.clone(), run.seed))
            .or_insert(0) += 1;
        invariant_violations += violation_count(run)?;
    }

    // Count each task once. Repeating an easy task cannot conceal a failed task.
    let average_suite_pass_rate =
        task_pass.values().filter(|passed| **passed).count() as f64 / task_pass.len() as f64;
    let average_weighted_total = task_scores
        .values()
        .map(|scores| scores.iter().sum::<f64>() / scores.len() as f64)
        .sum::<f64>()
        / task_scores.len() as f64;
    let stability_variance = repeat_scores
        .values()
        .map(|scores| variance(scores))
        .fold(0.0_f64, f64::max);
    let cea_fingerprint = if config.cea.enabled {
        compute_causal_fingerprint(&runs)
    } else {
        None
    };

    Ok(CandidatePromotionSnapshot {
        cohort,
        average_suite_pass_rate,
        average_weighted_total,
        stability_variance,
        invariant_violations,
        cea_fingerprint,
    })
}

fn baseline_weighted_total(
    store: &ForgeStore,
    candidate: &CandidatePromotionSnapshot,
    baseline: Option<&PromotionRow>,
    config: &ForgeConfig,
) -> ForgeResult<f64> {
    let baseline_id = match baseline {
        Some(row) => row.candidate_id.as_str(),
        None => {
            let spec_json =
                store
                    .get_candidate_spec(INITIAL_BASELINE_ID)
                    .map_err(|err| match err {
                        ForgeError::NotFound(_) => ForgeError::PromotionFailed {
                            criterion: "initial_baseline".into(),
                            value: "evaluate and register forge-default-baseline first".into(),
                        },
                        other => other,
                    })?;
            let spec: AlgebraSpec = serde_json::from_str(&spec_json)?;
            if serde_json::to_value(spec)? != serde_json::to_value(AlgebraSpec::default())? {
                return Err(ForgeError::PromotionFailed {
                    criterion: "initial_baseline".into(),
                    value: "initial control does not use AlgebraSpec::default()".into(),
                });
            }
            INITIAL_BASELINE_ID
        }
    };
    let baseline_snapshot = candidate_promotion_snapshot(store, baseline_id, config)?;
    if baseline_snapshot.cohort != candidate.cohort {
        return Err(ForgeError::PromotionFailed {
            criterion: "baseline_cohort".into(),
            value: "candidate and baseline task/backend/seed repeat counts differ".into(),
        });
    }
    Ok(baseline_snapshot.average_weighted_total)
}

fn enforce_verification_evidence(
    store: &ForgeStore,
    candidate_id: &str,
    config: &ForgeConfig,
) -> ForgeResult<()> {
    let Some(bundle) = store.get_latest_evidence_bundle_for_candidate(candidate_id)? else {
        return Err(ForgeError::PromotionFailed {
            criterion: "verification_evidence".into(),
            value: "missing".into(),
        });
    };

    let evidence_created_at = bundle.created_at.clone();
    let bundle = bundle.local_bundle()?;

    // Retained executions must back the assessment: a clean-looking assessment
    // over zero completed trials, invalid/unknown comparability, or trials that
    // cite receipts the bundle does not carry is not qualified evidence. This is
    // the same derivation the canonical lifecycle/promotion state uses.
    if let Some(gap) = bundle.admission_gap() {
        return Err(ForgeError::PromotionFailed {
            criterion: gap.criterion().into(),
            value: format!("{gap:?}"),
        });
    }
    enforce_raw_artifact_integrity(store, &bundle)?;
    enforce_evidence_freshness(config, &evidence_created_at)?;

    let Some(assessment) = bundle.assessment else {
        return Err(ForgeError::PromotionFailed {
            criterion: "verification_assessment".into(),
            value: "missing".into(),
        });
    };

    if !matches!(
        assessment.reproducibility,
        AssessmentCategory::Strong | AssessmentCategory::Adequate
    ) {
        return Err(ForgeError::PromotionFailed {
            criterion: "reproducibility".into(),
            value: format!("{:?}", assessment.reproducibility),
        });
    }

    if assessment.isolation != AssessmentCategory::Strong {
        return Err(ForgeError::PromotionFailed {
            criterion: "isolation".into(),
            value: format!("{:?}", assessment.isolation),
        });
    }

    if assessment.contradiction_state != ContradictionState::Clean {
        return Err(ForgeError::PromotionFailed {
            criterion: "contradiction_state".into(),
            value: format!("{:?}", assessment.contradiction_state),
        });
    }

    if assessment.sample_support == SampleSupport::Insufficient {
        return Err(ForgeError::PromotionFailed {
            criterion: "sample_support".into(),
            value: format!("{:?}", assessment.sample_support),
        });
    }

    Ok(())
}

/// Check raw evidence at the effectful promotion boundary. For a
/// `tool_receipts` row the artifact is the receipt sink's `raw_payload_json`,
/// hashed as stored, not a reconstruction or any output it references.
/// Refuse paths without an artifact custodian rather than opening a filesystem
/// path supplied by the evidence bundle.
fn enforce_raw_artifact_integrity(
    store: &ForgeStore,
    bundle: &ExperimentEvidenceBundle,
) -> ForgeResult<()> {
    for receipt in &bundle.receipts {
        let failure = match &receipt.storage {
            ReceiptStorage::Inline(payload) => (!receipt.verify_content(payload.as_bytes()))
                .then_some("inline content digest mismatch"),
            ReceiptStorage::StoreRow { table, key } if table == "tool_receipts" => {
                match store.get_tool_receipt(key)? {
                    Some(row) if receipt.verify_content(row.raw_payload_json.as_bytes()) => None,
                    Some(_) => Some("store row content digest mismatch"),
                    None => Some("store row unresolved"),
                }
            }
            ReceiptStorage::StoreRow { .. } => Some("store row unresolved"),
            ReceiptStorage::ArtifactPath(_) => {
                Some("filesystem evidence has no artifact custodian")
            }
        };
        if let Some(reason) = failure {
            return Err(ForgeError::PromotionFailed {
                criterion: "raw_artifact".into(),
                value: format!("receipt {}: {reason}", receipt.receipt_id),
            });
        }
    }
    Ok(())
}

/// Operator-owned freshness requirement. The contract defines no default
/// maximum age, so `None` (the default) preserves existing behaviour; when the
/// operator sets `lab.promotion_max_evidence_age_secs`, evidence older than
/// that (or with an unreadable / future `created_at`) is refused.
fn enforce_evidence_freshness(config: &ForgeConfig, created_at: &str) -> ForgeResult<()> {
    let Some(max_age_secs) = config.lab.promotion_max_evidence_age_secs else {
        return Ok(());
    };
    let refuse = |value: String| ForgeError::PromotionFailed {
        criterion: "evidence_age".into(),
        value,
    };
    let created = chrono::DateTime::parse_from_rfc3339(created_at)
        .map_err(|_| refuse(format!("unparsable created_at {created_at:?}")))?;
    let age = chrono::Utc::now().signed_duration_since(created);
    if age < chrono::Duration::zero() {
        return Err(refuse(format!("created_at {created_at} is in the future")));
    }
    if age.num_seconds() > i64::try_from(max_age_secs).unwrap_or(i64::MAX) {
        return Err(refuse(format!(
            "{}s > {max_age_secs}s (created_at {created_at})",
            age.num_seconds()
        )));
    }
    Ok(())
}

fn enforce_causal_drift(
    baseline: Option<&PromotionRow>,
    contract: &GraduationContract,
    snapshot: &CandidatePromotionSnapshot,
) -> ForgeResult<()> {
    let Some(candidate) = snapshot.cea_fingerprint.as_ref() else {
        return Ok(());
    };
    let Some(baseline) = baseline else {
        return Ok(());
    };
    let Some(baseline_json) = baseline.cea_fingerprint_json.as_deref() else {
        return Ok(());
    };
    let baseline_fingerprint: CausalFingerprint = serde_json::from_str(baseline_json)?;
    let drift = causal_drift(candidate, &baseline_fingerprint);
    if drift > contract.max_causal_drift {
        return Err(ForgeError::PromotionFailed {
            criterion: "causal_drift".into(),
            value: format!("{:.4} > {:.4}", drift, contract.max_causal_drift),
        });
    }
    Ok(())
}

fn compute_causal_fingerprint(runs: &[EvalRunRow]) -> Option<CausalFingerprint> {
    let mut edge_hashes: Vec<String> = runs.iter().filter_map(|r| r.cea_run_hash.clone()).collect();
    if edge_hashes.is_empty() {
        return None;
    }

    edge_hashes.sort();
    edge_hashes.dedup();
    edge_hashes.truncate(20);

    let fp_content = edge_hashes.join(",");
    let fp_checksum = blake3::hash(fp_content.as_bytes()).to_hex().to_string();

    Some(CausalFingerprint {
        dominant_edge_hashes: edge_hashes,
        checksum: fp_checksum,
    })
}

fn causal_drift(candidate: &CausalFingerprint, baseline: &CausalFingerprint) -> f64 {
    let candidate: std::collections::BTreeSet<_> = candidate
        .dominant_edge_hashes
        .iter()
        .map(String::as_str)
        .collect();
    let baseline: std::collections::BTreeSet<_> = baseline
        .dominant_edge_hashes
        .iter()
        .map(String::as_str)
        .collect();

    if candidate.is_empty() && baseline.is_empty() {
        return 0.0;
    }

    let intersection = candidate.intersection(&baseline).count() as f64;
    let denominator = candidate.len().max(baseline.len()) as f64;
    if denominator == 0.0 {
        0.0
    } else {
        1.0 - (intersection / denominator)
    }
}

fn violation_count(run: &EvalRunRow) -> ForgeResult<usize> {
    let violations: Vec<serde_json::Value> = serde_json::from_str(&run.violations_json)?;
    Ok(violations.len())
}

fn variance(values: &[f64]) -> f64 {
    if values.len() <= 1 {
        return 0.0;
    }

    let mean = values.iter().sum::<f64>() / values.len() as f64;
    values
        .iter()
        .map(|value| {
            let delta = value - mean;
            delta * delta
        })
        .sum::<f64>()
        / values.len() as f64
}
