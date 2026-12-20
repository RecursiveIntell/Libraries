use super::*;

pub(crate) fn memory_truth_for_config(cfg: &AiDENsConfigV1) -> RuntimeCapabilityTruthV1 {
    let store_root = cfg.memory.store_root.as_deref();
    let (states, reason) = match (&cfg.memory_mode, store_root) {
        (MemoryModeV1::Disabled, Some(root)) => (
            vec![CapabilityStateV1::Disabled],
            format!(
                "memory_mode=disabled; durable memory store configured but unused; root={root}"
            ),
        ),
        (MemoryModeV1::Disabled, None) => (
            vec![CapabilityStateV1::Disabled],
            "memory_mode=disabled; durable memory store not configured".to_string(),
        ),
        (MemoryModeV1::Optional, Some(root)) => (
            vec![CapabilityStateV1::Configured, CapabilityStateV1::Degraded],
            format!(
                "memory_mode=optional; durable memory store configured but generic runs do not use it; root={root}"
            ),
        ),
        (MemoryModeV1::Optional, None) => (
            vec![CapabilityStateV1::Configured, CapabilityStateV1::Degraded],
            "memory_mode=optional; durable memory store not configured".to_string(),
        ),
        (MemoryModeV1::Required, Some(root)) => (
            vec![CapabilityStateV1::Configured, CapabilityStateV1::Degraded],
            format!(
                "memory_mode=required; durable memory store configured but generic runs do not use it; root={root}"
            ),
        ),
        (MemoryModeV1::Required, None) => (
            vec![
                CapabilityStateV1::Configured,
                CapabilityStateV1::BlockedByPolicy,
            ],
            "memory_mode=required; memory-required-without-durable-store".to_string(),
        ),
    };
    truth("memory:runtime", states, Some(reason))
}

pub(crate) fn doctor_report_for_config(
    config_status: &str,
    cfg: &AiDENsConfigV1,
) -> AiDENsDoctorReportV1 {
    let registry = tool_registry_for_config(cfg);
    let exposure = tool_exposure_for_config(cfg);
    let mut sections = BTreeMap::new();

    sections.insert(
        "config".into(),
        vec![truth(
            "config:file",
            vec![
                CapabilityStateV1::Configured,
                CapabilityStateV1::Available,
                CapabilityStateV1::Healthy,
            ],
            Some(config_status.into()),
        )],
    );
    sections.insert("provider".into(), vec![provider_capability_truth(cfg)]);
    sections.insert("provider_route".into(), vec![provider_route_truth(cfg)]);
    sections.insert(
        "provider_capability_matrix".into(),
        provider_capability_matrix_truths(),
    );

    let tool_truth = exposure
        .declared_tool_ids
        .iter()
        .cloned()
        .map(|tool_id| {
            let mut states = vec![CapabilityStateV1::Declared];
            if registry.contains_tool_id(&tool_id) {
                states.push(CapabilityStateV1::Registered);
            }
            if exposure.exposed_tool_ids.contains(&tool_id) {
                states.push(CapabilityStateV1::ExposedThisTurn);
            }
            if registry.can_execute(&tool_id) {
                states.push(CapabilityStateV1::ExecutableThisTurn);
            } else if registry.contains_tool_id(&tool_id) {
                states.push(CapabilityStateV1::Deferred);
            }
            if exposure.hidden_tool_ids.contains(&tool_id) {
                states.push(CapabilityStateV1::Hidden);
            }
            if exposure.blocked_tool_ids.contains(&tool_id) {
                states.push(CapabilityStateV1::BlockedByPolicy);
            }
            let reason = exposure
                .decisions
                .iter()
                .find(|decision| decision.capability_id == tool_id)
                .map(|decision| decision.reason_codes.join(","))
                .filter(|reason| !reason.is_empty())
                .unwrap_or_else(|| "read-only policy exposure".into());
            if reason.contains("permit-required") {
                states.push(CapabilityStateV1::RequiresApproval);
            }
            truth(tool_id, states, Some(reason))
        })
        .collect::<Vec<_>>();
    sections.insert("tools".into(), tool_truth);

    sections.insert(
        "security".into(),
        vec![
            truth(
                "security:approval",
                vec![CapabilityStateV1::Configured, CapabilityStateV1::Healthy],
                Some(format!(
                    "approval_mode={}, write_policy={}",
                    cfg.security.approval_mode, cfg.security.write_policy
                )),
            ),
            network_security_truth(cfg),
        ],
    );
    sections.insert("receipts".into(), vec![receipt_store_truth_for_config(cfg)]);
    sections.insert("memory".into(), vec![memory_truth_for_config(cfg)]);
    sections.insert(
        "governance".into(),
        vec![truth(
            "governance:p12-promotion-policy",
            vec![CapabilityStateV1::Configured, CapabilityStateV1::Available],
            Some("Risk-bearing promotion is delegated to verification-control and verification-adjudication".into()),
        )],
    );
    sections.insert(
        "repair".into(),
        vec![truth(
            "repair:p12-supersession-records",
            vec![CapabilityStateV1::Configured, CapabilityStateV1::Available],
            Some(
                "Repairs are delegated to verification-control and semantic-memory-forge records"
                    .into(),
            ),
        )],
    );
    sections.insert(
        "queue".into(),
        vec![truth(
            "queue:runtime",
            vec![CapabilityStateV1::Configured, CapabilityStateV1::Available],
            Some("P11 append-only daemon-owned queue substrate; jobs require namespace root and idempotency key".into()),
        )],
    );
    sections.insert(
        "schedule".into(),
        vec![truth(
            "schedule:runtime",
            vec![CapabilityStateV1::Configured, CapabilityStateV1::Available],
            Some("schedule occurrence compiler: one-shot, interval, daily and weekly rules keyed by due time; daily and weekly follow daylight saving when given an IANA time zone".into()),
        )],
    );
    sections.insert(
        "wake".into(),
        vec![truth(
            "wake:runtime",
            vec![CapabilityStateV1::Configured, CapabilityStateV1::Available],
            Some("P11 wake signals produce idempotency-keyed queue jobs; no network/file side effects by default".into()),
        )],
    );
    sections.insert(
        "daemon".into(),
        vec![truth(
            "daemon:runtime",
            vec![CapabilityStateV1::Configured, CapabilityStateV1::Available],
            Some("P11 daemon controller requires owner-scoped writes, leases, safe mode, and duplicate suppression".into()),
        )],
    );
    sections.insert(
        "runtime".into(),
        vec![truth(
            "runtime:runner",
            vec![CapabilityStateV1::Configured, CapabilityStateV1::Available],
            Some("runner uses executable provider boundary and P04 tool lifecycle gates".into()),
        )],
    );
    sections.insert("scaffold_surfaces".into(), scaffold_surface_truths());
    sections.insert("starter_profiles".into(), starter_profile_truths());

    AiDENsDoctorReportV1::new(cfg.app_id.clone(), sections)
}

