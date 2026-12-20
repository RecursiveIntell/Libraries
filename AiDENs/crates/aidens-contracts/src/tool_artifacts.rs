//! Repository, patch, command, sandbox, and packet artifacts.
//!
//! Tool outputs are local operator receipts; repository contents and package truth remain separately verified.

use super::*;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct RepoReadReportV1 {
    pub receipt_id: ArtifactId,
    pub kind: ArtifactKindV1,
    pub tool_id: String,
    pub sandbox_root: String,
    pub requested_path: String,
    pub resolved_path: String,
    pub bytes: u64,
    pub content_digest: DisplayDigestV1,
    pub allowed: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub reason_codes: Vec<String>,
    pub read_at: DateTime<Utc>,
}

impl RepoReadReportV1 {
    pub fn allowed(
        sandbox_root: impl Into<String>,
        requested_path: impl Into<String>,
        resolved_path: impl Into<String>,
        bytes: u64,
        content: &str,
    ) -> Self {
        let sandbox_root = sandbox_root.into();
        let requested_path = requested_path.into();
        let resolved_path = resolved_path.into();
        let content_digest = DisplayDigestV1::for_text(content);
        let receipt_id = RecordIdMaterial::new("repo-read")
            .part("allowed")
            .part(&sandbox_root)
            .part(&requested_path)
            .part(&resolved_path)
            .part(bytes.to_string())
            .part(&content_digest.digest)
            .id();
        Self {
            receipt_id,
            kind: ArtifactKindV1::RepoRead,
            tool_id: "aidens:repo-read:1".into(),
            sandbox_root,
            requested_path,
            resolved_path,
            bytes,
            content_digest,
            allowed: true,
            reason_codes: vec!["sandbox-read-allowed".into()],
            read_at: Utc::now(),
        }
    }

