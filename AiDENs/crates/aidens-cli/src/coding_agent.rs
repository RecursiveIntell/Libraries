use super::*;

pub fn run_coding_agent_command(
    config: &str,
    out: Option<String>,
    permit_json: Option<String>,
) -> Result<String> {
    let config_path = resolve_cli_path(config)?;
    let loaded = load_config_file(&config_path).with_context(|| {
        format!(
            "failed to load coding-agent config {}",
            config_path.display()
        )
    })?;
    let cfg = loaded.config;
    if cfg.profile_id.as_deref() != Some("coding-agent") {
        bail!("run-coding-agent requires profile_id = \"coding-agent\"");
    }

    let config_root = config_path.parent().unwrap_or_else(|| Path::new("."));
    let sandbox_root = cfg
        .tools
        .sandbox_root
        .as_deref()
        .map(|root| resolve_against_root(root, config_root))
        .unwrap_or_else(|| config_root.to_path_buf())
        .canonicalize()
        .with_context(|| "coding-agent sandbox_root must exist")?;
    let run_id = format!("{}-coding-agent-local", receipt_store_segment(&cfg.app_id));
    let out_dir = out
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("target/p24/runs").join(&run_id));
    let out_dir = resolve_output_path(out_dir)?;
    std::fs::create_dir_all(&out_dir)
        .with_context(|| format!("failed to create output directory {}", out_dir.display()))?;
    let receipt_root = out_dir.join("receipts");
    let canonical_log = CanonicalEventLog::open(CanonicalEventLogConfig::for_root(&receipt_root))?;

    let registry = ToolRegistryV1::safe_coding_with_dispatchers(&sandbox_root)?;
    let exposure = registry.plan_exposure(
        &ToolExposurePolicyV1::coding_agent_default()
            .with_sandbox_root(sandbox_root.display().to_string()),
    );
    let runtime = tokio::runtime::Runtime::new()?;
    let read_path = coding_agent_read_path(&sandbox_root)?;
    let search_query = coding_agent_search_query(&cfg.app_id);
    let diff = coding_agent_patch_diff(&sandbox_root, &read_path)?;
    let permit_policy = permit_json
        .as_deref()
        .map(permit_policy_from_json)
        .transpose()?
        .unwrap_or_default();
    let dispatcher = ToolDispatcher::new(registry).with_permit_policy(permit_policy);

    let mut tool_reports = Vec::new();
    let mut canonical_records = Vec::new();
    for (label, tool_id, input) in [
        (
            "repo_list",
            "aidens:repo-list:1",
            serde_json::json!({ "path": ".", "max_entries": 50 }),
        ),
        (
            "repo_read",
            "aidens:repo-read:1",
            serde_json::json!({ "path": read_path }),
        ),
        (
            "repo_search",
            "aidens:repo-search:1",
            serde_json::json!({ "query": search_query, "path": "." }),
        ),
        (
            "file_status",
            "aidens:file-stat:1",
            serde_json::json!({ "path": "." }),
        ),
        (
            "patch_propose",
            "aidens:patch-propose:1",
            serde_json::json!({
                "summary": "P24 fixture patch proposal; proposal only unless a scoped permit is supplied",
                "diff": diff.clone(),
            }),
        ),
        (
            "patch_apply_permit_gate",
            "aidens:patch-apply:1",
            serde_json::json!({ "diff": diff.clone() }),
        ),
        (
            "run_checks_permit_gate",
            "aidens:run-checks:1",
            serde_json::json!({ "command": ["cargo", "check", "--workspace"] }),
        ),
    ] {
        let report = runtime.block_on(invoke_coding_agent_step(&dispatcher, label, tool_id, input));
        if let Some(record) = append_coding_agent_step_record(&canonical_log, &report)? {
            canonical_records.push(record);
        }
        tool_reports.push(report);
    }

    let git_status = repo_status_report(&sandbox_root)?;
    canonical_records.push(canonical_log.append_orchestration_report(
        "coding-agent-status-v1",
        "coding-agent-status",
        git_status.clone(),
    )?);

    let receipt_chain = coding_agent_receipt_chain(&tool_reports);
    let loop_summary = coding_agent_loop_summary(&tool_reports);
    let semantic_status = coding_agent_semantic_status(&tool_reports);
    let v11a_evidence = coding_agent_v11a_evidence(
        &run_id,
        &config_path,
        &sandbox_root,
        &tool_reports,
        &receipt_chain,
        &git_status,
    )?;

    let report = serde_json::json!({
        "schema": "AiDENsCodingAgentLocalRunV1",
        "run_id": run_id,
        "config": config_path,
        "sandbox_root": sandbox_root,
        "tool_exposure": exposure,
        "steps": tool_reports,
        "receipt_chain": receipt_chain,
        "loop_summary": loop_summary,
        "semantic_status": semantic_status,
        "v11a_evidence": v11a_evidence,
        "status": git_status,
        "write_policy": {
            "permit_required": true,
            "permit_supplied": permit_json.is_some(),
            "unapproved_write_default": "blocked",
            "check_command_requires_permit": true
        },
        "support_tier": "supported-local",
        "canonical_backpointers": [
            CanonicalBackpointerV1::owner_type(
                "llm-tool-runtime",
                "ToolReceipt",
                "canonical-tool-receipt-owner"
            )
        ]
    });
    let bundle = TestAgentBundlePaths::new(out_dir.clone());
    write_json_file(&out_dir.join("coding-agent-report.json"), &report)?;
    write_json_file(&bundle.tool_exposure, &exposure)?;
    write_json_file(&out_dir.join("canonical-records.json"), &canonical_records)?;
    write_coding_agent_event_log(&bundle.event_log, &report)?;
    std::fs::write(
        &bundle.final_text,
        "coding-agent local lane completed with permit-gated patch/check evidence\n",
    )
    .with_context(|| format!("failed to write {}", bundle.final_text.display()))?;

    let run_bundle = build_local_run_bundle_v2(LocalRunBundleInput {
        run_id: &run_id,
        profile: "coding-agent",
        workload_class: "supported-local-coding-agent",
        provider_route: Some("local-tools-only"),
        trace_ctx: None,
        attempt_id: None,
        trial_id: None,
        replay_command: format!(
            "cargo run -p aidens-cli -- run-coding-agent {} --out {}",
            config_path.display(),
            out_dir.display()
        ),
        fixture_path: None,
        output_dir: &out_dir,
        event_log_path: &bundle.event_log,
        canonical_record_count: canonical_records.len(),
        event_count: tool_reports.len() + 1,
        elapsed_ms: 0,
        degradation: vec!["provider-route:local-tools-only".into()],
        support: AiDENsRunSupportTierEvidenceV1 {
            support_tier: "supported-local".into(),
            supported: vec![
                "repo-list".into(),
                "repo-read".into(),
                "repo-search".into(),
                "repo-status".into(),
                "patch-propose".into(),
                "permit-gated-patch-apply".into(),
                "permit-gated-run-checks".into(),
                "durable-local-receipts".into(),
            ],
            partial: vec!["provider-free-local-orchestration".into()],
            deferred: vec![
                "cloud-provider-execution".into(),
                "native-provider-tool-loop".into(),
            ],
            reason_codes: vec!["p24-supported-local-fixture-evidence".into()],
        },
        failure: coding_agent_failure_taxonomy(&report),
        output_paths: vec![
            bundle.final_text.display().to_string(),
            out_dir
                .join("coding-agent-report.json")
                .display()
                .to_string(),
            bundle.tool_exposure.display().to_string(),
            bundle.event_log.display().to_string(),
            receipt_root
                .join("canonical-receipts.ndjson")
                .display()
                .to_string(),
        ],
        provider_receipts: Vec::new(),
        tool_receipts: coding_agent_tool_receipt_ids(&report),
        permit_receipts: coding_agent_permit_receipt_ids(&report),
    })?;
    write_json_file(&bundle.run_bundle, &run_bundle)?;
    write_test_agent_summary(
        &bundle.summary,
        &TestAgentSummaryInput {
            run_id: &run_id,
            config_path: &config_path,
            fixture_path: &sandbox_root,
            output_dir: &out_dir,
            sandbox_root: &sandbox_root,
            receipt_root: &receipt_root,
            seeded_files: &[],
            final_text: "coding-agent local lane completed with permit-gated patch/check evidence",
            run_receipt_id: run_bundle.bundle_id.as_ref(),
            turn_final_state: "local-tools-complete".into(),
            agency_report_count: 0,
            canonical_record_count: canonical_records.len(),
        },
    )?;

    Ok(format!(
        "AiDENs run-coding-agent\nconfig: {}\nsandbox: {}\noutput: {}\nrun_bundle: {}\nreport: {}\nevent_log: {}",
        config_path.display(),
        sandbox_root.display(),
        out_dir.display(),
        bundle.run_bundle.display(),
        out_dir.join("coding-agent-report.json").display(),
        bundle.event_log.display(),
    ))
}

