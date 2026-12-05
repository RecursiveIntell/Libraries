mod common;

use common::{blocks_for, build_pool, shape_mha};
use poly_kv::*;
use std::fs;
use std::sync::{
    atomic::{AtomicUsize, Ordering},
    Arc,
};

#[derive(Debug, Clone)]
struct TestKeyCodec {
    id: &'static str,
    version: &'static str,
    revision: u8,
    short_write: bool,
    decode_calls: Arc<AtomicUsize>,
}

impl Default for TestKeyCodec {
    fn default() -> Self {
        Self {
            id: "poly-kv-test:key:fixed-sixteenths",
            version: "1",
            revision: 0,
            short_write: false,
            decode_calls: Arc::new(AtomicUsize::new(0)),
        }
    }
}

impl CodecProfile for TestKeyCodec {
    fn codec_id(&self) -> CodecId {
        CodecId::new(self.id).unwrap()
    }
    fn codec_version(&self) -> &str {
        self.version
    }
    fn profile_digest(&self) -> CodecProfileDigest {
        CodecProfileDigest::from_parts(&[b"private fixture profile", &[self.revision]])
    }
    fn fixed_rate_bits(&self) -> Option<u16> {
        Some(8)
    }
    fn block_dim(&self) -> Option<u16> {
        None
    }
    fn is_lossy(&self) -> bool {
        true
    }
}

impl TestKeyCodec {
    fn header(shape: &KvTensorShape, layer: LayerId) -> [u8; 4] {
        // Fit the synthetic fixture only; this is not a production codec.
        [
            0xa6,
            layer.0 as u8,
            shape.head_dim as u8,
            u8::from(shape.layout == KvLayout::LayersTokensHeadsDim),
        ]
    }

    fn quantize(x: f32) -> i8 {
        (x * 16.0).round() as i8
    }
    fn reconstruct(x: i8) -> f32 {
        f32::from(x) / 16.0
    }
}

impl KeyCodec for TestKeyCodec {
    fn encode_keys(
        &self,
        shape: &KvTensorShape,
        layer: LayerId,
        input: &[f32],
    ) -> Result<Vec<u8>, PolyKvError> {
        let mut bytes = Self::header(shape, layer).to_vec();
        bytes.extend(input.iter().map(|&x| Self::quantize(x).to_le_bytes()[0]));
        Ok(bytes)
    }

    fn decode_keys(
        &self,
        shape: &KvTensorShape,
        layer: LayerId,
        bytes: &[u8],
        out: &mut [f32],
    ) -> Result<(), PolyKvError> {
        self.decode_calls.fetch_add(1, Ordering::Relaxed);
        if !bytes.starts_with(&Self::header(shape, layer)) || bytes.len() != out.len() + 4 {
            return Err(PolyKvError::Codec(
                "fixture wire coordinate or length mismatch".into(),
            ));
        }
        if !self.short_write {
            for (value, &byte) in out.iter_mut().zip(&bytes[4..]) {
                *value = Self::reconstruct(i8::from_le_bytes([byte]));
            }
        }
        Ok(())
    }
}

fn builder(shape: KvTensorShape, max_key_mse: f64) -> PoolBuilder {
    let mut policy = CompressionPolicyV1::alpha_reference();
    policy.quality_gate.max_key_mse = max_key_mse;
    SharedKvPool::builder()
        .shape(shape)
        .model_fingerprint(ModelFingerprint::new("synthetic:key-seam-model").unwrap())
        .tokenizer_fingerprint(TokenizerFingerprint::new("synthetic:key-seam-tokenizer").unwrap())
        .policy(policy)
}

fn custom() -> SharedKvPool {
    let mut shape = shape_mha();
    shape.layout = KvLayout::LayersTokensHeadsDim;
    let blocks = blocks_for(&shape);
    builder(shape, 0.01)
        .custom_key_codec(TestKeyCodec::default())
        .build_from_exact_blocks(blocks)
        .unwrap()
}

