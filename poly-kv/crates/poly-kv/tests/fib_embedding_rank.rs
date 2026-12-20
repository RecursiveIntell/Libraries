#![cfg(feature = "fibquant-adapter")]

use poly_kv::adapters::fibquant::FibQuantValueCodec;
use poly_kv::*;

const QUERY: [f32; 8] = [1.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0];
const EMBEDDINGS: [[f32; 8]; 2] = [
    [
        -0.039037928,
        0.066977926,
        0.014856647,
        -0.31942034,
        -0.48394024,
        -0.24620955,
        -0.510243,
        -0.5801506,
    ],
    [
        -0.21882866,
        0.5189524,
        -0.5455254,
        -0.18295039,
        0.1420004,
        -0.31443727,
        -0.3702725,
        -0.3091875,
    ],
];

fn shape(layers: u32, key_heads: u32, value_heads: u32, seq_len: u64) -> KvTensorShape {
    KvTensorShape::gqa(
        layers,
        key_heads,
        value_heads,
        seq_len,
        8,
        KvLayout::LayersHeadsTokensDim,
        DType::F32,
    )
    .unwrap()
}

fn build_pool(
    shape: KvTensorShape,
    keys: &[f32],
    values: &[f32],
    codec: impl ValueCodec + 'static,
    budget: f64,
) -> SharedKvPool {
    let mut blocks = Vec::new();
    for layer in 0..shape.layers {
        for (role, data) in [(KvRole::Key, keys), (KvRole::Value, values)] {
            blocks.push(
                ExactKvBlock::new(role, LayerId(layer), shape.clone(), data.to_vec()).unwrap(),
            );
        }
    }
    let mut policy = CompressionPolicyV1::alpha_reference();
    policy.quality_gate.max_value_mse = budget;
    SharedKvPool::builder()
        .model_fingerprint(ModelFingerprint::new("synthetic:fib-embedding").unwrap())
        .tokenizer_fingerprint(TokenizerFingerprint::new("synthetic:fib-embedding").unwrap())
        .shape(shape)
        .policy(policy)
        .exact_fallback(ExactFallback::from_blocks(blocks.clone()))
        .value_codec(codec)
        .build_from_blocks(blocks)
        .unwrap()
}

fn default_codec() -> FibQuantValueCodec {
    FibQuantValueCodec::new(8, 4, 32, 42)
        .unwrap()
        .with_max_mse(0.01)
        .unwrap()
}

fn bridge_pool() -> SharedKvPool {
    let data = EMBEDDINGS.concat();
    build_pool(shape(1, 1, 1, 2), &data, &data, default_codec(), 0.01)
}

#[test]
fn fib_candidates_preserve_legacy_surrogate_and_cold_reload() {
    let pool = bridge_pool();
    let source = pool.prepare_fib_embedding_index().unwrap();
    assert_eq!(source.num_tokens(), 2);
    assert_eq!(
        source.fib_profile_digest(),
        default_codec().fib_profile_digest()
    );

    let bundle = encode_pool_bundle(&pool).unwrap();
    let cold = decode_fibquant_pool_bundle(&bundle, 0.01).unwrap();
    for current in [&pool, &cold] {
        let index = current.prepare_fib_embedding_index().unwrap();
        let shortlist = current
            .fib_embedding_topk_prepared(&index, &QUERY, usize::MAX)
            .unwrap();
        let legacy_index = current.prepare_compressed_index(0, 0).unwrap();
        let legacy = current
            .attention_topk_compressed_prepared(&legacy_index, &QUERY, 2)
            .unwrap();
        let legacy_candidates: Vec<_> = legacy
            .hits
            .iter()
            .map(|hit| FibEmbeddingCandidate {
                token_index: hit.token_index,
                score: hit.score,
            })
            .collect();
        assert_eq!(shortlist, legacy_candidates);
        assert_eq!(shortlist[0].token_index, 1);
        assert_eq!(shortlist[1].token_index, 0);
        assert!((shortlist[0].score - 0.03010948).abs() < 1.0e-5);
        assert!((shortlist[1].score - (-0.24077934)).abs() < 1.0e-5);
        assert_eq!(
            current
                .fib_embedding_topk_prepared(&index, &QUERY, 1)
                .unwrap(),
            shortlist[..1],
        );
    }

    let span = TokenSpan::new(0, 2).unwrap();
    let request = KvSliceRequest::layer_span(LayerId(0), span).for_role(KvRole::Key);
    let q8 = cold
        .attach_reader(ReaderConfig::default())
        .unwrap()
        .decode_slice(request)
        .unwrap();
    assert!(q8.data[0] > q8.data[8] + 0.1, "Q8 ranks token 0 first");
}