pub(crate) async fn invoke_coding_agent_step(
    dispatcher: &ToolDispatcher,
    label: &str,
    tool_id: &str,
    input: serde_json::Value,
) -> serde_json::Value {
    match dispatcher.invoke(tool_id, input.clone()).await {
        Ok(outcome) => coding_agent_success_step(label, tool_id, input, outcome),
        Err(error) => {
            if let Some(tool_error) = error.downcast_ref::<ToolInvocationError>() {
                serde_json::json!({
                    "label": label,
                    "tool_id": tool_id,
                    "status": "blocked_or_failed",
                    "input": input,
                    "error": tool_error.to_string(),
                    "tool_invocation_receipt": tool_error.receipt(),
                    "approval_request": tool_error.approval_request(),
                    "schema_validation_receipt": tool_error.schema_validation_receipt(),
                })
            } else {
                serde_json::json!({
                    "label": label,
                    "tool_id": tool_id,
                    "status": "failed",
                    "input": input,
                    "error": error.to_string(),
                })
            }
        }
    }
}

pub(crate) fn coding_agent_success_step(
    label: &str,
    tool_id: &str,
    input: serde_json::Value,
    outcome: ToolInvocationOutcome,
) -> serde_json::Value {
    let status = if tool_id == "aidens:run-checks:1"
        && outcome
            .output
            .get("succeeded")
            .and_then(serde_json::Value::as_bool)
            == Some(false)
    {
        "check_failed"
    } else if tool_id == "aidens:patch-apply:1"
        && outcome
            .output
            .get("applied")
            .and_then(serde_json::Value::as_bool)
            == Some(false)
    {
        "checked"
    } else {
        "success"
    };
    serde_json::json!({
        "label": label,
        "tool_id": tool_id,
        "status": status,
        "input": input,
        "output": outcome.output,
        "tool_invocation_receipt": outcome.receipt,
        "permit_use_receipt": outcome.permit_use_receipt,
    })
}

