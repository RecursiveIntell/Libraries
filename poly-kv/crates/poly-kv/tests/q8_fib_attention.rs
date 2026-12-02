#![cfg(feature = "fibquant-adapter")]

use poly_kv::adapters::fibquant::FibQuantValueCodec;
use poly_kv::*;

const TOKENS: usize = 4;
const DIM: usize = 8;

fn build_pool(shape: KvTensorShape, fib: bool) -> SharedKvPool {
    let mut blocks = Vec::new();
    for layer in 0..shape.layers {
        for role in [KvRole::Key, KvRole::Value] {
            let heads = shape.heads_for(role) as usize;
            let mut data = vec![0.0; shape.layer_element_count(role).unwrap()];
            for head in 0..heads {
                let key_winner = ((layer as usize) * 2 + head) % TOKENS;
                let value_winner = (key_winner + 1) % TOKENS;
                for token in 0..TOKENS {
                    let slot = if shape.layout == KvLayout::LayersTokensHeadsDim {
                        token * heads + head
                    } else {
                        head * TOKENS + token
                    };
                    let vector = &mut data[slot * DIM..(slot + 1) * DIM];
                    if role == KvRole::Key {
                        vector[usize::from(token != key_winner)] = 2.0;
                    } else {
                        // Opposing top slot plus a unique norm for each layer/head/token.
                        vector[usize::from(token != value_winner)] =
                            ((layer as usize * 2 + head) * TOKENS + token + 1) as f32 / 8.0;
                    }
                }
            }
            blocks.push(ExactKvBlock::new(role, LayerId(layer), shape.clone(), data).unwrap());
        }
    }
    let mut policy = CompressionPolicyV1::alpha_reference();
    policy.quality_gate.max_value_mse = 4.0;
    let builder = SharedKvPool::builder()
        .model_fingerprint(ModelFingerprint::new("synthetic:selector-model").unwrap())
        .tokenizer_fingerprint(TokenizerFingerprint::new("synthetic:selector-tokenizer").unwrap())
        .shape(shape)
        .policy(policy)
        .exact_fallback(ExactFallback::from_blocks(blocks.clone()));
    let builder = if fib {
        builder.value_codec(
            FibQuantValueCodec::new(DIM, 2, 4, 7)
                .unwrap()
                .with_max_mse(4.0)
                .unwrap(),
        )
    } else {
        builder
    };
    builder.build_from_blocks(blocks).unwrap()
}

fn shape(layout: KvLayout, key_heads: u32, value_heads: u32) -> KvTensorShape {
    KvTensorShape::gqa(
        2,
        key_heads,
        value_heads,
        TOKENS as u64,
        DIM as u32,
        layout,
        DType::F32,
    )
    .unwrap()
}

fn query() -> [f32; DIM] {
    let mut q = [0.0; DIM];
    q[0] = 1.0;
    q
}

#[test]
fn q8_winners_and_selected_fib_values_use_exact_layer_head_in_both_layouts() {
    for layout in [
        KvLayout::LayersHeadsTokensDim,
        KvLayout::LayersTokensHeadsDim,
    ] {
        let pool = build_pool(shape(layout, 2, 2), true);
        let reader = pool.attach_reader(ReaderConfig::default()).unwrap();
        for layer in 0..2 {
            for head in 0..2 {
                let expected_winner = layer * 2 + head;
                let range =
                    TokenSpan::new(expected_winner as u64, expected_winner as u64 + 1).unwrap();
                let request = KvSliceRequest::layer_span(LayerId(layer as u32), range)
                    .for_role(KvRole::Value)
                    .for_head(HeadId(head as u32));
                let decoded = reader.decode_slice(request).unwrap();
                let direct = pool
                    .attention_topk_q8_fib(layer, head, &query(), 1)
                    .unwrap();
                let index = pool.prepare_q8_fib_attention_index(layer, head).unwrap();
                let prepared = pool
                    .attention_topk_q8_fib_prepared(&index, &query(), 1)
                    .unwrap();
                for result in [direct, prepared] {
                    assert_eq!(result.hits.len(), 1);
                    assert_eq!(result.hits[0].token_index, expected_winner);
                    assert_eq!(result.hits[0].score, 2.0);
                    assert_eq!(result.hits[0].value, decoded.data);
                    assert_eq!(result.receipt.layer_idx, layer as u32);
                    assert_eq!(result.receipt.head_idx, head as u32);
                    assert_eq!(result.receipt.total_candidates, 4);
                    assert_eq!(result.receipt.decoded_value_vectors, 1);
                    assert_eq!(result.receipt.full_decode_value_count, 8);
                    assert!(!result.receipt.full_layer_decoded);
                    assert_eq!(
                        result.receipt.codec_used,
                        "q8-symmetric-per-block-keys+fibquant-values"
                    );
                    assert_eq!(
                        result.receipt.pool_id,
                        pool.manifest().manifest_digest.to_string()
                    );
                    result.receipt.validate().unwrap();
                }
            }
        }
    }
}