pub(crate) fn scaffold_surface_truths() -> Vec<RuntimeCapabilityTruthV1> {
    SCAFFOLD_ONLY_CRATES
        .iter()
        .map(|(crate_name, note)| {
            truth(
                format!("crate:{crate_name}"),
                vec![CapabilityStateV1::Disabled, CapabilityStateV1::Deferred],
                Some(format!("scaffold-only; {note}")),
            )
        })
        .collect()
}

pub(crate) fn starter_profile_truths() -> Vec<RuntimeCapabilityTruthV1> {
    STARTER_PROFILE_LIMITS
        .iter()
        .map(|(crate_name, limit)| {
            truth(
                format!("crate:{crate_name}"),
                vec![CapabilityStateV1::Available, CapabilityStateV1::Degraded],
                Some(format!("starter profile; {limit}")),
            )
        })
        .collect()
}

pub(crate) fn network_security_truth(cfg: &AiDENsConfigV1) -> RuntimeCapabilityTruthV1 {
    if !aidens_config::enables_network_tool_bundles(&cfg.tools) {
        return truth(
            "security:network",
            vec![CapabilityStateV1::Disabled],
            Some(cfg.security.network_policy.clone()),
        );
    }
    match aidens_tool_kit::web_provider_from_config(cfg.tools.web_provider.as_deref()) {
        Ok(provider) => {
            let access = if provider.provider_id() == aidens_tool_kit::KEENABLE_PROVIDER_ID {
                if std::env::var(aidens_tool_kit::KEENABLE_API_KEY_ENV)
                    .map(|key| !key.trim().is_empty())
                    .unwrap_or(false)
                {
                    "KEENABLE_API_KEY set (keyed endpoints, 100,000 free requests a month)".into()
                } else {
                    "no KEENABLE_API_KEY (keyless public endpoints, free with an hourly cap per IP)"
                        .into()
                }
            } else {
                format!("access {}", provider.access_label())
            };
            truth(
                "security:network",
                vec![
                    CapabilityStateV1::Configured,
                    CapabilityStateV1::RequiresApproval,
                ],
                Some(format!(
                    "{}; web-search and web-fetch send queries and URLs off this machine to the {} web provider ({}); each call needs a permit scoped to that endpoint, and switching provider needs a new permit; {access}",
                    cfg.security.network_policy,
                    provider.provider_id(),
                    provider.permit_scope()
                )),
            )
        }
        Err(error) => truth(
            "security:network",
            vec![
                CapabilityStateV1::Declared,
                CapabilityStateV1::Unavailable,
            ],
            Some(format!(
                "{}; web-search and web-fetch are declared but cannot run: {error} (set tools.web_provider or {}; default {})",
                cfg.security.network_policy,
                aidens_tool_kit::WEB_PROVIDER_ENV,
                aidens_tool_kit::DEFAULT_WEB_PROVIDER_ID
            )),
        ),
    }
}