pub(crate) fn append_coding_agent_step_record(
    log: &CanonicalEventLog,
    step: &serde_json::Value,
) -> Result<Option<aidens_receipts::CanonicalEventLogEntry>> {
    let Some(receipt) = step.get("tool_invocation_receipt") else {
        return Ok(None);
    };
    let receipt_id = receipt
        .get("receipt_id")
        .and_then(serde_json::Value::as_str)
        .unwrap_or("coding-agent-tool-invocation");
    Ok(Some(log.append_orchestration_report(
        "tool-invocation-report-v1",
        receipt_id,
        receipt.clone(),
    )?))
}

pub(crate) fn coding_agent_read_path(sandbox_root: &Path) -> Result<String> {
    for candidate in ["README.md", "Cargo.toml", "src/lib.rs"] {
        if sandbox_root.join(candidate).is_file() {
            return Ok(candidate.into());
        }
    }
    for entry in std::fs::read_dir(sandbox_root)
        .with_context(|| format!("failed to list {}", sandbox_root.display()))?
    {
        let entry = entry?;
        let path = entry.path();
        if path.is_file() {
            if let Some(name) = path.file_name().and_then(|name| name.to_str()) {
                return Ok(name.into());
            }
        }
    }
    bail!("coding-agent sandbox has no readable file")
}

pub(crate) fn coding_agent_search_query(app_id: &str) -> String {
    app_id
        .split(|ch: char| !ch.is_ascii_alphanumeric())
        .find(|part| part.len() >= 3)
        .unwrap_or("AiDENs")
        .to_string()
}