    pub fn denied(
        sandbox_root: impl Into<String>,
        requested_path: impl Into<String>,
        reason: impl Into<String>,
    ) -> Self {
        let reason = reason.into();
        let sandbox_root = sandbox_root.into();
        let requested_path = requested_path.into();
        let receipt_id = RecordIdMaterial::new("repo-read")
            .part("denied")
            .part(&sandbox_root)
            .part(&requested_path)
            .part(&reason)
            .id();
        Self {
            receipt_id,
            kind: ArtifactKindV1::RepoRead,
            tool_id: "aidens:repo-read:1".into(),
            sandbox_root,
            requested_path,
            resolved_path: String::new(),
            bytes: 0,
            content_digest: DisplayDigestV1::for_text(""),
            allowed: false,
            reason_codes: vec![reason],
            read_at: Utc::now(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct RepoListEntryV1 {
    pub path: String,
    pub entry_kind: String,
    pub bytes: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct RepoListReportV1 {
    pub receipt_id: ArtifactId,
    pub kind: ArtifactKindV1,
    pub tool_id: String,
    pub sandbox_root: String,
    pub requested_path: String,
    pub entries: Vec<RepoListEntryV1>,
    pub listing_digest: DisplayDigestV1,
    #[serde(default)]
    pub total_entries: usize,
    #[serde(default)]
    pub returned_entries: usize,
    #[serde(default)]
    pub truncated: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub full_listing_digest: Option<DisplayDigestV1>,
    pub allowed: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub reason_codes: Vec<String>,
    pub listed_at: DateTime<Utc>,
}

impl RepoListReportV1 {
    pub fn allowed(
        sandbox_root: impl Into<String>,
        requested_path: impl Into<String>,
        entries: Vec<RepoListEntryV1>,
    ) -> Self {
        Self::allowed_with_full_listing(
            sandbox_root,
            requested_path,
            entries.clone(),
            entries.len(),
            DisplayDigestV1::for_json_value(
                &serde_json::to_value(&entries).unwrap_or(serde_json::Value::Null),
            ),
        )
    }

    pub fn allowed_with_full_listing(
        sandbox_root: impl Into<String>,
        requested_path: impl Into<String>,
        entries: Vec<RepoListEntryV1>,
        total_entries: usize,
        full_listing_digest: DisplayDigestV1,
    ) -> Self {
        let listing = serde_json::to_value(&entries).unwrap_or(serde_json::Value::Null);
        let returned_entries = entries.len();
        let truncated = returned_entries < total_entries;
        let sandbox_root = sandbox_root.into();
        let requested_path = requested_path.into();
        let listing_digest = DisplayDigestV1::for_json_value(&listing);
        let receipt_id = RecordIdMaterial::new("repo-list")
            .part("allowed")
            .part(&sandbox_root)
            .part(&requested_path)
            .parts(entries.iter().map(|entry| {
                format!(
                    "{}\u{1f}{}\u{1f}{:?}",
                    entry.path, entry.entry_kind, entry.bytes
                )
            }))
            .part(&listing_digest.digest)
            .part(total_entries.to_string())
            .part(&full_listing_digest.digest)
            .id();
        Self {
            receipt_id,
            kind: ArtifactKindV1::RepoList,
            tool_id: "aidens:repo-list:1".into(),
            sandbox_root,
            requested_path,
            entries,
            listing_digest,
            total_entries,
            returned_entries,
            truncated,
            full_listing_digest: Some(full_listing_digest),
            allowed: true,
            reason_codes: if truncated {
                vec![
                    "sandbox-list-allowed".into(),
                    "repo-list-truncated-with-full-digest".into(),
                ]
            } else {
                vec!["sandbox-list-allowed".into()]
            },
            listed_at: Utc::now(),
        }
    }

    pub fn denied(
        sandbox_root: impl Into<String>,
        requested_path: impl Into<String>,
        reason: impl Into<String>,
    ) -> Self {
        let sandbox_root = sandbox_root.into();
        let requested_path = requested_path.into();
        let reason = reason.into();
        let receipt_id = RecordIdMaterial::new("repo-list")
            .part("denied")
            .part(&sandbox_root)
            .part(&requested_path)
            .part(&reason)
            .id();
        Self {
            receipt_id,
            kind: ArtifactKindV1::RepoList,
            tool_id: "aidens:repo-list:1".into(),
            sandbox_root,
            requested_path,
            entries: Vec::new(),
            listing_digest: DisplayDigestV1::for_json_value(&serde_json::json!([])),
            total_entries: 0,
            returned_entries: 0,
            truncated: false,
            full_listing_digest: Some(DisplayDigestV1::for_json_value(&serde_json::json!([]))),
            allowed: false,
            reason_codes: vec![reason],
            listed_at: Utc::now(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct PatchProposalV1 {
    pub proposal_id: ArtifactId,
    pub kind: ArtifactKindV1,
    pub summary: String,
    pub unified_diff: String,
    pub touched_paths: Vec<String>,
    pub diff_digest: DisplayDigestV1,
    pub mutates_files: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub reason_codes: Vec<String>,
    pub proposed_at: DateTime<Utc>,
}

impl PatchProposalV1 {
    pub fn new(
        summary: impl Into<String>,
        unified_diff: impl Into<String>,
        touched_paths: Vec<String>,
    ) -> Self {
        let unified_diff = unified_diff.into();
        let summary = summary.into();
        let diff_digest = DisplayDigestV1::for_text(&unified_diff);
        let touched_paths = sorted_unique_strings(touched_paths);
        let proposal_id = RecordIdMaterial::new("patch-proposal")
            .part(&summary)
            .part(&diff_digest.digest)
            .parts(&touched_paths)
            .id();
        Self {
            proposal_id,
            kind: ArtifactKindV1::PatchProposal,
            summary,
            diff_digest,
            unified_diff,
            touched_paths,
            mutates_files: false,
            reason_codes: vec!["proposal-only-no-file-mutation".into()],
            proposed_at: Utc::now(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct PatchApplyReportV1 {
    pub receipt_id: ArtifactId,
    pub kind: ArtifactKindV1,
    pub tool_id: String,
    pub sandbox_root: String,
    pub proposal_id: Option<ArtifactId>,
    pub permit_grant_id: Option<ArtifactId>,
    pub permit_use_receipt_id: Option<ArtifactId>,
    pub touched_paths: Vec<String>,
    pub input_digest: DisplayDigestV1,
    pub before_digests: BTreeMap<String, DisplayDigestV1>,
    pub after_digests: BTreeMap<String, DisplayDigestV1>,
    pub applied: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub changed_files: Vec<String>,
    #[serde(default)]
    pub dry_run_checked: bool,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub semantic_status: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub failure_kind: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub rollback_advice: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub reason_codes: Vec<String>,
    pub applied_at: DateTime<Utc>,
}

fn digest_map_parts(digests: &BTreeMap<String, DisplayDigestV1>) -> Vec<String> {
    digests
        .iter()
        .map(|(path, digest)| format!("{path}\u{1f}{}", digest.digest))
        .collect()
}

struct PatchApplyIdInput<'a> {
    mode: &'a str,
    sandbox_root: &'a str,
    input_digest: &'a DisplayDigestV1,
    touched_paths: &'a [String],
    before_digests: &'a BTreeMap<String, DisplayDigestV1>,
    after_digests: &'a BTreeMap<String, DisplayDigestV1>,
    permit_grant_id: Option<&'a ArtifactId>,
    permit_use_receipt_id: Option<&'a ArtifactId>,
    outcome: &'a [&'a str],
}

fn patch_apply_receipt_id(input: PatchApplyIdInput<'_>) -> ArtifactId {
    RecordIdMaterial::new("patch-apply")
        .part(input.mode)
        .part(input.sandbox_root)
        .part(&input.input_digest.digest)
        .parts(input.touched_paths)
        .parts(digest_map_parts(input.before_digests))
        .parts(digest_map_parts(input.after_digests))
        .opt(input.permit_grant_id.map(ArtifactId::as_str))
        .opt(input.permit_use_receipt_id.map(ArtifactId::as_str))
        .parts(input.outcome)
        .id()
}

impl PatchApplyReportV1 {
    pub fn new(
        sandbox_root: impl Into<String>,
        input: &serde_json::Value,
        touched_paths: Vec<String>,
        before_digests: BTreeMap<String, DisplayDigestV1>,
        after_digests: BTreeMap<String, DisplayDigestV1>,
        permit_grant_id: Option<ArtifactId>,
        permit_use_receipt_id: Option<ArtifactId>,
    ) -> Self {
        let sandbox_root = sandbox_root.into();
        let input_digest = DisplayDigestV1::for_json_value(input);
        let sorted_touched_paths = sorted_unique_strings(touched_paths.clone());
        let receipt_id = patch_apply_receipt_id(PatchApplyIdInput {
            mode: "applied",
            sandbox_root: &sandbox_root,
            input_digest: &input_digest,
            touched_paths: &sorted_touched_paths,
            before_digests: &before_digests,
            after_digests: &after_digests,
            permit_grant_id: permit_grant_id.as_ref(),
            permit_use_receipt_id: permit_use_receipt_id.as_ref(),
            outcome: &["patch-applied-with-explicit-permit"],
        });
        Self {
            receipt_id,
            kind: ArtifactKindV1::PatchApply,
            tool_id: "aidens:patch-apply:1".into(),
            sandbox_root,
            proposal_id: None,
            permit_grant_id,
            permit_use_receipt_id,
            touched_paths: sorted_touched_paths,
            input_digest,
            before_digests,
            after_digests,
            applied: true,
            changed_files: sorted_unique_strings(touched_paths),
            dry_run_checked: true,
            semantic_status: "exact_check".into(),
            failure_kind: None,
            rollback_advice: vec![
                "Use before_digests to verify the pre-apply state before manual rollback.".into(),
                "Reconstruct prior file contents from version control or the original sandbox fixture.".into(),
            ],
            reason_codes: vec!["patch-applied-with-explicit-permit".into()],
            applied_at: Utc::now(),
        }
    }

    pub fn checked(
        sandbox_root: impl Into<String>,
        input: &serde_json::Value,
        touched_paths: Vec<String>,
        before_digests: BTreeMap<String, DisplayDigestV1>,
        after_digests: BTreeMap<String, DisplayDigestV1>,
        permit_grant_id: Option<ArtifactId>,
        permit_use_receipt_id: Option<ArtifactId>,
    ) -> Self {
        let sandbox_root = sandbox_root.into();
        let input_digest = DisplayDigestV1::for_json_value(input);
        let sorted_touched_paths = sorted_unique_strings(touched_paths.clone());
        let receipt_id = patch_apply_receipt_id(PatchApplyIdInput {
            mode: "checked",
            sandbox_root: &sandbox_root,
            input_digest: &input_digest,
            touched_paths: &sorted_touched_paths,
            before_digests: &before_digests,
            after_digests: &after_digests,
            permit_grant_id: permit_grant_id.as_ref(),
            permit_use_receipt_id: permit_use_receipt_id.as_ref(),
            outcome: &["patch-validated-without-application"],
        });
        Self {
            receipt_id,
            kind: ArtifactKindV1::PatchApply,
            tool_id: "aidens:patch-apply:1".into(),
            sandbox_root,
            proposal_id: None,
            permit_grant_id,
            permit_use_receipt_id,
            touched_paths: sorted_touched_paths,
            input_digest,
            before_digests,
            after_digests,
            applied: false,
            changed_files: sorted_unique_strings(touched_paths),
            dry_run_checked: true,
            semantic_status: "exact_check".into(),
            failure_kind: None,
            rollback_advice: vec![
                "No rollback required; check_only mode did not mutate files.".into(),
            ],
            reason_codes: vec!["patch-validated-without-application".into()],
            applied_at: Utc::now(),
        }
    }

    pub fn denied(
        sandbox_root: impl Into<String>,
        input: &serde_json::Value,
        reason: impl Into<String>,
    ) -> Self {
        Self::denied_with_details(
            sandbox_root,
            input,
            reason,
            "invalid-patch",
            Vec::new(),
            None,
            None,
        )
    }

    pub fn denied_with_details(
        sandbox_root: impl Into<String>,
        input: &serde_json::Value,
        reason: impl Into<String>,
        failure_kind: impl Into<String>,
        touched_paths: Vec<String>,
        permit_grant_id: Option<ArtifactId>,
        permit_use_receipt_id: Option<ArtifactId>,
    ) -> Self {
        let sandbox_root = sandbox_root.into();
        let input_digest = DisplayDigestV1::for_json_value(input);
        let sorted_touched_paths = sorted_unique_strings(touched_paths.clone());
        let reason = reason.into();
        let failure_kind = failure_kind.into();
        let receipt_id = patch_apply_receipt_id(PatchApplyIdInput {
            mode: "denied",
            sandbox_root: &sandbox_root,
            input_digest: &input_digest,
            touched_paths: &sorted_touched_paths,
            before_digests: &BTreeMap::new(),
            after_digests: &BTreeMap::new(),
            permit_grant_id: permit_grant_id.as_ref(),
            permit_use_receipt_id: permit_use_receipt_id.as_ref(),
            outcome: &[&failure_kind, &reason],
        });
        Self {
            receipt_id,
            kind: ArtifactKindV1::PatchApply,
            tool_id: "aidens:patch-apply:1".into(),
            sandbox_root,
            proposal_id: None,
            permit_grant_id,
            permit_use_receipt_id,
            touched_paths: sorted_touched_paths,
            input_digest,
            before_digests: BTreeMap::new(),
            after_digests: BTreeMap::new(),
            applied: false,
            changed_files: sorted_unique_strings(touched_paths),
            dry_run_checked: true,
            semantic_status: "failed_exact_check".into(),
            failure_kind: Some(failure_kind),
            rollback_advice: vec![
                "No files were written by this failed-closed patch attempt.".into(),
                "Regenerate a single-file unified diff with unique removal context before retrying.".into(),
            ],
            reason_codes: vec![reason],
            applied_at: Utc::now(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct CommandRunReportV1 {
    pub receipt_id: ArtifactId,
    pub kind: ArtifactKindV1,
    pub tool_id: String,
    pub sandbox_root: String,
    pub command: Vec<String>,
    pub permit_grant_id: Option<ArtifactId>,
    pub permit_use_receipt_id: Option<ArtifactId>,
    pub allowed_by_policy: bool,
    pub exit_code: Option<i32>,
    pub stdout_digest: DisplayDigestV1,
    pub stderr_digest: DisplayDigestV1,
    pub stdout_bytes: usize,
    pub stderr_bytes: usize,
    pub timed_out: bool,
    pub succeeded: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub reason_codes: Vec<String>,
    pub started_at: DateTime<Utc>,
    pub completed_at: DateTime<Utc>,
}

impl CommandRunReportV1 {
    pub fn completed(
        sandbox_root: impl Into<String>,
        command: Vec<String>,
        permit_grant_id: Option<ArtifactId>,
        permit_use_receipt_id: Option<ArtifactId>,
        exit_code: Option<i32>,
        stdout: &str,
        stderr: &str,
    ) -> Self {
        let succeeded = exit_code == Some(0);
        let sandbox_root = sandbox_root.into();
        let stdout_digest = DisplayDigestV1::for_text(stdout);
        let stderr_digest = DisplayDigestV1::for_text(stderr);
        let receipt_id = RecordIdMaterial::new("command-run")
            .part("completed")
            .part(&sandbox_root)
            .parts(&command)
            .opt(permit_grant_id.as_ref().map(ArtifactId::as_str))
            .opt(permit_use_receipt_id.as_ref().map(ArtifactId::as_str))
            .debug(&exit_code)
            .part(&stdout_digest.digest)
            .part(&stderr_digest.digest)
            .id();
        Self {
            receipt_id,
            kind: ArtifactKindV1::CommandRun,
            tool_id: "aidens:run-checks:1".into(),
            sandbox_root,
            command,
            permit_grant_id,
            permit_use_receipt_id,
            allowed_by_policy: true,
            exit_code,
            stdout_digest,
            stderr_digest,
            stdout_bytes: stdout.len(),
            stderr_bytes: stderr.len(),
            timed_out: false,
            succeeded,
            reason_codes: if succeeded {
                vec!["allowed-check-command-succeeded".into()]
            } else {
                vec!["allowed-check-command-failed".into()]
            },
            started_at: Utc::now(),
            completed_at: Utc::now(),
        }
    }

    pub fn blocked(
        sandbox_root: impl Into<String>,
        command: Vec<String>,
        reason: impl Into<String>,
    ) -> Self {
        let now = Utc::now();
        let sandbox_root = sandbox_root.into();
        let reason = reason.into();
        let receipt_id = RecordIdMaterial::new("command-run")
            .part("blocked")
            .part(&sandbox_root)
            .parts(&command)
            .part(&reason)
            .id();
        Self {
            receipt_id,
            kind: ArtifactKindV1::CommandRun,
            tool_id: "aidens:run-checks:1".into(),
            sandbox_root,
            command,
            permit_grant_id: None,
            permit_use_receipt_id: None,
            allowed_by_policy: false,
            exit_code: None,
            stdout_digest: DisplayDigestV1::for_text(""),
            stderr_digest: DisplayDigestV1::for_text(""),
            stdout_bytes: 0,
            stderr_bytes: 0,
            timed_out: false,
            succeeded: false,
            reason_codes: vec![reason],
            started_at: now,
            completed_at: now,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SandboxCapabilityTruthV1 {
    pub truth_id: ArtifactId,
    pub kind: ArtifactKindV1,
    pub sandbox_root: String,
    pub denied_prefixes: Vec<String>,
    pub symlink_policy: String,
    pub env_allowlist: Vec<String>,
    pub network_policy: String,
    pub process_timeout_millis: u64,
    pub write_requires_permit: bool,
    pub shell_requires_permit: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub reason_codes: Vec<String>,
    pub checked_at: DateTime<Utc>,
}

impl SandboxCapabilityTruthV1 {
    pub fn coding_default(sandbox_root: impl Into<String>) -> Self {
        let sandbox_root = sandbox_root.into();
        let truth_id = RecordIdMaterial::new("sandbox-truth")
            .part("coding-default")
            .part(&sandbox_root)
            .id();
        Self {
            truth_id,
            kind: ArtifactKindV1::SandboxTruth,
            sandbox_root,
            denied_prefixes: vec![
                ".ssh".into(),
                ".gnupg".into(),
                ".cargo".into(),
                ".recall".into(),
                ".password-store".into(),
            ],
            symlink_policy: "canonicalize-and-require-within-root".into(),
            env_allowlist: vec!["PATH".into(), "CARGO_HOME".into(), "RUSTUP_HOME".into()],
            network_policy: "disabled".into(),
            process_timeout_millis: 120_000,
            write_requires_permit: true,
            shell_requires_permit: true,
            reason_codes: vec![
                "no-shell-file-write-or-network-by-default".into(),
                "side-effects-require-scoped-permit".into(),
            ],
            checked_at: Utc::now(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct CodexPacketV1 {
    pub packet_id: ArtifactId,
    pub kind: ArtifactKindV1,
    pub current_pass: String,
    pub next_pass: String,
    pub source_basis: String,
    pub issue: String,
    pub source_map: Vec<String>,
    pub changed_files: Vec<String>,
    pub commands_run: Vec<CommandRunReportV1>,
    pub receipt_ids: Vec<ArtifactId>,
    pub blockers: Vec<String>,
    pub notes: Vec<String>,
    pub generated_at: DateTime<Utc>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CodexPacketInputV1 {
    pub current_pass: String,
    pub next_pass: String,
    pub issue: String,
    pub source_map: Vec<String>,
    pub changed_files: Vec<String>,
    pub commands_run: Vec<CommandRunReportV1>,
    pub receipt_ids: Vec<ArtifactId>,
    pub blockers: Vec<String>,
    pub notes: Vec<String>,
}

impl CodexPacketV1 {
    pub fn new(input: CodexPacketInputV1) -> Self {
        let source_map = sorted_unique_strings(input.source_map);
        let changed_files = sorted_unique_strings(input.changed_files);
        let packet_id = RecordIdMaterial::new("codex-packet")
            .part(&input.current_pass)
            .part(&input.next_pass)
            .part(&input.issue)
            .parts(&source_map)
            .parts(&changed_files)
            .ids(input.commands_run.iter().map(|command| &command.receipt_id))
            .ids(&input.receipt_ids)
            .parts(&input.blockers)
            .parts(&input.notes)
            .id();
        Self {
            packet_id,
            kind: ArtifactKindV1::CodexPacket,
            current_pass: input.current_pass,
            next_pass: input.next_pass,
            source_basis: "SOURCE_BASIS.md".into(),
            issue: input.issue,
            source_map,
            changed_files,
            commands_run: input.commands_run,
            receipt_ids: input.receipt_ids,
            blockers: input.blockers,
            notes: input.notes,
            generated_at: Utc::now(),
        }
    }

    pub fn has_resume_context(&self) -> bool {
        !self.current_pass.trim().is_empty()
            && !self.next_pass.trim().is_empty()
            && !self.source_basis.trim().is_empty()
            && !self.issue.trim().is_empty()
            && !self.source_map.is_empty()
    }
}
