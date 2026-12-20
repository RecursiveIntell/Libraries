use fib_quant::{FibQuantError, FibQuantProfileV1, FibQuantizer};

fn quantizer() -> FibQuantizer {
    let mut profile = FibQuantProfileV1::paper_default(8, 2, 8, 61).unwrap();
    profile.training_samples = 128;
    profile.lloyd_restarts = 1;
    profile.lloyd_iterations = 2;
    FibQuantizer::new(profile).unwrap()
}

#[test]
fn profile_and_codebook_digest_corruption_rejects() {
    let quantizer = quantizer();
    let input = vec![0.25; 8];
    let mut code = quantizer.encode(&input).unwrap();
    code.profile_digest = "blake3:bad".into();
    assert!(matches!(
        quantizer.decode(&code),
        Err(FibQuantError::ProfileDigestMismatch { .. })
    ));

    let mut code = quantizer.encode(&input).unwrap();
    code.codebook_digest = "blake3:bad".into();
    assert!(matches!(
        quantizer.decode(&code),
        Err(FibQuantError::CodebookDigestMismatch { .. })
    ));

    let mut code = quantizer.encode(&input).unwrap();
    code.rotation_digest = "blake3:bad".into();
    assert!(matches!(
        quantizer.decode(&code),
        Err(FibQuantError::RotationDigestMismatch { .. })
    ));
}

#[test]
fn corrupt_payload_and_non_finite_input_reject() {
    let quantizer = quantizer();
    assert!(matches!(
        quantizer.encode(&[f32::NAN; 8]),
        Err(FibQuantError::NonFiniteInput(0))
    ));
    assert!(matches!(
        quantizer.encode(&[0.0; 8]),
        Err(FibQuantError::ZeroNorm)
    ));
    let input = vec![0.25; 8];
    let mut code = quantizer.encode(&input).unwrap();
    code.indices.push(0);
    assert!(matches!(
        quantizer.decode(&code),
        Err(FibQuantError::CorruptPayload(_))
    ));
}

#[test]
fn invalid_code_schema_rejects() {
    let quantizer = quantizer();
    let input = vec![0.25; 8];
    let mut code = quantizer.encode(&input).unwrap();
    code.schema_version = "fib_code_v0".into();

    assert!(matches!(
        quantizer.decode(&code),
        Err(FibQuantError::CorruptPayload(_))
    ));
}

#[test]
fn restored_quantizer_rejects_internally_consistent_wrong_rotation_identity() {
    let quantizer = quantizer();
    let mut codebook = quantizer.codebook().clone();
    codebook.rotation_digest = fib_quant::StoredRotation::new(8, 62)
        .unwrap()
        .digest()
        .unwrap();
    // A coherently recomputed codebook digest must not vouch for the wrong matrix.
    codebook.codebook_digest = codebook.compute_digest().unwrap();
    assert!(matches!(
        FibQuantizer::from_codebook(codebook),
        Err(FibQuantError::RotationDigestMismatch { expected, actual })
            if expected == quantizer.rotation().digest().unwrap() && actual != expected
    ));
}

#[test]
fn restored_quantizer_keeps_wire_identity_and_rejects_another_valid_rotation() {
    let original = quantizer();
    let restored = FibQuantizer::from_codebook(
        bincode::deserialize(&bincode::serialize(original.codebook()).unwrap()).unwrap(),
    )
    .unwrap();
    let input = [0.25, 0.6, -0.1, 0.19, -0.3, 0.87, -0.2, 0.95];
    let mut code = restored.encode(&input).unwrap();
    let original_code = original.encode(&input).unwrap();
    assert_eq!(
        bincode::serialize(&code).unwrap(),
        bincode::serialize(&original_code).unwrap()
    );
    assert_eq!(code.rotation_digest, restored.rotation().digest().unwrap());
    assert_eq!(
        restored.decode(&code).unwrap(),
        original.decode(&original_code).unwrap()
    );

    let wrong = fib_quant::StoredRotation::new(8, 62)
        .unwrap()
        .digest()
        .unwrap();
    code.rotation_digest.clone_from(&wrong);
    assert!(matches!(
        restored.decode(&code),
        Err(FibQuantError::RotationDigestMismatch { expected, actual })
            if expected == original_code.rotation_digest && actual == wrong
    ));
}