pub(crate) fn coding_agent_patch_diff(sandbox_root: &Path, read_path: &str) -> Result<String> {
    let source = std::fs::read_to_string(sandbox_root.join(read_path))
        .with_context(|| format!("failed to read patch candidate {read_path}"))?;
    let removed = source
        .lines()
        .find(|line| !line.trim().is_empty())
        .unwrap_or("P24 fixture");
    let added = format!("{removed} [P24 local coding-agent proposed change]");
    Ok(format!(
        "--- a/{read_path}\n+++ b/{read_path}\n@@\n-{removed}\n+{added}\n"
    ))
}

pub(crate) fn repo_status_report(sandbox_root: &Path) -> Result<serde_json::Value> {
    let output = std::process::Command::new("git")
        .arg("-C")
        .arg(sandbox_root)
        .arg("status")
        .arg("--short")
        .output();
    match output {
        Ok(output) if output.status.success() => Ok(serde_json::json!({
            "tool_id": "aidens:repo-status:1",
            "status": "success",
            "sandbox_root": sandbox_root,
            "stdout": String::from_utf8_lossy(&output.stdout).to_string(),
            "stderr": String::from_utf8_lossy(&output.stderr).to_string(),
            "exit_code": output.status.code(),
            "read_only": true,
        })),
        Ok(output) => Ok(serde_json::json!({
            "tool_id": "aidens:repo-status:1",
            "status": "degraded",
            "sandbox_root": sandbox_root,
            "stdout": String::from_utf8_lossy(&output.stdout).to_string(),
            "stderr": String::from_utf8_lossy(&output.stderr).to_string(),
            "exit_code": output.status.code(),
            "read_only": true,
            "reason_codes": ["git-status-unavailable-or-not-repo"],
        })),
        Err(error) => Ok(serde_json::json!({
            "tool_id": "aidens:repo-status:1",
            "status": "degraded",
            "sandbox_root": sandbox_root,
            "read_only": true,
            "reason_codes": ["git-status-command-unavailable"],
            "error": error.to_string(),
        })),
    }
}

pub(crate) fn write_coding_agent_event_log(path: &Path, report: &serde_json::Value) -> Result<()> {
    let mut events = Vec::new();
    for step in report
        .get("steps")
        .and_then(serde_json::Value::as_array)
        .into_iter()
        .flatten()
    {
        events.push(serde_json::json!({
            "event": step.get("label").and_then(serde_json::Value::as_str).unwrap_or("coding_step"),
            "tool_id": step.get("tool_id"),
            "status": step.get("status"),
            "receipt_id": step.pointer("/tool_invocation_receipt/receipt_id"),
            "reason_codes": step.pointer("/tool_invocation_receipt/reason_codes"),
        }));
    }
    events.push(serde_json::json!({
        "event": "repo_status_recorded",
        "status": report.pointer("/status/status"),
        "reason_codes": report.pointer("/status/reason_codes"),
    }));
    let mut lines = events
        .iter()
        .map(serde_json::to_string)
        .collect::<std::result::Result<Vec<_>, _>>()?
        .join("\n");
    lines.push('\n');
    std::fs::write(path, lines).with_context(|| format!("failed to write {}", path.display()))
}

pub(crate) fn coding_agent_tool_receipt_ids(report: &serde_json::Value) -> Vec<String> {
    let mut ids = report
        .get("steps")
        .and_then(serde_json::Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|step| {
            step.pointer("/tool_invocation_receipt/receipt_id")
                .and_then(serde_json::Value::as_str)
                .map(str::to_string)
        })
        .collect::<Vec<_>>();
    ids.sort();
    ids.dedup();
    ids
}

pub(crate) fn coding_agent_permit_receipt_ids(report: &serde_json::Value) -> Vec<String> {
    let mut ids = report
        .get("steps")
        .and_then(serde_json::Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|step| {
            step.pointer("/permit_use_receipt/receipt_id")
                .and_then(serde_json::Value::as_str)
                .map(str::to_string)
        })
        .collect::<Vec<_>>();
    ids.sort();
    ids.dedup();
    ids
}

