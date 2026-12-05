use turbo_quant::{
    PolarQuantizer, QjlQuantizer, RotationKind, TurboMode, TurboQuantizer, TURBO_CODE_WIRE_MAGIC,
    TURBO_CODE_WIRE_V2_MAGIC,
};

fn basis(dim: usize, i: usize) -> Vec<f32> {
    let mut v = vec![0.0; dim];
    v[i] = 1.0;
    v
}

#[test]
fn zero_defect_is_reproduced_in_legacy_and_absent_in_v2() {
    let q = TurboQuantizer::new(128, 4, 128, 42).unwrap();
    let zero = vec![0.0; 128];
    let query = basis(128, 0);
    let legacy = q.encode_to_bytes(&zero).unwrap();
    let old_score = q.score_inner_product_from_bytes(&legacy, &query).unwrap();
    assert!(old_score.abs() > 0.001, "legacy control was {old_score}");
    let code = q.encode_v2(&zero).unwrap();
    assert_eq!(code.residual_norm(), 0.0);
    assert_eq!(q.inner_product_estimate_v2(&code, &query).unwrap(), 0.0);
    let prepared = q.prepare_query_v2(&query).unwrap();
    assert_eq!(
        q.inner_product_estimate_prepared_v2(&code, &prepared)
            .unwrap(),
        0.0
    );
    let v2 = q.encode_to_bytes_v2(&zero).unwrap();
    assert_eq!(
        q.score_inner_product_from_bytes_v2(&v2, &query).unwrap(),
        0.0
    );
    assert_eq!(q.l2_distance_estimate_v2(&code, &query).unwrap(), 1.0);
}

#[test]
fn nonzero_residual_scales_and_prepared_and_wire_scores_match() {
    for rotation in [RotationKind::FastHadamard, RotationKind::StoredQr] {
        let q = TurboQuantizer::new_with_mode_and_rotation(
            32,
            4,
            32,
            71,
            TurboMode::PolarWithQjl,
            rotation,
        )
        .unwrap();
        let v: Vec<_> = (0..32)
            .map(|i| ((i * 11 % 43) as f32 - 21.0) / 20.0)
            .collect();
        let v10: Vec<_> = v.iter().map(|x| x * 10.0).collect();
        let query = basis(32, 8);
        let c = q.encode_v2(&v).unwrap();
        let c10 = q.encode_v2(&v10).unwrap();
        let recon = q.decode_approximate_v2(&c).unwrap();
        let expected = v
            .iter()
            .zip(recon)
            .map(|(a, b)| f64::from(a - b).powi(2))
            .sum::<f64>()
            .sqrt() as f32;
        assert!(expected > 0.0);
        assert_eq!(c.residual_norm(), expected);
        assert!((c10.residual_norm() - 10.0 * expected).abs() < 1e-4);
        let prepared = q.prepare_query_v2(&query).unwrap();
        let score = q.inner_product_estimate_v2(&c, &query).unwrap();
        let score10 = q
            .inner_product_estimate_prepared_v2(&c10, &prepared)
            .unwrap();
        assert!((score10 - 10.0 * score).abs() < 1e-4, "{score10} / {score}");
        assert_eq!(
            score,
            q.inner_product_estimate_prepared_v2(&c, &prepared).unwrap()
        );
        let bytes = q.encode_to_bytes_v2(&v).unwrap();
        assert_eq!(q.decode_code_from_bytes_v2(&bytes).unwrap(), c);
        assert_eq!(
            q.score_inner_product_from_bytes_v2(&bytes, &query).unwrap(),
            score
        );
    }
}

#[test]
fn wire_versions_are_distinct_and_malformed_norms_fail_closed() {
    let q = TurboQuantizer::new(16, 4, 32, 42).unwrap();
    let input = basis(16, 0);
    let legacy = q.encode_to_bytes(&input).unwrap();
    let v2 = q.encode_to_bytes_v2(&input).unwrap();
    assert_eq!(&legacy[..4], TURBO_CODE_WIRE_MAGIC);
    assert_eq!(&v2[..4], TURBO_CODE_WIRE_V2_MAGIC);
    assert_eq!(v2.len(), legacy.len() + 4);
    assert!(q.decode_code_from_bytes_v2(&legacy).is_err());
    assert!(q.decode_code_from_bytes(&v2).is_err());
    let mut relabeled = legacy;
    relabeled[..4].copy_from_slice(TURBO_CODE_WIRE_V2_MAGIC);
    relabeled[4..6].copy_from_slice(&2u16.to_le_bytes());
    assert!(q.decode_code_from_bytes_v2(&relabeled).is_err());
    let tail = v2.len() - 4;
    assert!(q.decode_code_from_bytes_v2(&v2[..tail + 3]).is_err());
    for norm in [-0.0f32, -1.0, f32::INFINITY, f32::NAN] {
        let mut bytes = v2.clone();
        bytes[tail..].copy_from_slice(&norm.to_le_bytes());
        assert!(q.decode_code_from_bytes_v2(&bytes).is_err());
    }
}

