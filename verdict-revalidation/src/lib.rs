//! Verdict Revalidation: decides whether a cached patch verdict is still valid by
//! comparing the declared dependencies' digests **recorded when the verdict was
//! made** with their digests now, through the Agent Graph `ApplicabilityEngine`.
//!
//! A cached pass is stale when something it depended on changed (a
//! [`DependencyKind::ReadFootprint`] file, say) or disappeared. The cache key in
//! `patch-verdict-ledger` already covers the project tree; this crate is for
//! dependencies the key does **not** cover (a file outside the project directory,
//! a generated input, a toolchain manifest) and for making the reason explicit.
//!
//! Dependency digests are a rebuildable projection kept next to the verdict, not
//! a second source of truth: the ledger entries remain the verdict authority.

use agent_graph::applicability::{
    ApplicabilityEngine, ApplicabilityState, Artifact, Basis, Dependency, DependencyKind, Reason,
    Scope,
};
use llm_patch_loop::{default_policy, LoopConfig};
use patch_verdict_ledger::{Outcome, Verdict, VerdictKey, VerdictLedger};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use thiserror::Error;

const VERDICT_ID: &str = "verdict";
const SCOPE: &str = "patch-verdict";

#[derive(Debug, Error)]
pub enum RevalidationError {
    #[error("Verdict ledger error: {0}")]
    Ledger(String),
    #[error("Applicability engine error: {0}")]
    Applicability(String),
    #[error("Patch evaluation error: {0}")]
    Evaluation(String),
}

/// Declared dependency for a verdict: a file and how the verdict depends on it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeclaredDep {
    pub path: PathBuf,
    pub kind: DependencyKind,
}

/// What a declared dependency looked like at one moment.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DepState {
    Present { blake3: String },
    Missing,
    Unreadable(String),
}

fn observe(path: &Path) -> DepState {
    match std::fs::read(path) {
        Ok(bytes) => DepState::Present {
            blake3: blake3::hash(&bytes).to_hex().to_string(),
        },
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => DepState::Missing,
        Err(e) => DepState::Unreadable(e.to_string()),
    }
}

/// The declared dependencies' states at the moment a verdict was recorded.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct DependencySnapshot {
    states: BTreeMap<PathBuf, (DependencyKind, DepState)>,
}

impl DependencySnapshot {
    /// Observe every declared dependency now. Fails if one cannot be read: a
    /// verdict must not be recorded against a dependency we could not see.
    pub fn capture(deps: &[DeclaredDep]) -> Result<Self, RevalidationError> {
        let mut states = BTreeMap::new();
        for dep in deps {
            if states.contains_key(&dep.path) {
                return Err(RevalidationError::Evaluation(format!(
                    "duplicate declared dependency {}",
                    dep.path.display()
                )));
            }
            match observe(&dep.path) {
                DepState::Present { blake3 } => {
                    states.insert(dep.path.clone(), (dep.kind, DepState::Present { blake3 }));
                }
                DepState::Missing => {
                    return Err(RevalidationError::Evaluation(format!(
                        "declared dependency {} does not exist",
                        dep.path.display()
                    )))
                }
                DepState::Unreadable(why) => {
                    return Err(RevalidationError::Evaluation(format!(
                        "declared dependency {} is unreadable: {why}",
                        dep.path.display()
                    )))
                }
            }
        }
        Ok(Self { states })
    }

    pub fn paths(&self) -> impl Iterator<Item = &PathBuf> {
        self.states.keys()
    }

    /// Compare the exact declared paths and kinds, not just recorded bytes.
    /// Duplicate paths are ambiguous and cannot match a snapshot.
    fn matches_declarations(&self, deps: &[DeclaredDep]) -> bool {
        let mut declared = BTreeMap::new();
        for dep in deps {
            if declared.insert(&dep.path, dep.kind).is_some() {
                return false;
            }
        }
        declared.len() == self.states.len()
            && declared.iter().all(|(path, kind)| {
                self.states
                    .get(*path)
                    .is_some_and(|(stored, _)| stored == kind)
            })
    }
}

