use std::collections::BTreeMap;

use crate::config::ForgeConfig;
use crate::error::{ForgeError, ForgeResult};
use crate::lab::evaluate::ScoreVector;
use crate::runtime::novelty;
use crate::runtime::patch::types::StructuredPatch;
use crate::store::{db::EvalRunRow, ForgeStore};

/// Result of an archive insertion attempt.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ArchiveUpdate {
    Inserted,
    Replaced,
    BelowGate,
    NoChange,
}

/// Compute the cell key when repeat-run evidence is unavailable.
/// A single ScoreVector is not a measurement of variance.
pub fn compute_cell_key(
    score_vector: &ScoreVector,
    patch: &StructuredPatch,
    config: &ForgeConfig,
) -> String {
    cell_key(score_vector, patch, config, "unmeasured")
}

fn cell_key(
    score_vector: &ScoreVector,
    patch: &StructuredPatch,
    config: &ForgeConfig,
    stability_bin: &str,
) -> String {
    let novelty_bin = compute_novelty_bin(score_vector.novelty, config);
    let tags = novelty::extract_strategy_tags(patch);
    let approach_family = novelty::determine_approach_family(&tags);

    format!("{novelty_bin}:{stability_bin}:{approach_family}")
}

/// Determine novelty bin from score.
fn compute_novelty_bin(novelty: f64, config: &ForgeConfig) -> String {
    for bin in &config.lab.archive.novelty_bins {
        if novelty >= bin.lo && novelty < bin.hi {
            return bin.name.clone();
        }
    }
    // Edge case: exactly 1.0
    if let Some(last) = config.lab.archive.novelty_bins.last() {
        if (novelty - last.hi).abs() < f64::EPSILON {
            return last.name.clone();
        }
    }
    "low".to_string()
}

/// Derive a conservative repeat-score variance descriptor from retained runs.
/// Compare scores only within the same task/backend, not across different
/// workloads. A group with fewer than two runs supplies no repeat evidence.
fn compute_stability_bin(
    runs: &[EvalRunRow],
    config: &ForgeConfig,
) -> ForgeResult<&'static str> {
    let threshold = config.lab.archive.stability_variance_threshold;
    if !threshold.is_finite() || !(0.0..=1.0).contains(&threshold) {
        return Err(ForgeError::Config(
            "archive stability variance threshold must be finite and in [0, 1]".into(),
        ));
    }
    let mut groups = BTreeMap::<(&str, &str), Vec<f64>>::new();
    for run in runs {
        let scores: ScoreVector = serde_json::from_str(&run.scores_json)?;
        validate_scores(&scores)?;
        groups
            .entry((&run.task_id, &run.backend))
            .or_default()
            .push(scores.weighted_total);
    }
    let mut fully_measured = !groups.is_empty();
    for scores in groups.values() {
        if scores.len() < 2 {
            fully_measured = false;
            continue;
        }
        let mean = scores.iter().sum::<f64>() / scores.len() as f64;
        let variance = scores
            .iter()
            .map(|score| (score - mean).powi(2))
            .sum::<f64>()
            / scores.len() as f64;
        if variance >= threshold {
            return Ok("variable");
        }
    }
    Ok(if fully_measured {
        "stable"
    } else {
        "unmeasured"
    })
}

fn validate_scores(scores: &ScoreVector) -> ForgeResult<()> {
    if [
        scores.correctness,
        scores.novelty,
        scores.stability,
        scores.weighted_total,
    ]
    .iter()
    .any(|score| !score.is_finite() || !(0.0..=1.0).contains(score))
    {
        return Err(ForgeError::Config(
            "archive scores must be finite and in [0, 1]".into(),
        ));
    }
    Ok(())
}

/// Compare two candidates for archive dominance.
/// Uses fixed comparison weights — NOT the AlgebraSpec's operator_weights.
/// Rationale: archive ranking is cross-spec; it needs a stable comparator.
pub fn compute_score_summary(scores: &ScoreVector) -> f64 {
    // These weights are intentionally fixed for archive comparison consistency.
    // AlgebraSpec.operator_weights govern generation; these govern selection.
    0.70 * scores.correctness + 0.20 * scores.novelty + 0.10 * scores.stability
}

/// Insert a candidate into the archive if it qualifies.
pub fn archive_insert(
    store: &ForgeStore,
    candidate_id: &str,
    scores: &ScoreVector,
    patch: &StructuredPatch,
    config: &ForgeConfig,
    cea_fingerprint: Option<&str>,
) -> ForgeResult<ArchiveUpdate> {
    validate_scores(scores)?;
    let gate = config.lab.archive.correctness_gate;
    if !gate.is_finite() || !(0.0..=1.0).contains(&gate) {
        return Err(ForgeError::Config(
            "archive correctness gate must be finite and in [0, 1]".into(),
        ));
    }
    // Correctness gate
    if scores.correctness < gate {
        return Ok(ArchiveUpdate::BelowGate);
    }

    let runs = store.get_eval_runs_for_candidate(candidate_id)?;
    let stability_bin = compute_stability_bin(&runs, config)?;
    let cell_key = cell_key(scores, patch, config, stability_bin);
    let score_summary = compute_score_summary(scores);

    // Check existing cell
    let existing = store.get_archive_cell(&cell_key)?;

    match existing {
        Some(cell) => {
            let existing_summary: f64 =
                serde_json::from_str(&cell.score_summary_json).unwrap_or(0.0);

            if score_summary > existing_summary {
                let summary_json = serde_json::to_string(&score_summary)?;
                store.upsert_archive_cell(
                    &cell_key,
                    candidate_id,
                    &summary_json,
                    cea_fingerprint,
                )?;
                Ok(ArchiveUpdate::Replaced)
            } else {
                Ok(ArchiveUpdate::NoChange)
            }
        }
        None => {
            let summary_json = serde_json::to_string(&score_summary)?;
            store.upsert_archive_cell(&cell_key, candidate_id, &summary_json, cea_fingerprint)?;
            Ok(ArchiveUpdate::Inserted)
        }
    }
}
