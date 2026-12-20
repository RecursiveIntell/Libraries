use super::*;

pub(crate) fn provider_capability_truth(cfg: &AiDENsConfigV1) -> RuntimeCapabilityTruthV1 {
    let spec = provider_spec_from_config(&cfg.provider);
    let readiness = provider_readiness_for_spec(&spec);
    let route = route_for_config(cfg);
    let mut states = Vec::new();
    if readiness.configured {
        states.push(CapabilityStateV1::Configured);
    }
    if readiness.executable {
        states.extend([
            CapabilityStateV1::Available,
            CapabilityStateV1::ExecutableThisTurn,
        ]);
        if cfg.provider.kind.trim().eq_ignore_ascii_case("mock") {
            states.push(CapabilityStateV1::Healthy);
        }
    } else if is_disabled_provider(&cfg.provider.kind) {
        states.push(CapabilityStateV1::Disabled);
    } else if readiness
        .reason_codes
        .iter()
        .any(|reason| reason.contains("api-key"))
    {
        states.push(CapabilityStateV1::BlockedByPolicy);
    } else {
        states.push(CapabilityStateV1::Unavailable);
    }
    if route.degraded {
        states.push(CapabilityStateV1::Degraded);
    }
    if route.route_label == "parser-fallback" {
        states.push(CapabilityStateV1::FallbackOnly);
    }
    truth(
        format!("provider:{}", cfg.provider.kind),
        states,
        Some(merged_reason_codes(readiness.reason_codes, route.reason_codes).join(",")),
    )
}

pub(crate) fn provider_capability_matrix_truths() -> Vec<RuntimeCapabilityTruthV1> {
    provider_backend_matrix()
        .entries
        .into_iter()
        .map(|entry| {
            let mut states = vec![CapabilityStateV1::Declared];
            match entry.status {
                ProviderBackendStatusV1::Disabled => {
                    states.push(CapabilityStateV1::Disabled);
                }
                ProviderBackendStatusV1::Executable => {
                    states.push(CapabilityStateV1::Available);
                    states.push(CapabilityStateV1::ExecutableThisTurn);
                    if entry.provider_kind == "mock" {
                        states.push(CapabilityStateV1::Healthy);
                    }
                }
                ProviderBackendStatusV1::BoundaryUnavailable | ProviderBackendStatusV1::Unsupported => {
                    states.push(CapabilityStateV1::Unavailable);
                    states.push(CapabilityStateV1::Deferred);
                }
            }
            if entry.route_label == ProviderRouteKindV1::ParserFallback.to_string() {
                states.push(CapabilityStateV1::FallbackOnly);
            }
            truth(
                format!("provider-matrix:{}", entry.provider_kind),
                states,
                Some(format!(
                    "status={}; route={}; chat_completion_executable={}; native_tool_loop_executable={}; streaming_executable={}; structured_output_executable={}; support_label={}; reason_codes={}",
                    entry.status,
                    entry.route_label,
                    entry.chat_completion_executable,
                    entry.native_tool_loop_executable,
                    entry.streaming_executable,
                    entry.structured_output_executable,
                    provider_matrix_support_label(&entry.provider_kind, entry.status),
                    entry.reason_codes.join(",")
                )),
            )
        })
        .collect()
}

pub(crate) fn provider_matrix_support_label(
    provider_kind: &str,
    status: ProviderBackendStatusV1,
) -> &'static str {
    match (provider_kind, status) {
        ("mock", ProviderBackendStatusV1::Executable) => "fixture-supported-not-cloud",
        ("ollama", ProviderBackendStatusV1::Executable) => "partial-local-chat",
        (_, ProviderBackendStatusV1::Disabled) => "blocked/tested",
        (_, ProviderBackendStatusV1::BoundaryUnavailable) => "deferred/unavailable",
        (_, ProviderBackendStatusV1::Unsupported) => "unsupported",
        _ => "executable-test-backed",
    }
}