fn with_store(test: &str, run: impl FnOnce(&KvPoolStore)) {
    let dir = std::env::temp_dir().join(format!("key-codec-seam-{}-{test}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    run(&KvPoolStore::open(&dir).unwrap());
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn custom_keys_dispatch_on_build_read_bundle_directory_and_exact_tail() {
    let original = custom();
    let bundle = encode_pool_bundle(&original).unwrap();
    let from_bundle =
        decode_pool_bundle_with_codecs(&bundle, TestKeyCodec::default(), RawExactValueCodec)
            .unwrap();
    assert_eq!(encode_pool_bundle(&from_bundle).unwrap(), bundle);
    with_store("roundtrip", |store| {
        let stored = store.persist(&original).unwrap();
        let from_disk = store
            .load_pool_with_codecs(
                &stored.manifest.manifest_digest,
                TestKeyCodec::default(),
                RawExactValueCodec,
            )
            .unwrap();

        let shape = original.manifest().shape.clone();
        let blocks = blocks_for(&shape);
        let request =
            KvSliceRequest::layer_span(LayerId(1), TokenSpan::new(0, shape.seq_len).unwrap())
                .for_role(KvRole::Key);
        let key_exact = blocks
            .iter()
            .find(|b| b.layer == LayerId(1) && b.role == KvRole::Key)
            .unwrap();
        let value_exact = blocks
            .iter()
            .find(|b| b.layer == LayerId(1) && b.role == KvRole::Value)
            .unwrap();
        let expected: Vec<_> = key_exact
            .data
            .iter()
            .map(|&x| TestKeyCodec::reconstruct(TestKeyCodec::quantize(x)))
            .collect();
        assert_ne!(
            expected, key_exact.data,
            "the fixture must detect exact fallback"
        );
        let q8 = builder(shape.clone(), 0.01)
            .build_from_exact_blocks(blocks.clone())
            .unwrap();
        assert_ne!(
            q8.attach_reader(ReaderConfig::default())
                .unwrap()
                .decode_slice(request.clone())
                .unwrap()
                .data,
            expected,
            "the fixture must detect accidental Q8 fallback",
        );

        for pool in [&original, &from_bundle, &from_disk] {
            assert_eq!(pool.manifest(), original.manifest());
            let receipt = pool.build_receipt();
            let expected_receipt = original.build_receipt();
            assert_eq!(receipt.manifest_digest, expected_receipt.manifest_digest);
            assert_eq!(receipt.input_digest, expected_receipt.input_digest);
            assert_eq!(receipt.memory, expected_receipt.memory);
            assert_eq!(receipt.quality_gate, expected_receipt.quality_gate);
            // Directory receipts pass through legacy serde_json F64 parsing, which
            // can round an evaluation metric by one ulp. The binary owner bundle
            // is compared byte-for-byte separately.
            for (reopened, original) in receipt
                .compression_evals
                .iter()
                .zip(&expected_receipt.compression_evals)
            {
                assert_eq!(
                    reopened.realized_encoded_bytes,
                    original.realized_encoded_bytes
                );
                let reopened = &reopened.eval;
                let original = &original.eval;
                assert_eq!(reopened.passed, original.passed);
                assert!((reopened.mse.unwrap() - original.mse.unwrap()).abs() <= f64::EPSILON);
                assert!(
                    (reopened.cosine_similarity.unwrap() - original.cosine_similarity.unwrap())
                        .abs()
                        <= f64::EPSILON
                );
                assert!(
                    (reopened.max_abs_error.unwrap() - original.max_abs_error.unwrap()).abs()
                        <= f64::EPSILON
                );
            }
            let reader = pool.attach_reader(ReaderConfig::default()).unwrap();
            let key = reader.decode_slice(request.clone()).unwrap();
            assert_eq!(key.data, expected);
            assert!(key.receipt.fallback.is_none());
            assert_eq!(
                key.receipt.source_encoded_bytes,
                (expected.len() + 4) as u64
            );
            let fallback = reader.decode_slice_exact_fallback(request.clone()).unwrap();
            assert_eq!(fallback.data, key_exact.data);
            assert_eq!(fallback.receipt.fallback.unwrap().role, KvRole::Key);
            let value = reader.decode_layer(LayerId(1)).unwrap().value.data;
            assert_eq!(value, value_exact.data);

            let mut branch = pool.fork(BranchConfig::new("fixture-branch")).unwrap();
            branch
                .append(&vec![7; shape.seq_len as usize], blocks.clone())
                .unwrap();
            let branch_state = branch.decode_combined_layer(LayerId(1)).unwrap();
            assert_eq!(
                branch_state.0,
                [expected.as_slice(), &key_exact.data].concat()
            );
            assert_eq!(
                branch_state.1,
                [value_exact.data.as_slice(), &value_exact.data].concat()
            );
            assert_eq!(reader.decode_slice(request.clone()).unwrap().data, expected);
        }

        assert_eq!(
            original.manifest().policy.key_codec_id,
            TestKeyCodec::default().codec_id()
        );
        assert!(
            original
                .build_receipt()
                .quality_gate
                .observed_key_mse
                .unwrap()
                > 0.0
        );
        for report in original
            .build_receipt()
            .compression_evals
            .iter()
            .filter(|r| r.role == KvRole::Key)
        {
            assert_eq!(report.realized_encoded_bytes, (expected.len() + 4) as u64);
            assert!(report.eval.passed);
        }
    });
}

#[test]
fn unknown_codec_and_identity_mismatches_never_invoke_decoder() {
    let pool = custom();
    let bundle = encode_pool_bundle(&pool).unwrap();
    let digest = pool.manifest().manifest_digest;
    let q8_bundle = encode_pool_bundle(&build_pool(shape_mha())).unwrap();
    assert!(decode_pool_bundle_with_value_codec(&bundle, RawExactValueCodec).is_err());
    with_store("wrong-codec", |store| {
        store.persist(&pool).unwrap();
        assert!(store
            .load_pool_with_value_codec(&digest, RawExactValueCodec)
            .is_err());

        let candidates = [
            TestKeyCodec {
                id: "poly-kv-test:another-key",
                ..Default::default()
            },
            TestKeyCodec {
                version: "2",
                ..Default::default()
            },
            TestKeyCodec {
                revision: 1,
                ..Default::default()
            },
            TestKeyCodec {
                id: "poly-kv:q8-key:symmetric-per-block",
                ..Default::default()
            },
        ];
        for custom in candidates {
            let bundle_error =
                decode_pool_bundle_with_codecs(&bundle, custom.clone(), RawExactValueCodec)
                    .unwrap_err();
            let disk_error = store
                .load_pool_with_codecs(&digest, custom.clone(), RawExactValueCodec)
                .unwrap_err();
            assert!(matches!(bundle_error, PolyKvError::Manifest(_)));
            assert!(matches!(disk_error, PolyKvError::Manifest(_)));
            assert_eq!(custom.decode_calls.load(Ordering::Relaxed), 0);
        }
        let custom = TestKeyCodec::default();
        assert!(
            decode_pool_bundle_with_codecs(&q8_bundle, custom.clone(), RawExactValueCodec).is_err()
        );
        assert_eq!(custom.decode_calls.load(Ordering::Relaxed), 0);
    });
}

#[test]
fn custom_codec_quality_is_independently_measured_and_partial_writes_are_rejected() {
    let shape = shape_mha();
    let blocks = blocks_for(&shape);
    let too_low = builder(shape.clone(), 0.0)
        .custom_key_codec(TestKeyCodec::default())
        .build_from_exact_blocks(blocks.clone())
        .unwrap_err();
    assert!(matches!(too_low, PolyKvError::QualityGateFailed(_)));
    let short = TestKeyCodec {
        short_write: true,
        ..Default::default()
    };
    let short_error = builder(shape.clone(), 0.01)
        .custom_key_codec(short.clone())
        .build_from_exact_blocks(blocks.clone())
        .unwrap_err();
    assert!(matches!(short_error, PolyKvError::Codec(reason) if reason.contains("did not fill")));

    let reserved = TestKeyCodec {
        id: "poly-kv:q8-key:symmetric-per-block",
        ..Default::default()
    };
    let reserved_error = builder(shape, 0.01)
        .custom_key_codec(reserved.clone())
        .build_from_exact_blocks(blocks)
        .unwrap_err();
    assert!(
        matches!(reserved_error, PolyKvError::Manifest(reason) if reason.contains("reserved legacy Q8"))
    );
    assert_eq!(reserved.decode_calls.load(Ordering::Relaxed), 0);

    let bundle = encode_pool_bundle(&custom()).unwrap();
    assert!(matches!(
        decode_pool_bundle_with_codecs(&bundle, short, RawExactValueCodec),
        Err(PolyKvError::Codec(reason)) if reason.contains("did not fill")
    ));
}

#[cfg(feature = "fibquant-adapter")]
#[test]
fn q8_attention_and_fib_convenience_reopen_do_not_choose_a_custom_key_fallback() {
    use poly_kv::adapters::fibquant::FibQuantValueCodec;
    let shape = shape_mha();
    let blocks = blocks_for(&shape);
    let mut policy = CompressionPolicyV1::alpha_reference();
    policy.quality_gate.max_key_mse = 0.01;
    policy.quality_gate.max_value_mse = 1.0;
    let value_codec = FibQuantValueCodec::new(shape.head_dim as usize, 2, 4, 7)
        .unwrap()
        .with_max_mse(1.0)
        .unwrap();
    let custom = builder(shape, 0.01)
        .policy(policy)
        .custom_key_codec(TestKeyCodec::default())
        .value_codec(value_codec.clone())
        .build_from_exact_blocks(blocks)
        .unwrap();
    let bundle = encode_pool_bundle(&custom).unwrap();
    assert!(matches!(decode_fibquant_pool_bundle(&bundle, 1.0),
        Err(PolyKvError::Manifest(reason)) if reason.contains("explicit codec admission")));
    assert!(decode_pool_bundle_with_codecs(&bundle, TestKeyCodec::default(), value_codec).is_ok());
    assert!(matches!(
        custom.prepare_q8_fib_attention_index(0, 0),
        Err(PolyKvError::UnsupportedAdapter {
            adapter: "q8-fib-attention",
            ..
        })
    ));
}

#[cfg(feature = "fibquant-adapter")]
#[test]
fn decoded_key_reference_ranks_reconstructed_keys_and_only_decodes_selected_fib_values() {
    use poly_kv::adapters::fibquant::FibQuantValueCodec;
    for layout in [
        KvLayout::LayersHeadsTokensDim,
        KvLayout::LayersTokensHeadsDim,
    ] {
        let mut shape = shape_mha();
        shape.layout = layout;
        let n = shape.seq_len as usize;
        let dim = shape.head_dim as usize;
        let heads = shape.key_heads as usize;
        let mut blocks = Vec::new();
        for layer in 0..shape.layers as usize {
            for role in [KvRole::Key, KvRole::Value] {
                let mut data = vec![0.0; shape.layer_element_count(role).unwrap()];
                for head in 0..heads {
                    let winner = layer * heads + head;
                    for token in 0..n {
                        let slot = match shape.layout {
                            KvLayout::LayersHeadsTokensDim => head * n + token,
                            KvLayout::LayersTokensHeadsDim => token * heads + head,
                            _ => unreachable!(),
                        };
                        let row = &mut data[slot * dim..(slot + 1) * dim];
                        if role == KvRole::Key {
                            // The higher exact key rounds to the same custom value.
                            // Reference ranking must use the reconstructed keys and
                            // return the earlier token, not the higher exact score.
                            row[0] = if token == winner {
                                0.55
                            } else if token == winner + 1 {
                                0.57
                            } else {
                                -0.25
                            };
                            row[1] = 0.125;
                        } else {
                            row[usize::from(token != n - 1)] =
                                (1 + (layer * heads + head) * n + token) as f32 / 32.0;
                            row[2] = 0.125;
                        }
                    }
                }
                blocks.push(
                    ExactKvBlock::new(role, LayerId(layer as u32), shape.clone(), data).unwrap(),
                );
            }
        }
        let key = TestKeyCodec::default();
        let value = FibQuantValueCodec::new(dim, 2, 4, 7)
            .unwrap()
            .with_max_mse(1.0)
            .unwrap();
        let mut policy = CompressionPolicyV1::alpha_reference();
        policy.quality_gate.max_value_mse = 1.0;
        let pool = builder(shape.clone(), 0.01)
            .policy(policy)
            .custom_key_codec(key.clone())
            .value_codec(value.clone())
            .build_from_exact_blocks(blocks)
            .unwrap();
        let reader = pool.attach_reader(ReaderConfig::default()).unwrap();
        let q = [1.0, 0.0, 0.0, 0.0];
        for layer in 0..shape.layers as usize {
            for head in 0..heads {
                let winner = layer * heads + head;
                let before = key.decode_calls.load(Ordering::Relaxed);
                let index = pool
                    .prepare_decoded_key_fib_attention_index(layer, head)
                    .unwrap();
                assert_eq!(key.decode_calls.load(Ordering::Relaxed), before);
                let empty = pool
                    .attention_topk_decoded_key_fib_prepared(&index, &q, 0)
                    .unwrap();
                assert_eq!(empty.receipt.decoded_key_vectors, 0);
                assert_eq!(empty.receipt.decoded_value_vectors, 0);
                assert_eq!(key.decode_calls.load(Ordering::Relaxed), before);
                let hit = pool
                    .clone()
                    .attention_topk_decoded_key_fib_prepared(&index, &q, 1)
                    .unwrap();
                assert_eq!(key.decode_calls.load(Ordering::Relaxed), before + 1);
                let expected = reader
                    .decode_slice(
                        KvSliceRequest::layer_span(
                            LayerId(layer as u32),
                            TokenSpan::new(winner as u64, winner as u64 + 1).unwrap(),
                        )
                        .for_head(HeadId(head as u32))
                        .for_role(KvRole::Value),
                    )
                    .unwrap();
                assert_eq!(hit.hits[0].token_index, winner);
                assert_eq!(hit.hits[0].score, 0.5625);
                assert_eq!(hit.hits[0].value, expected.data);
                assert_eq!(hit.receipt.layer_idx, layer as u32);
                assert_eq!(hit.receipt.head_idx, head as u32);
                assert_eq!(hit.receipt.decoded_key_vectors, (n * heads) as u64);
                assert_eq!(hit.receipt.decoded_value_vectors, 1);
                assert_eq!(hit.receipt.key_codec_id, key.codec_id());
                assert_eq!(hit.receipt.key_profile_digest, key.profile_digest());
                assert_eq!(hit.receipt.value_codec_id, value.codec_id());
                hit.receipt.validate().unwrap();
                let mut dishonest = hit.receipt;
                dishonest.decoded_key_vectors = 0;
                assert!(dishonest.validate().is_err());
            }
        }
        let bundle = encode_pool_bundle(&pool).unwrap();
        let cold = decode_pool_bundle_with_codecs(&bundle, key.clone(), value).unwrap();
        let index = pool.prepare_decoded_key_fib_attention_index(1, 1).unwrap();
        let before = key.decode_calls.load(Ordering::Relaxed);
        assert!(matches!(
            cold.attention_topk_decoded_key_fib_prepared(&index, &q, 1),
            Err(PolyKvError::Manifest(reason)) if reason.contains("different pool")
        ));
        assert!(matches!(
            pool.attention_topk_decoded_key_fib_prepared(&index, &[f32::NAN; 4], 1),
            Err(PolyKvError::Codec(reason)) if reason.contains("non-finite value")
        ));
        assert_eq!(key.decode_calls.load(Ordering::Relaxed), before);
        assert_eq!(
            cold.attention_topk_decoded_key_fib(1, 1, &q, 1)
                .unwrap()
                .hits[0]
                .token_index,
            3
        );
        assert!(matches!(
            build_pool(shape_mha()).prepare_decoded_key_fib_attention_index(0, 0),
            Err(PolyKvError::UnsupportedAdapter { .. })
        ));
    }
}

fn run_checked_branches_across_reopen<V: ValueCodec + Clone + 'static>(
    value: V,
    wrong_profile: Option<V>,
) {
    for layout in [
        KvLayout::LayersHeadsTokensDim,
        KvLayout::LayersTokensHeadsDim,
    ] {
        let mut shape = shape_mha();
        shape.layout = layout;
        let key = TestKeyCodec::default();
        let mut policy = CompressionPolicyV1::alpha_reference();
        policy.quality_gate.max_key_mse = 0.01;
        policy.quality_gate.max_value_mse = 1.0;
        let exact_prefix = blocks_for(&shape);
        let original = builder(shape.clone(), 0.01)
            .policy(policy)
            .custom_key_codec(key.clone())
            .value_codec(value.clone())
            .build_from_exact_blocks(exact_prefix.clone())
            .unwrap();
        let bundle = encode_pool_bundle(&original).unwrap();
        with_store("checked-branches", |store| {
            let stored = store.persist(&original).unwrap();
            let digest = &stored.manifest.manifest_digest;
            if let Some(wrong) = &wrong_profile {
                let before = key.decode_calls.load(Ordering::Relaxed);
                assert!(
                    decode_pool_bundle_with_codecs(&bundle, key.clone(), wrong.clone()).is_err()
                );
                assert!(store
                    .load_pool_with_codecs(digest, key.clone(), wrong.clone())
                    .is_err());
                assert_eq!(key.decode_calls.load(Ordering::Relaxed), before);
            }
            let bundled =
                decode_pool_bundle_with_codecs(&bundle, key.clone(), value.clone()).unwrap();
            let stored = store
                .load_pool_with_codecs(digest, key.clone(), value.clone())
                .unwrap();
            let exact_tail = |tokens: &[u32]| {
                let mut batch_shape = shape.clone();
                batch_shape.seq_len = tokens.len() as u64;
                let mut batch = blocks_for(&batch_shape);
                for block in &mut batch {
                    for (i, x) in block.data.iter_mut().enumerate() {
                        // Use exactly representable and distinguishable tail tensors.
                        // These are synthetic token IDs, not model-captured caches.
                        *x = tokens[0] as f32
                            + block.layer.0 as f32 / 8.0
                            + (if block.role == KvRole::Key { 0.25 } else { 0.5 })
                            + i as f32 / 256.0;
                    }
                }
                batch
            };
            let a1 = exact_tail(&[101]);
            let a2 = exact_tail(&[102, 103]);
            let b1 = exact_tail(&[201, 202]);
            let layer = LayerId(1);
            let reader = original.attach_reader(ReaderConfig::default()).unwrap();
            let prefix = reader.decode_layer(layer).unwrap();
            assert_eq!(prefix.key.receipt.fallback, None);
            assert_eq!(prefix.value.receipt.fallback, None);
            let request =
                KvSliceRequest::layer_span(layer, TokenSpan::new(0, shape.seq_len).unwrap());
            assert!(encode_pool_bundle(&bundled).unwrap() == bundle);
            for pool in [&original, &bundled, &stored] {
                assert_eq!(pool.manifest(), original.manifest());
                let before_branches = encode_pool_bundle(pool).unwrap();
                let mut a = pool.fork(BranchConfig::new("a")).unwrap();
                let mut b = pool.fork(BranchConfig::new("b")).unwrap();
                a.append_checked(&[101], a1.clone()).unwrap();
                let before_a = a.decode_combined_layer(layer).unwrap();
                let before_b = b.decode_combined_layer(layer).unwrap();
                let mut invalid = a2.clone();
                invalid.last_mut().unwrap().data[0] = f32::INFINITY;
                assert!(a.append_checked(&[102, 103], invalid).is_err());
                assert_eq!(a.tail_len(), 1);
                assert_eq!(a.current_seq_len(), shape.seq_len + 1);
                assert_eq!(a.decode_combined_layer(layer).unwrap(), before_a);
                assert_eq!(b.decode_combined_layer(layer).unwrap(), before_b);
                b.append_checked(&[201, 202], b1.clone()).unwrap();
                a.append_checked(&[102, 103], a2.clone()).unwrap();
                assert_eq!((a.tail_len(), b.tail_len()), (3, 2));
                for (branch, batches) in [
                    (&a, vec![a1.as_slice(), a2.as_slice()]),
                    (&b, vec![b1.as_slice()]),
                ] {
                    let (keys, values) = branch.decode_combined_layer(layer).unwrap();
                    let reader = pool.attach_reader(ReaderConfig::default()).unwrap();
                    for (role, prefix_rows, combined) in [
                        (KvRole::Key, prefix.key.data.as_slice(), keys),
                        (KvRole::Value, prefix.value.data.as_slice(), values),
                    ] {
                        let in_role =
                            |block: &&ExactKvBlock| block.layer == layer && block.role == role;
                        let fallback = reader
                            .decode_slice_exact_fallback(request.clone().for_role(role))
                            .unwrap();
                        assert_eq!(fallback.receipt.fallback.unwrap().role, role);
                        assert_eq!(
                            fallback.data,
                            exact_prefix.iter().find(in_role).unwrap().data
                        );
                        let heads = shape.heads_for(role) as usize;
                        let dim = shape.head_dim as usize;
                        let total = branch.current_seq_len() as usize;
                        let offset = |length, head, token| {
                            dim * match shape.layout {
                                KvLayout::LayersHeadsTokensDim => head * length + token,
                                KvLayout::LayersTokensHeadsDim => token * heads + head,
                                KvLayout::RuntimeSpecific(_) => unreachable!(),
                            }
                        };
                        assert_eq!(combined.len(), total * heads * dim);
                        for head in 0..heads {
                            let mut cursor = 0;
                            for (length, input) in
                                std::iter::once((shape.seq_len as usize, prefix_rows)).chain(
                                    batches.iter().map(|batch| {
                                        let block = batch.iter().find(in_role).unwrap();
                                        (block.shape.seq_len as usize, block.data.as_slice())
                                    }),
                                )
                            {
                                for token in 0..length {
                                    let src = offset(length, head, token);
                                    let dst = offset(total, head, cursor + token);
                                    assert_eq!(&combined[dst..dst + dim], &input[src..src + dim]);
                                }
                                cursor += length;
                            }
                            assert_eq!(cursor, total);
                        }
                    }
                }
                // Compare each owner to itself: the directory receipt passes
                // through the legacy JSON f64 reader, unlike the binary bundle.
                assert!(encode_pool_bundle(pool).unwrap() == before_branches);
            }
        });
    }
}

#[test]
fn alternate_key_raw_value_checked_branches_from_reopened_prefix() {
    run_checked_branches_across_reopen(RawExactValueCodec, None);
}

#[cfg(feature = "fibquant-adapter")]
#[test]
fn alternate_key_fib_value_checked_branches_from_reopened_prefix() {
    use poly_kv::adapters::fibquant::FibQuantValueCodec;
    let fib = |seed| {
        FibQuantValueCodec::new(4, 2, 4, seed)
            .unwrap()
            .with_max_mse(1.0)
            .unwrap()
    };
    run_checked_branches_across_reopen(fib(7), Some(fib(8)));
}