pub(crate) fn tool_declarations_for_config(
    cfg: &AiDENsConfigV1,
) -> Vec<aidens_contracts::ToolDescriptorV1> {
    let mut declarations = safe_coding_tool_declarations();
    declarations.extend(web_tool_declarations(&cfg.tools.enabled_bundles));
    declarations
}

pub(crate) fn tool_registry_for_config(cfg: &AiDENsConfigV1) -> ToolRegistryV1 {
    registry_from_enabled_bundles_with_web_provider_id(
        &cfg.tools.enabled_bundles,
        cfg.tools.sandbox_root.as_deref(),
        cfg.tools.web_provider.as_deref(),
    )
}

pub(crate) fn tool_exposure_for_config(
    cfg: &AiDENsConfigV1,
) -> aidens_contracts::ToolExposureSetV1 {
    let route = route_for_config(cfg);
    let mut policy = if cfg.profile_id.as_deref() == Some("coding-agent") {
        ToolExposurePolicyV1::coding_agent_default()
    } else {
        ToolExposurePolicyV1::read_only_default()
    }
    .allowing_network_tools_for_bundles(&cfg.tools.enabled_bundles)
    .for_provider_route(&route);
    if let Some(sandbox_root) = cfg.tools.sandbox_root.as_deref() {
        policy = policy.with_sandbox_root(sandbox_root);
    }
    tool_registry_for_config(cfg)
        .plan_exposure_with_declarations(&policy, tool_declarations_for_config(cfg))
}

pub(crate) fn plan_runtime_parity_report(
    plan: &AiDENsAppPlanV1,
    provider_route: &ProviderRouteReportV1,
    tool_exposure: &ToolExposureSetV1,
    doctor: &AiDENsDoctorReportV1,
) -> PlanRuntimeParityReportV1 {
    let checks = vec![
        PlanRuntimeParityCheckV1::new(
            PlanRuntimeParityCheckKindV1::ProviderRoute,
            provider_route.route_label.clone(),
            doctor_provider_route_label(doctor),
        ),
        PlanRuntimeParityCheckV1::new(
            PlanRuntimeParityCheckKindV1::ToolExposure,
            sorted_join(tool_exposure.exposed_tool_ids.clone()),
            sorted_join(doctor_exposed_tool_ids(doctor)),
        ),
        PlanRuntimeParityCheckV1::new(
            PlanRuntimeParityCheckKindV1::MemoryMode,
            plan.memory_mode.to_string(),
            doctor_memory_mode(doctor),
        ),
        PlanRuntimeParityCheckV1::new(
            PlanRuntimeParityCheckKindV1::ScaffoldState,
            format!("{} disabled/deferred", SCAFFOLD_ONLY_CRATES.len()),
            doctor_scaffold_state(doctor),
        ),
    ];
    PlanRuntimeParityReportV1::new(plan.app_id.clone(), checks)
}

pub(crate) fn doctor_provider_route_label(doctor: &AiDENsDoctorReportV1) -> String {
    doctor
        .sections
        .get("provider_route")
        .and_then(|section| section.first())
        .and_then(|truth| truth.capability_id.strip_prefix("provider-route:"))
        .unwrap_or("<missing>")
        .to_string()
}

pub(crate) fn doctor_exposed_tool_ids(doctor: &AiDENsDoctorReportV1) -> Vec<String> {
    doctor
        .sections
        .get("tools")
        .into_iter()
        .flat_map(|section| section.iter())
        .filter(|truth| truth.states.contains(&CapabilityStateV1::ExposedThisTurn))
        .map(|truth| truth.capability_id.clone())
        .collect()
}

pub(crate) fn doctor_memory_mode(doctor: &AiDENsDoctorReportV1) -> String {
    doctor
        .sections
        .get("memory")
        .and_then(|section| section.first())
        .and_then(|truth| truth.reason.as_deref())
        .and_then(|reason| {
            reason
                .strip_prefix("memory_mode=")
                .and_then(|rest| rest.split(';').next())
        })
        .unwrap_or("<missing>")
        .to_string()
}

pub(crate) fn doctor_scaffold_state(doctor: &AiDENsDoctorReportV1) -> String {
    let Some(section) = doctor.sections.get("scaffold_surfaces") else {
        return "<missing>".into();
    };
    let all_deferred = section.iter().all(|truth| {
        truth.states.contains(&CapabilityStateV1::Disabled)
            && truth.states.contains(&CapabilityStateV1::Deferred)
            && !truth.states.contains(&CapabilityStateV1::Healthy)
    });
    if all_deferred {
        format!("{} disabled/deferred", section.len())
    } else {
        "promoted-or-mixed".into()
    }
}

pub(crate) fn sorted_join(mut values: Vec<String>) -> String {
    values.sort();
    values.join(",")
}

pub(crate) fn merged_reason_codes(mut left: Vec<String>, right: Vec<String>) -> Vec<String> {
    left.extend(right);
    left.sort();
    left.dedup();
    left
}