pub(crate) fn provider_support_tier(
    provider_kind: &str,
    status: ProviderBackendStatusV1,
) -> &'static str {
    match (provider_kind, status) {
        ("mock", ProviderBackendStatusV1::Executable) => "supported",
        ("ollama", ProviderBackendStatusV1::Executable) => "partial",
        (_, ProviderBackendStatusV1::Executable) => "partial",
        (_, ProviderBackendStatusV1::Disabled) => "deferred",
        (_, ProviderBackendStatusV1::BoundaryUnavailable) => "deferred",
        (_, ProviderBackendStatusV1::Unsupported) => "failed",
    }
}

pub(crate) fn semantic_disclosure_value(
    semantic_status: &str,
    support_tier: impl Into<String>,
    degradation: Vec<String>,
    proof_checks: Vec<String>,
    known_limits: Vec<String>,
) -> Value {
    serde_json::json!({
        "semantic_status": semantic_status,
        "exactness": semantic_status,
        "support_tier": support_tier.into(),
        "degradation": degradation,
        "proof_checks": proof_checks,
        "known_limits": known_limits,
        "reference_semantics": {
            "status": "deferred-unless-canonical-owner-proves-reference-semantics",
            "promotion_rule": "do-not-promote-display-or-advisory-results-without-canonical-owner-proof"
        }
    })
}

pub(crate) fn report_json_with_support_tiers(
    report: &impl serde::Serialize,
    support_tiers: serde_json::Value,
) -> Result<String> {
    let mut value = serde_json::to_value(report)?;
    let Some(object) = value.as_object_mut() else {
        bail!("report JSON must encode as an object");
    };
    object.insert("operator_support_tiers".into(), support_tiers);
    object.insert(
        "semantic_disclosure".into(),
        semantic_disclosure_value(
            "display_only",
            "mixed-operator-report",
            Vec::new(),
            vec!["support-tier-buckets-emitted".into()],
            vec![
                "AiDENs-local operator report; canonical truth remains delegated to owner crates"
                    .into(),
            ],
        ),
    );
    Ok(serde_json::to_string_pretty(&value)?)
}

pub(crate) fn empty_support_tiers() -> BTreeMap<String, Vec<String>> {
    ["supported", "partial", "scaffold", "deferred", "failed"]
        .into_iter()
        .map(|tier| (tier.to_string(), Vec::new()))
        .collect()
}

pub(crate) fn push_support_tier(
    tiers: &mut BTreeMap<String, Vec<String>>,
    tier: &str,
    capability_id: impl Into<String>,
) {
    tiers
        .entry(tier.to_string())
        .or_default()
        .push(capability_id.into());
}

pub(crate) fn finalize_support_tiers(
    mut tiers: BTreeMap<String, Vec<String>>,
) -> serde_json::Value {
    for values in tiers.values_mut() {
        values.sort();
        values.dedup();
    }
    serde_json::to_value(tiers).unwrap_or(serde_json::Value::Null)
}

pub(crate) fn support_tiers_from_doctor(report: &AiDENsDoctorReportV1) -> serde_json::Value {
    let mut tiers = empty_support_tiers();
    for (section, truths) in &report.sections {
        for truth in truths {
            let tier = capability_support_tier(section, truth);
            push_support_tier(&mut tiers, tier, truth.capability_id.clone());
        }
    }
    finalize_support_tiers(tiers)
}

pub(crate) fn support_tiers_from_examples(manifest: &ExampleAppManifestV1) -> serde_json::Value {
    let mut tiers = empty_support_tiers();
    for example in &manifest.examples {
        let tier = release_surface_state_support_tier(&example.status, false);
        push_support_tier(&mut tiers, tier, example.path.clone());
    }
    for feature in &manifest.unsupported_advanced_features {
        push_support_tier(&mut tiers, "scaffold", feature.clone());
    }
    finalize_support_tiers(tiers)
}