/// Outcome of comparing a verdict's recorded dependencies to the present ones.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RevalidationReport {
    pub key: VerdictKey,
    pub prior_outcome: Outcome,
    /// The engine's decision about the cached verdict.
    pub graph_decision: ApplicabilityState,
    /// Reasons the engine gave (empty when reusable).
    pub reasons: Vec<Reason>,
    /// Paths whose recorded state differs from now (changed, deleted, unreadable).
    pub changed_inputs: Vec<String>,
    /// `Some(outcome)` only when the verdict was reused or freshly computed here.
    /// `None` means the caller must re-run the check.
    pub fresh_outcome: Option<Outcome>,
    pub requires_rerun: bool,
}

/// Compare `recorded` (taken when `prior` was made) with the dependencies now.
pub fn revalidate(
    key: &VerdictKey,
    prior_outcome: &Outcome,
    recorded: &DependencySnapshot,
) -> Result<RevalidationReport, RevalidationError> {
    let scope = Scope::new([SCOPE]);
    let mut artifacts = vec![Artifact::new(
        VERDICT_ID,
        scope.clone(),
        Basis::new("verdict", key.to_string()),
    )];
    let mut edges = Vec::new();
    let mut now: BTreeMap<String, DepState> = BTreeMap::new();

    for (path, (kind, state)) in &recorded.states {
        let id = path.to_string_lossy().to_string();
        let DepState::Present { blake3 } = state else {
            continue;
        };
        // The edge records what the verdict was built from.
        let basis = Basis::new("blake3", blake3.clone());
        artifacts.push(Artifact::new(id.clone(), scope.clone(), basis.clone()));
        edges.push(Dependency::exact(id.clone(), VERDICT_ID, *kind, basis));
        now.insert(id, observe(path));
    }

    let mut engine = ApplicabilityEngine::new(artifacts, edges)
        .map_err(|e| RevalidationError::Applicability(e.to_string()))?;

    // Apply the present state to each dependency; the engine propagates any
    // difference to the verdict.
    let mut changed_inputs = Vec::new();
    for (id, observed) in &now {
        match observed {
            DepState::Present { blake3 } => {
                let recorded_digest = match recorded.states.get(Path::new(id)) {
                    Some((_, DepState::Present { blake3 })) => blake3.as_str(),
                    _ => "",
                };
                if blake3 != recorded_digest {
                    engine
                        .update_basis(
                            id,
                            Basis::new("blake3", blake3.clone()),
                            Reason::BasisChanged,
                        )
                        .map_err(|e| RevalidationError::Applicability(e.to_string()))?;
                    changed_inputs.push(format!("{id}: changed"));
                }
            }
            DepState::Missing => {
                engine
                    .set_present(id, false)
                    .map_err(|e| RevalidationError::Applicability(e.to_string()))?;
                changed_inputs.push(format!("{id}: missing"));
            }
            DepState::Unreadable(why) => {
                // We cannot see it, so we cannot call it unchanged.
                engine
                    .invalidate(id, Reason::DependencyChanged)
                    .map_err(|e| RevalidationError::Applicability(e.to_string()))?;
                changed_inputs.push(format!("{id}: unreadable ({why})"));
            }
        }
    }

    let decision = engine.evaluate(VERDICT_ID, &scope);
    let reusable = decision.state == ApplicabilityState::Reusable && changed_inputs.is_empty();
    Ok(RevalidationReport {
        key: key.clone(),
        prior_outcome: prior_outcome.clone(),
        graph_decision: decision.state,
        reasons: decision.reasons.into_iter().collect(),
        changed_inputs,
        fresh_outcome: reusable.then(|| prior_outcome.clone()),
        requires_rerun: !reusable,
    })
}

/// A ledger plus the dependency snapshot recorded with each of its verdicts.
///
/// The snapshots are a rebuildable projection (they can be recaptured by
/// re-running the check); the ledger entries stay the authority for the verdict.
#[derive(Default)]
pub struct RevalidatingLedger {
    pub ledger: VerdictLedger,
    snapshots: BTreeMap<VerdictKey, DependencySnapshot>,
}