#[test]
fn v2_code_wire_and_prepared_query_refuse_other_profile() {
    let q = TurboQuantizer::new(16, 4, 32, 42).unwrap();
    let q2 = TurboQuantizer::new(16, 4, 32, 43).unwrap();
    let query = basis(16, 0);
    let code = q.encode_v2(&query).unwrap();
    assert_ne!(q.profile_v2().profile_digest, q.profile().profile_digest);
    assert_ne!(
        q.profile_v2().profile_digest,
        q2.profile_v2().profile_digest
    );
    assert!(q2
        .decode_code_from_bytes_v2(&q.encode_to_bytes_v2(&query).unwrap())
        .is_err());
    assert!(q2.inner_product_estimate_v2(&code, &query).is_err());
    let other_prepared = q2.prepare_query_v2(&query).unwrap();
    assert!(q
        .inner_product_estimate_prepared_v2(&code, &other_prepared)
        .is_err());
}

#[test]
fn polar_only_normalizes_unused_projections_and_forbids_nonzero_norm() {
    let q = TurboQuantizer::new_with_mode(16, 4, 32, 42, TurboMode::PolarOnly).unwrap();
    let q0 = TurboQuantizer::new_with_mode(16, 4, 0, 42, TurboMode::PolarOnly).unwrap();
    let query = basis(16, 0);
    let mut bytes = q.encode_to_bytes_v2(&query).unwrap();
    assert_eq!(bytes, q0.encode_to_bytes_v2(&query).unwrap());
    assert_eq!(
        q0.decode_code_from_bytes_v2(&bytes)
            .unwrap()
            .residual_norm(),
        0.0
    );
    let tail = bytes.len() - 4;
    bytes[tail..].copy_from_slice(&1.0f32.to_le_bytes());
    assert!(q.decode_code_from_bytes_v2(&bytes).is_err());
}

#[test]
fn legacy_wire_matches_pre_fix_golden() {
    let q = TurboQuantizer::new(16, 4, 32, 42).unwrap();
    let input: Vec<_> = (0..16).map(|i| (i as f32 - 8.0) / 8.0).collect();
    let bytes = q.encode_to_bytes(&input).unwrap();
    let hex = bytes.iter().map(|b| format!("{b:02x}")).collect::<String>();
    // Produced by the unmodified 947e0799 crate, not by the v2 writer.
    assert_eq!(
        hex,
        concat!(
            "545157310100010001001000000003000000200000002a000000000000000800000020000000270000000000",
            "0000c262ca3e5ac1663f11ca973f0000803e11ca973f5ac1663f2b2b233fbd1b0f3fc6751012f7ba21",
        )
    );
}

#[test]
fn standalone_stages_agree_on_sparse_near_ties() {
    let seed = 42u64;
    let polar = PolarQuantizer::new_with_rotation(16, 3, seed, RotationKind::FastHadamard).unwrap();
    let qjl = QjlQuantizer::new(16, 32, seed.wrapping_add(0xCAFE_BABE_0000_0001)).unwrap();
    let turbo = TurboQuantizer::new(16, 4, 32, seed).unwrap();
    let mut query = basis(16, 0);
    query[7] = -0.23;
    let prepared = turbo.prepare_query_v2(&query).unwrap();
    let mut scores = Vec::new();
    for offset in [0.0, 0.00003] {
        let mut input = basis(16, 0);
        input[7] = 0.422 + offset;
        let polar_code = polar.encode(&input).unwrap();
        let recon = polar.decode(&polar_code).unwrap();
        let residual: Vec<_> = input.iter().zip(&recon).map(|(a, b)| a - b).collect();
        let (sketch, provenance) = qjl.sketch_with_provenance(&residual, None).unwrap();
        let expected = polar.inner_product_estimate(&polar_code, &query).unwrap()
            + qjl
                .inner_product_estimate_with_provenance(&sketch, &provenance, &query)
                .unwrap();

        let code = turbo.encode_v2(&input).unwrap();
        let score = turbo
            .inner_product_estimate_prepared_v2(&code, &prepared)
            .unwrap();
        assert!((score - expected).abs() < 1e-6, "{score} vs {expected}");
        scores.push(score);
    }
    // These are near ties under the estimator, not evidence of exact recall.
    assert!((scores[0] - scores[1]).abs() < 0.001);
}
