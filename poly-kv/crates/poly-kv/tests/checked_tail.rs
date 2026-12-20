use poly_kv::*;

fn rows(shape: &KvTensorShape, layer: u32, role: KvRole, tokens: &[usize]) -> Vec<f32> {
    let mut values = Vec::new();
    let heads = shape.heads_for(role) as usize;
    let mut row = |head: usize, token: usize| {
        let base = (1 + 100 * layer as usize + 20 * head + 2 * token) as f32;
        values.extend_from_slice(&[base, -base]);
    };
    match shape.layout {
        KvLayout::LayersHeadsTokensDim => {
            for head in 0..heads {
                for &token in tokens {
                    row(head, token);
                }
            }
        }
        KvLayout::LayersTokensHeadsDim => {
            for &token in tokens {
                for head in 0..heads {
                    row(head, token);
                }
            }
        }
        KvLayout::RuntimeSpecific(_) => unreachable!(),
    }
    values
}

fn blocks(shape: &KvTensorShape, tokens: &[usize]) -> Vec<ExactKvBlock> {
    let mut shape = shape.clone();
    shape.seq_len = tokens.len() as u64;
    (0..shape.layers)
        .flat_map(|layer| [KvRole::Key, KvRole::Value].map(move |role| (layer, role)))
        .map(|(layer, role)| {
            ExactKvBlock::new(
                role,
                LayerId(layer),
                shape.clone(),
                rows(&shape, layer, role, tokens),
            )
            .unwrap()
        })
        .collect()
}

fn fixture(layout: KvLayout) -> (SharedKvPool, KvTensorShape) {
    let shape = KvTensorShape::gqa(2, 2, 3, 3, 2, layout, DType::F32).unwrap();
    let prefix = blocks(&shape, &[0, 1, 2]);
    let mut policy = CompressionPolicyV1::alpha_reference();
    policy.quality_gate.max_key_mse = 1.0;
    let pool = SharedKvPool::builder()
        .shape(shape.clone())
        .policy(policy)
        .exact_fallback(ExactFallback::from_blocks(prefix.clone()))
        .model_fingerprint(ModelFingerprint::new("synthetic:checked-tail").unwrap())
        .tokenizer_fingerprint(TokenizerFingerprint::new("synthetic:checked-tail-tok").unwrap())
        .build_from_blocks(prefix)
        .unwrap();
    (pool, shape)
}

fn decoded(branch: &BranchHandle) -> Vec<(Vec<f32>, Vec<f32>)> {
    (0..branch.pool().manifest().shape.layers)
        .map(|layer| branch.decode_combined_layer(LayerId(layer)).unwrap())
        .collect()
}

#[test]
fn accepts_exact_constructor_short_tails_in_both_layouts() {
    for layout in [
        KvLayout::LayersHeadsTokensDim,
        KvLayout::LayersTokensHeadsDim,
    ] {
        let (pool, shape) = fixture(layout);
        let mut branch = pool.fork(BranchConfig::new("checked")).unwrap();
        let untouched = pool.fork(BranchConfig::new("untouched")).unwrap();
        let prefix = decoded(&branch);
        let short = blocks(&shape, &[3]);
        assert!(matches!(
            branch.append(&[101], short.clone()),
            Err(PolyKvError::ShapeMismatch { .. })
        ));
        assert_eq!(decoded(&branch), prefix);
        branch.append_checked(&[101], short).unwrap();
        let mut next = blocks(&shape, &[4, 5]);
        next.reverse(); // Layer/role matching must not depend on input order.
        branch.append_checked(&[102, 103], next).unwrap();
        assert_eq!(branch.tail_len(), 3);
        assert_eq!(branch.current_seq_len(), 6);
        assert_eq!(decoded(&untouched), prefix);
        for (layer, (keys, values)) in decoded(&branch).into_iter().enumerate() {
            assert_eq!(
                values,
                rows(&shape, layer as u32, KvRole::Value, &[0, 1, 2, 3, 4, 5])
            );
            let expected_tail = rows(&shape, layer as u32, KvRole::Key, &[0, 1, 2, 3, 4, 5]);
            for head in 0..shape.key_heads as usize {
                for token in 0..6 {
                    let offset = |tokens| {
                        2 * match shape.layout {
                            KvLayout::LayersHeadsTokensDim => head * tokens + token,
                            KvLayout::LayersTokensHeadsDim => {
                                token * shape.key_heads as usize + head
                            }
                            KvLayout::RuntimeSpecific(_) => unreachable!(),
                        }
                    };
                    let pos = offset(6);
                    let expected = if token < 3 {
                        let from = offset(3);
                        &prefix[layer].0[from..from + 2]
                    } else {
                        &expected_tail[pos..pos + 2]
                    };
                    assert_eq!(&keys[pos..pos + 2], expected);
                }
            }
        }
    }
}

