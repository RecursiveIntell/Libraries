//! Cluster + 2: Forge patch loop (INV-04: llm-output-parser + typed-patch +
//! sandbox-workspace + check-runner + effect-signature) + boundary-compiler +
//! claim-ledger.
//! Capability: a *content-addressed, receipted verdict cache* for model patches.
//! - Patch identity = RFC 8785 v2 digest of the edits only (patch_id, summary
//!   and notes are model noise), bound to the project and evaluation basis.
//! - A patch the model re-emits with a new uuid, a different summary or different
//!   formatting is answered from the cache with no sandbox or check run.
//! - Every verdict (pass, fail with effect-signature hashes, or policy
//!   rejection) is a ClaimAdded + SupportJudgment pair in a claim-ledger hash
//!   chain, so "this patch passed against this project state" is verifiable later.

use boundary_compiler::VersionedDigestV2;
use claim_ledger::{
    verify_ledger, ExpectedLedgerHead, LedgerEntry, LedgerEntryBuilder, LedgerEvent, SupportState,
};
use llm_patch_loop::{parse_patch, run_loop_with, LoopConfig, LoopError};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use typed_patch::PatchPolicy;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Outcome {
    Passed,
    Failed { effect_hashes: Vec<String> },
    Rejected(String),
}

/// Identity of a verdict: the project/evaluation-basis digest plus the patch digest.
/// Legacy keys contain only the project digest and remain readable as history.
///
/// Both halves are fixed-length lowercase hex (blake3 / RFC 8785 v2 digest), so
/// the rendered form `"<project>:<patch>"` can be parsed back without slicing at
/// guessed byte offsets. Externally supplied strings go through [`VerdictKey::parse`].
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct VerdictKey {
    project: String,
    patch: String,
}

impl VerdictKey {
    fn is_hex(s: &str) -> bool {
        !s.is_empty()
            && s.bytes()
                .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
    }

    pub fn new(project: String, patch: String) -> Result<Self, String> {
        if !Self::is_hex(&project) || !Self::is_hex(&patch) {
            return Err("verdict key parts must be non-empty lowercase hex".into());
        }
        Ok(Self { project, patch })
    }

    pub fn parse(raw: &str) -> Result<Self, String> {
        let (project, patch) = raw
            .split_once(':')
            .ok_or("verdict key must be '<project>:<patch>'")?;
        Self::new(project.to_owned(), patch.to_owned())
    }

    pub fn project(&self) -> &str {
        &self.project
    }

    pub fn patch(&self) -> &str {
        &self.patch
    }
}

impl std::fmt::Display for VerdictKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}:{}", self.project, self.patch)
    }
}

#[derive(Debug)]
pub struct Verdict {
    pub key: VerdictKey,
    pub outcome: Outcome,
    pub from_cache: bool,
}

#[derive(Default)]
pub struct VerdictLedger {
    cache: BTreeMap<VerdictKey, Outcome>,
    pub entries: Vec<LedgerEntry>,
    pub check_runs: usize,
}

fn hex_of(d: &VersionedDigestV2) -> String {
    serde_json::to_value(d)
        .ok()
        .and_then(|v| v["digest"].as_str().map(str::to_owned))
        .unwrap_or_default()
}

/// Directories that never contribute to a project's identity.
const SKIPPED_DIRS: [&str; 2] = [".git", "target"];