pub(crate) fn support_tiers_from_surfaces(surfaces: &[ReleaseSurfaceV1]) -> serde_json::Value {
    let mut tiers = empty_support_tiers();
    for surface in surfaces {
        let is_scaffold = surface
            .reason
            .to_ascii_lowercase()
            .contains("scaffold-only");
        let tier = release_surface_state_support_tier(&surface.state, is_scaffold);
        push_support_tier(&mut tiers, tier, surface.surface_id.clone());
    }
    finalize_support_tiers(tiers)
}

pub(crate) fn release_surface_state_support_tier(
    state: &ReleaseSurfaceStateV1,
    scaffold: bool,
) -> &'static str {
    if scaffold {
        return "scaffold";
    }
    match state {
        ReleaseSurfaceStateV1::Supported => "supported",
        ReleaseSurfaceStateV1::Partial | ReleaseSurfaceStateV1::Degraded => "partial",
        ReleaseSurfaceStateV1::Deferred => "deferred",
        ReleaseSurfaceStateV1::Blocked => "failed",
    }
}

pub(crate) fn capability_support_tier(
    section: &str,
    truth: &RuntimeCapabilityTruthV1,
) -> &'static str {
    let reason = truth
        .reason
        .as_deref()
        .unwrap_or_default()
        .to_ascii_lowercase();
    if section == "scaffold_surfaces" || reason.contains("scaffold-only") {
        return "scaffold";
    }
    if truth.states.contains(&CapabilityStateV1::Failed) {
        return "failed";
    }
    if truth.states.contains(&CapabilityStateV1::Deferred)
        || reason.contains("deferred")
        || reason.contains("provider-boundary-unavailable")
    {
        return "deferred";
    }
    if truth.states.contains(&CapabilityStateV1::Unavailable) {
        return "failed";
    }
    if truth.states.contains(&CapabilityStateV1::Degraded)
        || truth.states.contains(&CapabilityStateV1::FallbackOnly)
        || truth.states.contains(&CapabilityStateV1::BlockedByPolicy)
        || truth.states.contains(&CapabilityStateV1::RequiresApproval)
        || truth.states.contains(&CapabilityStateV1::Hidden)
        || reason.contains("delegated")
    {
        return "partial";
    }
    if truth.states.contains(&CapabilityStateV1::Disabled) {
        return "deferred";
    }
    if matches!(
        section,
        "daemon" | "governance" | "memory" | "queue" | "repair" | "runtime" | "schedule" | "wake"
    ) {
        return "partial";
    }
    "supported"
}

pub(crate) fn tool_support_tier(
    executable: bool,
    exposed: bool,
    hidden: bool,
    blocked: bool,
    requires_permit: bool,
    registered: bool,
) -> &'static str {
    if blocked || hidden || requires_permit {
        return "partial";
    }
    if executable && exposed {
        return "supported";
    }
    if registered || executable {
        return "partial";
    }
    "deferred"
}

pub(crate) fn provider_route_truth(cfg: &AiDENsConfigV1) -> RuntimeCapabilityTruthV1 {
    let route = route_for_config(cfg);
    let mut states = vec![CapabilityStateV1::Configured];
    match route.route {
        ProviderRouteKindV1::Disabled => {
            states = vec![CapabilityStateV1::Disabled, CapabilityStateV1::Deferred];
        }
        ProviderRouteKindV1::Unavailable => {
            states.push(CapabilityStateV1::Unavailable);
        }
        ProviderRouteKindV1::ParserFallback | ProviderRouteKindV1::Degraded => {
            states.push(CapabilityStateV1::Degraded);
        }
        _ => {
            states.extend([
                CapabilityStateV1::Available,
                CapabilityStateV1::ExecutableThisTurn,
            ]);
        }
    }
    truth(
        format!("provider-route:{}", route.route_label),
        states,
        Some(route.reason_codes.join(",")),
    )
}