pub(crate) fn coding_agent_v11a_evidence(
    run_id: &str,
    config_path: &Path,
    sandbox_root: &Path,
    steps: &[serde_json::Value],
    receipt_chain: &[serde_json::Value],
    git_status: &serde_json::Value,
) -> Result<serde_json::Value> {
    let input_payload = serde_json::json!({
        "config_path": config_path,
        "sandbox_root": sandbox_root,
        "profile": "coding-agent",
        "run_id": run_id,
    });
    let output_payload = serde_json::json!({
        "steps": steps,
        "receipt_chain": receipt_chain,
        "status": git_status,
    });
    let input_artifact = aidens_contracts::ArtifactEnvelopeV1::from_json(
        "coding-agent-local-input",
        1,
        &input_payload,
        aidens_contracts::ArtifactAuthorityClassV1::AdmittedFacade,
        "p29-v11a-local",
        "aidens-cli",
    );
    let mut output_artifact = aidens_contracts::ArtifactEnvelopeV1::from_json(
        "coding-agent-local-output",
        1,
        &output_payload,
        aidens_contracts::ArtifactAuthorityClassV1::AiDENsExecutionAuthoritative,
        "p29-v11a-local",
        "aidens-cli",
    )
    .with_canonical_backpointer(CanonicalBackpointerV1::owner_type(
        "llm-tool-runtime",
        "ToolReceipt",
        "canonical-tool-receipt-owner",
    ));
    for state in [
        aidens_contracts::ArtifactLifecycleStateV1::Validated,
        aidens_contracts::ArtifactLifecycleStateV1::Admitted,
        aidens_contracts::ArtifactLifecycleStateV1::Projected,
        aidens_contracts::ArtifactLifecycleStateV1::Verified,
    ] {
        output_artifact
            .apply_transition(state, "aidens.runner.turn", "aidens-cli", None)
            .map_err(anyhow::Error::msg)?;
    }

    let mut schema_identities = BTreeMap::new();
    schema_identities.insert(
        "coding-agent-local-input".to_string(),
        "AiDENsCodingAgentLocalInputV1".to_string(),
    );
    schema_identities.insert(
        "coding-agent-local-output".to_string(),
        "AiDENsCodingAgentLocalRunV1".to_string(),
    );
    let input_manifest = aidens_contracts::ArtifactManifestV1::new(
        vec![aidens_contracts::ArtifactManifestEntryV1::from(
            &input_artifact,
        )],
        Vec::new(),
        "stack-ids-json-c14n-v1",
        schema_identities.clone(),
    );
    let output_manifest = aidens_contracts::ArtifactManifestV1::new(
        Vec::new(),
        vec![aidens_contracts::ArtifactManifestEntryV1::from(
            &output_artifact,
        )],
        "stack-ids-json-c14n-v1",
        schema_identities,
    );
    let execution_context = aidens_contracts::ExecutionContextEnvelopeV1::local_started(
        "aidens.runner.turn",
        aidens_contracts::generated_artifact_id_from_material("attempt-family", run_id),
        "local-tools-only",
        "aidens:safe-coding-tools",
    )
    .complete(aidens_contracts::ExecutionCompletionStateV1::Succeeded, 0);
    let operator_contract = aidens_contracts::p28_declared_material_operation_registry()
        .contract("aidens.runner.turn")
        .cloned()
        .ok_or_else(|| anyhow::anyhow!("missing operator contract: aidens.runner.turn"))?;
    let tool_receipt_refs = receipt_chain
        .iter()
        .filter_map(|step| {
            step.get("tool_receipt_id")
                .and_then(serde_json::Value::as_str)
                .filter(|id| !id.trim().is_empty())
                .map(ArtifactId::new)
        })
        .collect::<Vec<_>>();
    let missing_receipts = tool_receipt_refs.is_empty();
    let invocation_receipt = if missing_receipts {
        None
    } else {
        Some(
            aidens_contracts::OperatorInvocationReceiptV1::material_done(
                "aidens.runner.turn",
                &execution_context,
                input_manifest.clone(),
                output_manifest.clone(),
                tool_receipt_refs.clone(),
            )
            .map_err(anyhow::Error::msg)?,
        )
    };
    let mut proof_obligation = aidens_contracts::ProofObligationV1::new(
        "supported-local coding-agent run has complete manifests and durable receipts",
        "local-run-receipts",
    );
    if let Some(receipt) = &invocation_receipt {
        proof_obligation
            .satisfied_by
            .push(receipt.receipt_id.clone());
    }
    let proof_profile = aidens_contracts::LocalProofProfileV1::local_exact(vec![proof_obligation]);
    let proof_debt = aidens_contracts::ProofDebtLedgerV1::from_profile(
        output_artifact.artifact_ref.clone(),
        &proof_profile,
    );
    let promotion_eligibility = aidens_contracts::PromotionEligibilityReportV1::new(
        output_artifact.artifact_ref.clone(),
        &proof_profile,
        &proof_debt,
    );
    let mut degradation_records = Vec::new();
    if missing_receipts {
        degradation_records.push(aidens_contracts::LocalDegradationRecordV1::new(
            output_artifact.artifact_ref.clone(),
            "missing-tool-receipts",
            "material completion cannot be proven",
        ));
    }
    if proof_debt.blocks_promotion() {
        degradation_records.push(aidens_contracts::LocalDegradationRecordV1::new(
            output_artifact.artifact_ref.clone(),
            "proof-debt-blocks-promotion",
            "release-candidate completion blocked until proof obligations are satisfied",
        ));
    }
    let view_disclosure = aidens_contracts::ViewDisclosureV1 {
        disclosure_id: aidens_contracts::generated_artifact_id_from_material(
            "view-disclosure",
            &format!("{run_id}|coding-agent-local-report|supported-local"),
        ),
        view_family: "coding-agent-local-report".into(),
        widening: false,
        support_label: "supported-local".into(),
        exactness: if degradation_records.is_empty() {
            aidens_contracts::SemanticExactnessV1::Exact
        } else {
            aidens_contracts::SemanticExactnessV1::Degraded
        },
        source_report_id: Some(output_artifact.artifact_ref.clone()),
        reason_codes: vec!["supported-local-view-disclosed".into()],
        recorded_at: Utc::now(),
    };
    let mut semantic_state = aidens_contracts::SemanticStateV1::exact_supported(
        output_artifact.artifact_ref.clone(),
        proof_profile.profile_id.as_str().to_string(),
    )
    .with_view_disclosure(&view_disclosure);
    for degradation in &degradation_records {
        semantic_state = semantic_state.with_degradation(degradation);
    }
    let completion_gate = serde_json::json!({
        "status": if invocation_receipt.is_some()
            && !proof_debt.blocks_promotion()
            && degradation_records.is_empty()
        {
            "complete"
        } else {
            "blocked_or_degraded"
        },
        "material_done": invocation_receipt.is_some(),
        "missing_receipts": missing_receipts,
        "proof_debt_blocks": proof_debt.blocks_promotion(),
        "semantic_exact": semantic_state.can_answer_as_exact(),
        "reason_codes": if invocation_receipt.is_some()
            && !proof_debt.blocks_promotion()
            && degradation_records.is_empty()
        {
            vec!["v11a-supported-local-evidence-complete"]
        } else {
            vec!["v11a-completion-blocked-by-missing-evidence"]
        },
    });

    Ok(serde_json::json!({
        "status": "supported-local-release-candidate-evidence",
        "claim_scope": "declared supported-local coding-agent path only",
        "artifact_envelope": output_artifact,
        "input_manifest": input_manifest,
        "output_manifest": output_manifest,
        "execution_context": execution_context,
        "operator_contract": operator_contract,
        "operator_invocation_receipt": invocation_receipt,
        "proof_profile": proof_profile,
        "proof_debt_ledger": proof_debt,
        "promotion_eligibility": promotion_eligibility,
        "semantic_state": semantic_state,
        "view_disclosure": view_disclosure,
        "degradation_records": degradation_records,
        "completion_gate": completion_gate,
    }))
}