/// blake3 over (relative path, content) of every file under `dir`, recursively,
/// in sorted relative-path order.
///
/// Identity covers the whole tree (not just top-level files), so an edit
/// anywhere changes the key. Symlinks are never followed: a link contributes its
/// *target text*, tagged so it cannot collide with a regular file. `.git` and
/// `target` are skipped. Any I/O error is returned, never a panic, and never
/// silently skipped (a file we could not read must not be treated as unchanged).
pub fn project_digest(dir: &Path) -> Result<String, String> {
    fn walk(root: &Path, dir: &Path, out: &mut Vec<(String, PathBuf)>) -> Result<(), String> {
        let entries =
            std::fs::read_dir(dir).map_err(|e| format!("read_dir {}: {e}", dir.display()))?;
        for entry in entries {
            let entry = entry.map_err(|e| format!("read_dir entry in {}: {e}", dir.display()))?;
            let path = entry.path();
            let kind = entry
                .file_type()
                .map_err(|e| format!("file_type {}: {e}", path.display()))?;
            let name = entry.file_name().to_string_lossy().into_owned();
            if kind.is_dir() {
                if SKIPPED_DIRS.contains(&name.as_str()) {
                    continue;
                }
                walk(root, &path, out)?;
            } else {
                let rel = path
                    .strip_prefix(root)
                    .map_err(|e| format!("strip_prefix {}: {e}", path.display()))?
                    .to_string_lossy()
                    .replace('\\', "/");
                out.push((rel, path));
            }
        }
        Ok(())
    }

    let mut files = Vec::new();
    walk(dir, dir, &mut files)?;
    files.sort();
    let mut h = blake3::Hasher::new();
    for (rel, path) in files {
        let meta = std::fs::symlink_metadata(&path)
            .map_err(|e| format!("stat {}: {e}", path.display()))?;
        h.update(rel.as_bytes());
        h.update(b"\0");
        if meta.file_type().is_symlink() {
            let target = std::fs::read_link(&path)
                .map_err(|e| format!("readlink {}: {e}", path.display()))?;
            h.update(b"L\0");
            h.update(target.to_string_lossy().as_bytes());
        } else {
            h.update(b"F\0");
            h.update(&std::fs::read(&path).map_err(|e| format!("read {}: {e}", path.display()))?);
        }
        h.update(b"\0");
    }
    Ok(h.finalize().to_hex().to_string())
}

/// Canonical identity of a patch: edits only.
pub fn patch_digest(raw: &str) -> Result<String, String> {
    let p = parse_patch(raw).map_err(|e| format!("{e:?}"))?;
    let mut v = serde_json::to_value(&p).map_err(|e| e.to_string())?;
    if let Some(o) = v.as_object_mut() {
        o.remove("patch_id");
        o.remove("summary");
        o.remove("notes");
    }
    Ok(hex_of(
        &VersionedDigestV2::compute(&v).map_err(|e| e.to_string())?,
    ))
}

impl VerdictLedger {
    pub fn head(&self) -> ExpectedLedgerHead {
        self.entries
            .last()
            .map_or(ExpectedLedgerHead::empty(), |e| {
                ExpectedLedgerHead::new(e.sequence, e.entry_digest.clone())
            })
    }

    fn next(&self) -> LedgerEntryBuilder {
        LedgerEntryBuilder::new(
            self.entries.len() as u64 + 1,
            self.entries.last().map(|e| e.entry_digest.clone()),
        )
    }

    /// Rebuild the ledger and its verdict cache from persisted entries (e.g. a
    /// JSONL file). The chain is verified first; the caller should also compare
    /// `head()` with an externally pinned head. The cache is a projection of the
    /// chain: anything that cannot be parsed back into a typed key or outcome is
    /// an error, never a panic and never a silently dropped verdict.
    pub fn from_entries(entries: Vec<LedgerEntry>) -> Result<Self, String> {
        if let Some(last) = entries.last() {
            verify_ledger(
                &entries,
                &ExpectedLedgerHead::new(last.sequence, last.entry_digest.clone()),
            )
            .map_err(|e| format!("{e:?}"))?;
        }
        let mut cache = BTreeMap::new();
        let mut keys: BTreeMap<String, (VerdictKey, String)> = BTreeMap::new();
        for e in &entries {
            match &e.event {
                LedgerEvent::ClaimAdded {
                    claim_id,
                    source_id,
                    span_id,
                    normalized_claim,
                } => {
                    let key = VerdictKey::new(source_id.clone(), span_id.clone())
                        .map_err(|why| format!("claim {claim_id}: {why}"))?;
                    keys.insert(claim_id.clone(), (key, normalized_claim.clone()));
                }
                LedgerEvent::SupportJudgment {
                    claim_id,
                    evidence_bundle_ref,
                    support_state,
                    ..
                } => {
                    let (key, text) = keys
                        .get(claim_id)
                        .cloned()
                        .ok_or("judgment without claim")?;
                    let outcome = match support_state {
                        SupportState::Supported => Outcome::Passed,
                        SupportState::Contradicted => Outcome::Failed {
                            effect_hashes: evidence_bundle_ref
                                .split(',')
                                .filter(|h| !h.is_empty())
                                .map(str::to_owned)
                                .collect(),
                        },
                        _ => Outcome::Rejected(
                            text.split_once("rejected: ")
                                .map(|x| x.1.to_string())
                                .unwrap_or(text),
                        ),
                    };
                    cache.insert(key, outcome);
                }
                _ => {}
            }
        }
        Ok(Self {
            cache,
            entries,
            check_runs: 0,
        })
    }

