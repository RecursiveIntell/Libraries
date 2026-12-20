use knowledge_runtime::{InferenceAdvisory, InferenceAdvisoryV1};

#[test]
fn inference_advisory_v1_payload_remains_readable() {
    let legacy = serde_json::json!({
        "batch_id": "batch-1",
        "source_envelope_id": "envelope-1",
        "graph_hash": "graph-1",
        "execution_mode": "reference",
        "iteration_count": 2,
        "message_count": 3,
        "degradation_markers": [],
        "oracle_mode": "exact_bounded",
        "oracle_supported": false,
        "satisfied_constraint_count": 0,
        "advisory_only": true
    });

    let decoded: InferenceAdvisoryV1 = serde_json::from_value(legacy).unwrap();
    assert!(!decoded.oracle_supported);
    assert_eq!(decoded.satisfied_constraint_count, 0);
    assert_eq!(decoded.degraded_reason, None);
}

#[test]
fn inference_advisory_v2_omits_unevaluated_fields() {
    let current = serde_json::json!({
        "batch_id": "batch-2",
        "source_envelope_id": "envelope-2",
        "graph_hash": "graph-2",
        "execution_mode": "reference",
        "iteration_count": 1,
        "message_count": 0,
        "degradation_markers": [],
        "oracle_mode": "conservative_fallback",
        "oracle_supported": null,
        "oracle_assessment_eligible": false,
        "satisfied_constraint_count": null,
        "advisory_only": true
    });

    let decoded: InferenceAdvisory = serde_json::from_value(current).unwrap();
    assert_eq!(decoded.oracle_supported, None);
    assert_eq!(decoded.satisfied_constraint_count, None);
    assert!(!decoded.oracle_assessment_eligible);

    let encoded = serde_json::to_value(decoded).unwrap();
    assert!(encoded.get("oracle_supported").is_none());
    assert!(encoded.get("satisfied_constraint_count").is_none());
    assert_eq!(encoded["oracle_assessment_eligible"], false);
}
