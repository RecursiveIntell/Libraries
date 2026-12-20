use poly_kv::*;

fn fixture(layout: KvLayout, key_heads: u32, value_heads: u32) -> (SharedKvPool, KvTensorShape) {
    let shape = KvTensorShape::gqa(1, key_heads, value_heads, 2, 2, layout, DType::F32).unwrap();
    let blocks = [KvRole::Key, KvRole::Value]
        .into_iter()
        .map(|role| {
            ExactKvBlock::new(
                role,
                LayerId(0),
                shape.clone(),
                fixture_rows(&shape, role, 0, 2),
            )
            .unwrap()
        })
        .collect::<Vec<_>>();
    let mut policy = CompressionPolicyV1::alpha_reference();
    policy.quality_gate.max_key_mse = 1.0;
    let pool = SharedKvPool::builder()
        .shape(shape.clone())
        .policy(policy)
        .exact_fallback(ExactFallback::from_blocks(blocks.clone()))
        .model_fingerprint(ModelFingerprint::new("synthetic:branch-layout").unwrap())
        .tokenizer_fingerprint(TokenizerFingerprint::new("synthetic:branch-layout-tok").unwrap())
        .build_from_blocks(blocks)
        .unwrap();
    (pool, shape)
}

fn fixture_rows(shape: &KvTensorShape, role: KvRole, start: usize, end: usize) -> Vec<f32> {
    let mut out = Vec::new();
    let heads = shape.heads_for(role) as usize;
    let mut push_row = |head: usize, token: usize| {
        let base = 1 + head * 20 + token * 2 + if role == KvRole::Value { 10 } else { 0 };
        out.extend_from_slice(&[base as f32, (base + 1) as f32]);
    };
    match shape.layout {
        KvLayout::LayersHeadsTokensDim => {
            for head in 0..heads {
                for token in start..end {
                    push_row(head, token);
                }
            }
        }
        KvLayout::LayersTokensHeadsDim => {
            for token in start..end {
                for head in 0..heads {
                    push_row(head, token);
                }
            }
        }
        _ => unreachable!("fixture supports canonical layouts only"),
    }
    out
}

fn tail(shape: &KvTensorShape, start: usize, end: usize) -> Vec<ExactKvBlock> {
    [KvRole::Key, KvRole::Value]
        .into_iter()
        .map(|role| ExactKvBlock {
            role,
            layer: LayerId(0),
            // Legacy append requires the original shape label even when the
            // payload covers fewer tokens; its public signature is unchanged.
            shape: shape.clone(),
            data: fixture_rows(shape, role, start, end),
        })
        .collect()
}

fn assert_combined(layout: KvLayout, key_heads: u32, value_heads: u32) {
    let (pool, shape) = fixture(layout.clone(), key_heads, value_heads);
    let mut branch = pool.fork(BranchConfig::new("combined-layout")).unwrap();
    let reader = pool.attach_reader(ReaderConfig::default()).unwrap();
    let prefix = reader.decode_layer(LayerId(0)).unwrap();
    assert_eq!(
        branch.decode_combined_layer(LayerId(0)).unwrap(),
        (prefix.key.data.clone(), prefix.value.data.clone())
    );

    branch.append(&[101], tail(&shape, 2, 3)).unwrap();
    branch.append(&[102, 103], tail(&shape, 3, 5)).unwrap();
    assert_eq!(branch.current_seq_len(), 5);
    let (keys, values) = branch.decode_combined_layer(LayerId(0)).unwrap();
    assert_eq!(values, fixture_rows(&shape, KvRole::Value, 0, 5));

    // Prefix keys are Q8-decoded, while tail keys are exact. Compare against
    // their proper per-head/per-token coordinates, not unquantized keys.
    let exact_keys = fixture_rows(&shape, KvRole::Key, 0, 5);
    for token in 0..5 {
        for head in 0..key_heads as usize {
            let offset = |tokens: usize| {
                2 * match layout {
                    KvLayout::LayersHeadsTokensDim => head * tokens + token,
                    KvLayout::LayersTokensHeadsDim => token * key_heads as usize + head,
                    _ => unreachable!(),
                }
            };
            let observed = &keys[offset(5)..offset(5) + 2];
            let expected = if token < 2 {
                &prefix.key.data[offset(2)..offset(2) + 2]
            } else {
                &exact_keys[offset(5)..offset(5) + 2]
            };
            assert_eq!(observed, expected, "key head {head}, token {token}");
        }
    }
}

#[test]
fn keeps_head_major_order_with_unequal_role_heads_and_multiple_appends() {
    assert_combined(KvLayout::LayersHeadsTokensDim, 2, 3);
}

#[test]
fn keeps_token_major_order_with_unequal_role_heads_and_multiple_appends() {
    assert_combined(KvLayout::LayersTokensHeadsDim, 2, 3);
}

#[test]
fn keeps_single_head_order() {
    assert_combined(KvLayout::LayersHeadsTokensDim, 1, 1);
}

#[test]
fn rejects_incomplete_tail_rows_for_either_role_and_layout() {
    for layout in [
        KvLayout::LayersHeadsTokensDim,
        KvLayout::LayersTokensHeadsDim,
    ] {
        let (pool, shape) = fixture(layout, 2, 3);
        for role in [KvRole::Key, KvRole::Value] {
            let mut branch = pool.fork(BranchConfig::new("partial-row")).unwrap();
            branch
                .append_blocks(vec![ExactKvBlock {
                    role,
                    layer: LayerId(0),
                    shape: shape.clone(),
                    data: vec![1.0, 2.0],
                }])
                .unwrap();
            assert!(matches!(
                branch.decode_combined_layer(LayerId(0)),
                Err(PolyKvError::ShapeMismatch { .. })
            ));
        }
    }
}