#[test]
fn index_accepts_a_clone_but_not_a_reload_or_unrelated_instance() {
    let pool = bridge_pool();
    let index = pool.prepare_fib_embedding_index().unwrap();
    let clone = pool.clone();
    let independent = bridge_pool();
    let bundle = encode_pool_bundle(&pool).unwrap();
    let cold = decode_fibquant_pool_bundle(&bundle, 0.01).unwrap();

    assert_eq!(pool.manifest(), cold.manifest());
    drop(pool);
    assert!(clone.fib_embedding_topk_prepared(&index, &QUERY, 1).is_ok());
    for other in [&independent, &cold] {
        assert!(matches!(
            other.fib_embedding_topk_prepared(&index, &QUERY, 0),
            Err(PolyKvError::Manifest(reason)) if reason.contains("different pool instance")
        ));
    }
    drop(clone);
    assert!(cold.fib_embedding_topk_prepared(&index, &QUERY, 1).is_err());
    let fresh = cold.prepare_fib_embedding_index().unwrap();
    assert!(cold.fib_embedding_topk_prepared(&fresh, &QUERY, 1).is_ok());
}

#[test]
fn ties_are_by_ascending_token_and_malformed_queries_are_rejected() {
    let pool = bridge_pool();
    let index = pool.prepare_fib_embedding_index().unwrap();
    let zero_query = [0.0; 8];
    let candidates = pool
        .fib_embedding_topk_prepared(&index, &zero_query, 2)
        .unwrap();
    assert_eq!(
        candidates,
        [
            FibEmbeddingCandidate {
                token_index: 0,
                score: 0.0,
            },
            FibEmbeddingCandidate {
                token_index: 1,
                score: 0.0,
            },
        ]
    );
    assert!(pool
        .fib_embedding_topk_prepared(&index, &QUERY, 0)
        .unwrap()
        .is_empty());
    assert!(pool
        .fib_embedding_topk_prepared(&index, &QUERY[1..], 1)
        .is_err());
    assert!(pool
        .fib_embedding_topk_prepared(&index, &[f32::NAN; 8], 0)
        .is_err());
    assert!(pool
        .fib_embedding_topk_prepared(&index, &[f32::INFINITY; 8], 1)
        .is_err());
    assert!(pool
        .fib_embedding_topk_prepared(&index, &[f32::MAX; 8], 1)
        .is_err());
}

#[test]
fn rejects_other_roles_or_shapes_without_changing_legacy_access() {
    let data = EMBEDDINGS.concat();
    let mut non_identical = data.clone();
    non_identical[0] += 0.01;
    let input = build_pool(
        shape(1, 1, 1, 2),
        &non_identical,
        &data,
        default_codec(),
        0.01,
    );
    assert!(matches!(
        input.prepare_fib_embedding_index(),
        Err(PolyKvError::Manifest(reason)) if reason.contains("identical exact K/V")
    ));
    assert!(input.prepare_compressed_index(0, 0).is_ok());

    let raw = build_pool(shape(1, 1, 1, 2), &data, &data, RawExactValueCodec, 0.01);
    assert!(matches!(
        raw.prepare_fib_embedding_index(),
        Err(PolyKvError::Codec(reason)) if reason.contains("admitted FibQuant")
    ));

    for shape in [shape(2, 1, 1, 2), shape(1, 2, 2, 1), shape(1, 2, 1, 1)] {
        let keys = vec![0.125; shape.layer_element_count(KvRole::Key).unwrap()];
        let values = vec![0.125; shape.layer_element_count(KvRole::Value).unwrap()];
        let multi = build_pool(shape, &keys, &values, default_codec(), 0.01);
        assert!(matches!(
            multi.prepare_fib_embedding_index(),
            Err(PolyKvError::InvalidShape { .. })
        ));
    }
}

#[test]
fn rejects_mixed_raw_fallback_instead_of_compacting_token_positions() {
    let data = [EMBEDDINGS[0], [0.0; 8], EMBEDDINGS[1]].concat();
    let pool = build_pool(shape(1, 1, 1, 3), &data, &data, default_codec(), 0.01);
    let bundle = encode_pool_bundle(&pool).unwrap();
    let cold = decode_fibquant_pool_bundle(&bundle, 0.01).unwrap();
    for current in [&pool, &cold] {
        let legacy = current.prepare_compressed_index(0, 0).unwrap();
        assert_eq!(legacy.num_tokens, 3);
        assert_eq!(
            legacy.value_codes.len(),
            2,
            "legacy reader strips the zero/raw slot"
        );
        assert!(matches!(
            current.prepare_fib_embedding_index(),
            Err(PolyKvError::Codec(reason)) if reason.contains("raw fallback rows")
        ));
        let reader = current.attach_reader(ReaderConfig::default()).unwrap();
        let request = KvSliceRequest::layer_span(LayerId(0), TokenSpan::new(1, 2).unwrap())
            .for_role(KvRole::Value);
        assert_eq!(reader.decode_slice(request).unwrap().data, [0.0; 8]);
    }
}

#[test]
fn refuses_a_codec_that_splits_an_embedding_into_multiple_wire_tokens() {
    let data = EMBEDDINGS.concat();
    let wrong_dim = FibQuantValueCodec::new(4, 2, 4, 42)
        .unwrap()
        .with_max_mse(1.0)
        .unwrap();
    let pool = build_pool(shape(1, 1, 1, 2), &data, &data, wrong_dim, 1.0);
    assert!(matches!(
        pool.prepare_fib_embedding_index(),
        Err(PolyKvError::ShapeMismatch { reason }) if reason.contains("vector boundaries")
    ));
}