    /// Legacy unscoped identity, for historical lookup only.
    /// Never use this key to authorize reuse in an evaluation.
    pub fn key_for(project: &Path, raw: &str) -> Result<VerdictKey, String> {
        VerdictKey::new(project_digest(project)?, patch_digest(raw)?)
    }

    /// Versioned evaluation identity. Domain separation prevents old unscoped
    /// verdicts from matching a new evaluation. The project half binds the
    /// requested policy and execution configuration; the patch half remains
    /// the canonical edit digest. Existing ledger entries are not rewritten.
    ///
    /// This covers requested configuration, not the resolved runtime/image or
    /// undeclared external inputs. A cache hit is not a containment receipt.
    pub fn key_for_evaluation(
        project: &Path,
        raw: &str,
        policy: &PatchPolicy,
        config: &LoopConfig,
    ) -> Result<VerdictKey, String> {
        if matches!(&config.execution, llm_patch_loop::Execution::Refuse) {
            return Err("no execution backend configured; refusing evaluation".into());
        }
        let PatchPolicy {
            forbidden_paths,
            allow_test_modifications,
            max_files_changed,
            max_total_lines_changed,
            max_lines_changed_per_file,
        } = policy;
        let basis = serde_json::json!({
            // v2: the policy compares plain, case-folded paths. A v1 pass was judged by looser
            // rules, so it is not reused.
            "schema": "patch-verdict-evaluation/v2",
            "project_digest": project_digest(project)?,
            "policy": {
                "forbidden_paths": forbidden_paths,
                "allow_test_modifications": allow_test_modifications,
                "max_files_changed": max_files_changed,
                "max_total_lines_changed": max_total_lines_changed,
                "max_lines_changed_per_file": max_lines_changed_per_file,
            },
            "execution": config.evaluation_basis(),
        });
        let digest = hex_of(&VersionedDigestV2::compute(&basis).map_err(|e| e.to_string())?);
        VerdictKey::new(digest, patch_digest(raw)?)
    }

    /// A cached verdict, if any (no check run).
    pub fn lookup(&self, key: &VerdictKey) -> Option<&Outcome> {
        self.cache.get(key)
    }