impl RevalidatingLedger {
    /// Evaluate with revalidation built in.
    ///
    /// * cache miss: run the check under `config`, record the verdict **and** the
    ///   dependency snapshot taken before the run;
    /// * cache hit with an unchanged snapshot: reuse it, no check run;
    /// * cache hit with a changed, missing, or unreadable dependency: report that
    ///   a rerun is required (`fresh_outcome = None`) without serving the stale verdict.
    pub async fn evaluate(
        &mut self,
        project: &Path,
        raw_patch: &str,
        deps: &[DeclaredDep],
        config: &LoopConfig,
    ) -> Result<RevalidationReport, RevalidationError> {
        let key = VerdictLedger::key_for_evaluation(project, raw_patch, &default_policy(), config)
            .map_err(RevalidationError::Ledger)?;

        if let Some(prior) = self.ledger.lookup(&key).cloned() {
            return match self.snapshots.get(&key) {
                Some(recorded) if recorded.matches_declarations(deps) => {
                    revalidate(&key, &prior, recorded)
                }
                Some(_) => Ok(RevalidationReport {
                    key,
                    prior_outcome: prior,
                    graph_decision: ApplicabilityState::Revalidate,
                    reasons: vec![Reason::DependencyIncomplete],
                    changed_inputs: vec!["declared dependency paths or kinds changed".into()],
                    fresh_outcome: None,
                    requires_rerun: true,
                }),
                // A verdict with no recorded dependencies cannot be shown fresh.
                None => Ok(RevalidationReport {
                    key,
                    prior_outcome: prior,
                    graph_decision: ApplicabilityState::Revalidate,
                    reasons: vec![Reason::DependencyIncomplete],
                    changed_inputs: vec!["no dependency snapshot recorded for this verdict".into()],
                    fresh_outcome: None,
                    requires_rerun: true,
                }),
            };
        }

        // Observe dependencies BEFORE running so the snapshot cannot post-date the check.
        let snapshot = DependencySnapshot::capture(deps)?;
        let verdict: Verdict = self
            .ledger
            .evaluate(project, raw_patch, &default_policy(), config)
            .await
            .map_err(RevalidationError::Evaluation)?;
        // A pre-run observation cannot establish freshness if a dependency
        // changes while the check executes. Do not publish a fresh outcome or
        // retain a snapshot for such a verdict; the ledger entry stays history.
        let checked = revalidate(&verdict.key, &verdict.outcome, &snapshot)?;
        if checked.requires_rerun {
            self.snapshots.remove(&verdict.key);
            return Ok(checked);
        }
        self.snapshots.insert(verdict.key.clone(), snapshot);
        Ok(RevalidationReport {
            key: verdict.key,
            prior_outcome: verdict.outcome.clone(),
            graph_decision: ApplicabilityState::Reusable,
            reasons: vec![],
            changed_inputs: vec![],
            fresh_outcome: Some(verdict.outcome),
            requires_rerun: false,
        })
    }

    /// Re-run a verdict that [`RevalidatingLedger::evaluate`] reported stale.
    ///
    /// Captures the dependencies first, runs the check under `config`, appends
    /// the new outcome as a later judgment for the same key (the earlier one
    /// stays in the chain), and replaces the recorded snapshot.
    pub async fn rerun(
        &mut self,
        project: &Path,
        raw_patch: &str,
        deps: &[DeclaredDep],
        config: &LoopConfig,
    ) -> Result<RevalidationReport, RevalidationError> {
        let key = VerdictLedger::key_for_evaluation(project, raw_patch, &default_policy(), config)
            .map_err(RevalidationError::Ledger)?;
        if self.ledger.lookup(&key).is_none() {
            return Err(RevalidationError::Ledger(
                "no recorded verdict to re-run".into(),
            ));
        }
        let snapshot = DependencySnapshot::capture(deps)?;
        let outcome = match llm_patch_loop::run_loop_with(
            project,
            raw_patch,
            &default_policy(),
            config,
        )
        .await
        {
            Ok(v) if v.passed => Outcome::Passed,
            Ok(v) => Outcome::Failed {
                effect_hashes: v.effect_hashes,
            },
            Err(e) => return Err(RevalidationError::Evaluation(format!("{e:?}"))),
        };
        let checked = revalidate(&key, &outcome, &snapshot)?;
        if checked.requires_rerun {
            self.snapshots.remove(&key);
            return Ok(checked);
        }
        let verdict = self
            .ledger
            .rejudge(&key, outcome)
            .map_err(RevalidationError::Ledger)?;
        self.snapshots.insert(key, snapshot);
        Ok(RevalidationReport {
            key: verdict.key,
            prior_outcome: verdict.outcome.clone(),
            graph_decision: ApplicabilityState::Reusable,
            reasons: vec![],
            changed_inputs: vec![],
            fresh_outcome: Some(verdict.outcome),
            requires_rerun: false,
        })
    }

    pub fn snapshot_for(&self, key: &VerdictKey) -> Option<&DependencySnapshot> {
        self.snapshots.get(key)
    }
}