pub(crate) fn coding_agent_receipt_chain(steps: &[serde_json::Value]) -> Vec<serde_json::Value> {
    steps
        .iter()
        .map(|step| {
            serde_json::json!({
                "label": step.get("label"),
                "tool_id": step.get("tool_id"),
                "status": step.get("status"),
                "tool_receipt_id": step.pointer("/tool_invocation_receipt/receipt_id"),
                "permit_use_receipt_id": step.pointer("/permit_use_receipt/receipt_id"),
                "reason_codes": step.pointer("/tool_invocation_receipt/reason_codes"),
                "changed_files": step.pointer("/output/changed_files")
                    .or_else(|| step.pointer("/tool_invocation_receipt/output/changed_files")),
                "check_succeeded": step.pointer("/output/succeeded"),
            })
        })
        .collect()
}

pub(crate) fn coding_agent_loop_summary(steps: &[serde_json::Value]) -> serde_json::Value {
    let mut blocked_steps = Vec::new();
    let mut failed_checks = Vec::new();
    let mut changed_files = BTreeSet::new();
    let mut permit_use_receipts = BTreeSet::new();
    let mut applied_patch = false;
    for step in steps {
        let label = step
            .get("label")
            .and_then(serde_json::Value::as_str)
            .unwrap_or("step");
        let status = step
            .get("status")
            .and_then(serde_json::Value::as_str)
            .unwrap_or("unknown");
        if status == "blocked_or_failed" {
            blocked_steps.push(label.to_string());
        }
        if status == "check_failed" {
            failed_checks.push(label.to_string());
        }
        if step
            .pointer("/output/applied")
            .and_then(serde_json::Value::as_bool)
            == Some(true)
        {
            applied_patch = true;
        }
        for path in step
            .pointer("/output/changed_files")
            .and_then(serde_json::Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(serde_json::Value::as_str)
        {
            changed_files.insert(path.to_string());
        }
        if let Some(id) = step
            .pointer("/permit_use_receipt/receipt_id")
            .and_then(serde_json::Value::as_str)
        {
            permit_use_receipts.insert(id.to_string());
        }
    }
    serde_json::json!({
        "total_steps": steps.len(),
        "blocked_steps": blocked_steps,
        "failed_checks": failed_checks,
        "applied_patch": applied_patch,
        "changed_files": changed_files.into_iter().collect::<Vec<_>>(),
        "permit_use_receipts": permit_use_receipts.into_iter().collect::<Vec<_>>(),
        "semantic_status": coding_agent_semantic_status(steps),
    })
}

pub(crate) fn coding_agent_semantic_status(steps: &[serde_json::Value]) -> &'static str {
    if steps
        .iter()
        .any(|step| step.get("status").and_then(serde_json::Value::as_str) == Some("check_failed"))
    {
        "degraded_exact_check"
    } else {
        "exact_check"
    }
}