#[test]
fn rejects_bad_batches_as_a_unit_then_accepts_valid_retry() {
    let (pool, shape) = fixture(KvLayout::LayersHeadsTokensDim);
    let mut branch = pool.fork(BranchConfig::new("validation")).unwrap();
    let mut control = pool.fork(BranchConfig::new("control")).unwrap();
    for branch in [&mut branch, &mut control] {
        branch.append_checked(&[1], blocks(&shape, &[3])).unwrap();
    }
    let before = decoded(&branch);
    let good = blocks(&shape, &[4]);
    let mut invalid = vec![(vec![], good.clone()), (vec![2, 3], good.clone())];
    let mut add_invalid = |mutate: fn(&mut Vec<ExactKvBlock>)| {
        let mut batch = good.clone();
        mutate(&mut batch);
        invalid.push((vec![2], batch));
    };
    add_invalid(|batch| {
        batch.pop();
    });
    add_invalid(|batch| batch[3] = batch[2].clone());
    add_invalid(|batch| batch[3].layer.0 += 1);
    add_invalid(|batch| batch[3].shape.layout = KvLayout::LayersTokensHeadsDim);
    add_invalid(|batch| batch[3].shape.seq_len += 1);
    add_invalid(|batch| batch[3].shape.layers += 1);
    add_invalid(|batch| batch[3].shape.head_dim += 1);
    add_invalid(|batch| batch[3].shape.key_heads += 1);
    add_invalid(|batch| batch[3].shape.value_heads += 1);
    add_invalid(|batch| batch[3].shape.dtype = DType::F16);
    add_invalid(|batch| {
        batch[3].data.pop();
    });
    add_invalid(|batch| batch[3].data.push(0.0));
    add_invalid(|batch| batch[3].data[0] = f32::NAN);
    add_invalid(|batch| batch[3].data[0] = f32::INFINITY);
    for (tokens, batch) in invalid {
        assert!(branch.append_checked(&tokens, batch).is_err());
        assert_eq!(branch.tail_len(), 1);
        assert_eq!(branch.current_seq_len(), 4);
        assert_eq!(decoded(&branch), before);
    }
    branch.append_checked(&[], Vec::new()).unwrap();
    assert_eq!(decoded(&branch), before);
    branch.append_checked(&[2], good.clone()).unwrap();
    control.append_checked(&[2], good).unwrap();
    assert_eq!(decoded(&branch), decoded(&control));
    assert_eq!(branch.tail_len(), 2);
    assert_eq!(branch.current_seq_len(), 5);
}

#[test]
fn checks_new_batches_without_relabeling_legacy_role_only_tails() {
    let (pool, shape) = fixture(KvLayout::LayersHeadsTokensDim);
    let mut branch = pool.fork(BranchConfig::new("mixed-legacy")).unwrap();
    let mut legacy_key = blocks(&shape, &[3]).remove(0);
    legacy_key.shape = shape.clone();
    branch.append_blocks(vec![legacy_key]).unwrap();
    branch.append_checked(&[42], blocks(&shape, &[4])).unwrap();

    let (keys, values) = branch.decode_combined_layer(LayerId(0)).unwrap();
    assert_eq!(keys.len(), 5 * 2 * 2); // Prefix + legacy key row + checked row.
    assert_eq!(values.len(), 4 * 3 * 2); // No legacy value row was inferred.
    assert_eq!(branch.tail_len(), 1);
    assert_eq!(branch.current_seq_len(), 4);
}
