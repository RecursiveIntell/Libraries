use super::*;
use crate::{
    global_pass_effect_signature, AnchorKind, EditOpKind, FileIndex, OpIndex, ScopeTag,
};

fn signature() -> EditOpSignature {
    EditOpSignature {
        op_kind: EditOpKind::Replace,
        anchor_kind: AnchorKind::Range,
        lines_added: 3,
        lines_removed: 2,
        context_hash: blake3::hash(b"known context").to_hex().to_string(),
        file_extension: "rs".into(),
        scope_tag: ScopeTag::Function,
        op_index: OpIndex(0),
        file_index: FileIndex(0),
    }
}

#[test]
fn node_without_edges_is_not_coverage() {
    let sig = signature();
    let mut graph = CausalGraph::new();
    graph.ensure_cause_node(&sig);
    let (prediction, evidence) =
        predict_with_evidence(&[sig], &graph, &PredictionConfig::default());

    assert_eq!(evidence.matched_signatures, 0);
    assert_eq!(prediction.coverage_fraction, 0.0);
    assert_eq!(prediction.predicted_correctness, 0.5);
    assert_eq!(prediction.confidence, 0.0);
    assert!(!prediction.zero_shot_eligible);
}

#[test]
fn partial_coverage_shrinks_correctness_toward_neutral() {
    let known = signature();
    let mut unknown = known.clone();
    unknown.context_hash = blake3::hash(b"different context").to_hex().to_string();
    let mut graph = CausalGraph::new();
    let cause = graph.ensure_cause_node(&known);
    let effect = graph.ensure_effect_node(&global_pass_effect_signature("test"));
    for _ in 0..100 {
        graph.update_edge(cause, effect, 0.9);
    }
    // Even an exact node with no evidence must remain unknown.
    graph.ensure_cause_node(&unknown);
    let config = PredictionConfig::default();
    let known_only = predict_with_config(std::slice::from_ref(&known), &graph, &config);
    let partial = predict_with_config(&[known, unknown], &graph, &config);

    assert!((partial.coverage_fraction - 0.5).abs() < 1e-12);
    assert!((partial.predicted_correctness - 0.75).abs() < 1e-12);
    assert!(partial.predicted_correctness < known_only.predicted_correctness);
    assert!(partial.confidence <= partial.coverage_fraction);
    assert!(partial.confidence < known_only.confidence);
    assert!(!partial.zero_shot_eligible);
}

#[test]
fn digest_prefix_is_not_a_semantic_feature() {
    let mut left = signature();
    left.context_hash = "aaaaaaaaaaaa0000".into();
    let mut right = left.clone();
    right.context_hash = "aaaaaaaaaaaa1111".into();
    let similar_prefix = heuristic_similarity(&left, &right);
    right.context_hash = "bbbbbbbbbbbb1111".into();
    assert_eq!(similar_prefix, heuristic_similarity(&left, &right));
    right.context_hash = left.context_hash.clone();
    assert!(heuristic_similarity(&left, &right) > similar_prefix);
}