pub(crate) fn coding_agent_failure_taxonomy(
    report: &serde_json::Value,
) -> AiDENsRunFailureTaxonomyV1 {
    let steps = report
        .get("steps")
        .and_then(serde_json::Value::as_array)
        .cloned()
        .unwrap_or_default();
    let failed_check = steps
        .iter()
        .any(|step| step.get("status").and_then(serde_json::Value::as_str) == Some("check_failed"));
    let side_effect_blocked = steps.iter().any(|step| {
        matches!(
            step.get("label").and_then(serde_json::Value::as_str),
            Some("patch_apply_permit_gate" | "run_checks_permit_gate")
        ) && step.get("status").and_then(serde_json::Value::as_str) == Some("blocked_or_failed")
    });
    let applied_patch = steps.iter().any(|step| {
        step.pointer("/output/applied")
            .and_then(serde_json::Value::as_bool)
            == Some(true)
    });
    AiDENsRunFailureTaxonomyV1 {
        class: if failed_check {
            AiDENsRunFailureClassV1::ToolFailed
        } else if side_effect_blocked || applied_patch {
            AiDENsRunFailureClassV1::None
        } else {
            AiDENsRunFailureClassV1::OperatorAbstained
        },
        reason_codes: if failed_check {
            vec!["check-command-failed".into()]
        } else if side_effect_blocked {
            vec!["side-effect-tools-require-permit-blocked-as-expected".into()]
        } else if applied_patch {
            vec!["patch-and-check-loop-succeeded".into()]
        } else {
            vec!["no-side-effect-tool-executed".into()]
        },
        degraded: failed_check,
        blocked: false,
    }
}