#[test]
fn prepared_index_is_bound_to_exact_pool_instance_and_reopen_reprepares() {
    let pool = build_pool(shape(KvLayout::LayersHeadsTokensDim, 2, 2), true);
    let index = pool.prepare_q8_fib_attention_index(1, 1).unwrap();
    let clone = pool.clone();
    let expected = clone
        .attention_topk_q8_fib_prepared(&index, &query(), 1)
        .unwrap();
    let other = build_pool(shape(KvLayout::LayersHeadsTokensDim, 2, 2), true);
    let bundle = encode_pool_bundle(&pool).unwrap();
    let reopened = decode_fibquant_pool_bundle(&bundle, 4.0).unwrap();
    assert_eq!(reopened.manifest(), pool.manifest());
    assert_eq!(other.manifest().shape, pool.manifest().shape);
    assert_eq!(other.manifest().policy, pool.manifest().policy);
    for foreign in [&other, &reopened] {
        assert!(matches!(
            foreign.attention_topk_q8_fib_prepared(&index, &query(), 1),
            Err(PolyKvError::Manifest(reason)) if reason.contains("different pool instance")
        ));
    }
    let reselected = reopened.attention_topk_q8_fib(1, 1, &query(), 1).unwrap();
    assert_eq!(reselected.hits[0].token_index, 3);
    assert_eq!(reselected.hits[0].value, expected.hits[0].value);
}

#[test]
fn invalid_coordinates_layout_mapping_and_codec_fail_closed() {
    let pool = build_pool(shape(KvLayout::LayersHeadsTokensDim, 2, 2), true);
    for (layer, head) in [(2, 0), (0, 2), (usize::MAX, 0), (0, usize::MAX)] {
        assert!(matches!(
            pool.prepare_q8_fib_attention_index(layer, head),
            Err(PolyKvError::InvalidShape { .. })
        ));
    }
    let mismatched = build_pool(shape(KvLayout::LayersHeadsTokensDim, 1, 2), true);
    assert!(matches!(
        mismatched.attention_topk_q8_fib(0, 0, &query(), 1),
        Err(PolyKvError::InvalidShape { reason }) if reason.contains("equal K/V")
    ));
    let custom = build_pool(
        shape(KvLayout::RuntimeSpecific("custom".into()), 1, 1),
        true,
    );
    assert!(matches!(
        custom.prepare_q8_fib_attention_index(0, 0),
        Err(PolyKvError::InvalidShape { reason }) if reason.contains("runtime-specific")
    ));
    let plain = build_pool(shape(KvLayout::LayersHeadsTokensDim, 1, 1), false);
    assert!(matches!(
        plain.prepare_q8_fib_attention_index(0, 0),
        Err(PolyKvError::Codec(reason)) if reason.contains("admitted FibQuant")
    ));
}

#[test]
fn tie_empty_bounds_and_non_finite_have_explicit_behavior() {
    let pool = build_pool(shape(KvLayout::LayersHeadsTokensDim, 1, 1), true);
    let index = pool.prepare_q8_fib_attention_index(1, 0).unwrap();
    let tied = pool
        .attention_topk_q8_fib_prepared(&index, &[0.0; DIM], usize::MAX)
        .unwrap();
    assert_eq!(
        tied.hits
            .iter()
            .map(|hit| hit.token_index)
            .collect::<Vec<_>>(),
        vec![0, 1, 2, 3]
    );
    assert!(tied.receipt.full_layer_decoded);
    assert_eq!(tied.receipt.decoded_value_vectors, TOKENS as u64);
    let empty = pool
        .attention_topk_q8_fib_prepared(&index, &query(), 0)
        .unwrap();
    assert!(empty.hits.is_empty());
    assert!(!empty.receipt.full_layer_decoded);
    assert_eq!(empty.receipt.decoded_value_vectors, 0);
    for non_finite in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
        assert!(matches!(
            pool.attention_topk_q8_fib_prepared(&index, &[non_finite; DIM], 1),
            Err(PolyKvError::Codec(reason)) if reason.contains("non-finite value")
        ));
    }
    assert!(matches!(
        pool.attention_topk_q8_fib_prepared(&index, &[f32::MAX; DIM], 1),
        Err(PolyKvError::Codec(reason)) if reason.contains("score is not finite")
    ));
    assert!(matches!(
        pool.attention_topk_q8_fib_prepared(&index, &[], 1),
        Err(PolyKvError::ShapeMismatch { .. })
    ));
}