    /// Record an outcome produced elsewhere (e.g. by a repair loop or a queue
    /// worker) as ClaimAdded + SupportJudgment, and cache it. Idempotent: a key
    /// already in the cache is returned as-is.
    pub fn record(&mut self, key: VerdictKey, outcome: Outcome) -> Result<Verdict, String> {
        if let Some(o) = self.cache.get(&key) {
            return Ok(Verdict {
                key,
                outcome: o.clone(),
                from_cache: true,
            });
        }
        let (claim, state, evidence) = match &outcome {
            Outcome::Passed => (
                "passed".to_string(),
                SupportState::Supported,
                "check_ok".to_string(),
            ),
            Outcome::Failed { effect_hashes } => (
                "failed".to_string(),
                SupportState::Contradicted,
                effect_hashes.join(","),
            ),
            Outcome::Rejected(w) => (
                format!("rejected: {w}"),
                SupportState::Unsupported,
                "policy".to_string(),
            ),
        };
        let claim_id = format!(
            "pv_{}",
            &blake3::hash(key.to_string().as_bytes()).to_hex()[..24]
        );
        let summary: String = key.patch().chars().take(16).collect();
        let e1 = self
            .next()
            .add_claim(
                &claim_id,
                key.project(),
                key.patch(),
                &format!("patch {summary} {claim}"),
            )
            .map_err(|e| e.to_string())?;
        self.entries.push(e1);
        let e2 = self
            .next()
            .add_support_judgment(
                &format!("sj_{}", &claim_id[3..]),
                &claim_id,
                &evidence,
                state,
                "sandboxed_check_run",
            )
            .map_err(|e| e.to_string())?;
        self.entries.push(e2);
        self.cache.insert(key.clone(), outcome.clone());
        Ok(Verdict {
            key,
            outcome,
            from_cache: false,
        })
    }

    /// Append a newer judgment for a key that already has a verdict, e.g. after
    /// a revalidation found the earlier one stale and the check was re-run.
    ///
    /// Append-only: the earlier judgment stays in the chain as history and the
    /// **last** judgment for a claim wins, both here and when the cache is
    /// rebuilt with [`VerdictLedger::from_entries`]. Only `Passed` and `Failed`
    /// can be re-judged; a policy `Rejected` verdict is specific to its policy
    /// basis. A changed policy requires a new evaluation key.
    pub fn rejudge(&mut self, key: &VerdictKey, outcome: Outcome) -> Result<Verdict, String> {
        if !self.cache.contains_key(key) {
            return Err("cannot re-judge a key with no recorded verdict".into());
        }
        let (state, evidence) = match &outcome {
            Outcome::Passed => (SupportState::Supported, "check_ok".to_string()),
            Outcome::Failed { effect_hashes } => {
                (SupportState::Contradicted, effect_hashes.join(","))
            }
            Outcome::Rejected(_) => return Err("a policy rejection cannot be re-judged".into()),
        };
        if matches!(self.cache.get(key), Some(Outcome::Rejected(_))) {
            return Err("a policy rejection cannot be re-judged".into());
        }
        let claim_id = format!(
            "pv_{}",
            &blake3::hash(key.to_string().as_bytes()).to_hex()[..24]
        );
        let judgment_id = format!("sj_{}_{}", &claim_id[3..], self.entries.len());
        let entry = self
            .next()
            .add_support_judgment(
                &judgment_id,
                &claim_id,
                &evidence,
                state,
                "sandboxed_check_rerun",
            )
            .map_err(|e| e.to_string())?;
        self.entries.push(entry);
        self.cache.insert(key.clone(), outcome.clone());
        Ok(Verdict {
            key: key.clone(),
            outcome,
            from_cache: false,
        })
    }

    /// Evaluate `raw` against `project`. `config` decides how (and whether) the
    /// patched check may execute; see [`LoopConfig`]. A refusal is an `Err`, not
    /// a cached verdict, so a missing sandbox is never remembered as "failed".
    pub async fn evaluate(
        &mut self,
        project: &Path,
        raw: &str,
        policy: &PatchPolicy,
        config: &LoopConfig,
    ) -> Result<Verdict, String> {
        let key = Self::key_for_evaluation(project, raw, policy, config)?;
        if let Some(o) = self.cache.get(&key) {
            return Ok(Verdict {
                key,
                outcome: o.clone(),
                from_cache: true,
            });
        }
        let outcome = match run_loop_with(project, raw, policy, config).await {
            Ok(v) => {
                self.check_runs += 1;
                if v.passed {
                    Outcome::Passed
                } else {
                    Outcome::Failed {
                        effect_hashes: v.effect_hashes,
                    }
                }
            }
            Err(LoopError::Policy(why)) => Outcome::Rejected(why.join("; ")),
            Err(e) => return Err(format!("{e:?}")),
        };
        self.record(key, outcome)
    }
}
