//! Exercise the actual beta writers with a shared, identified code.
fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut profile = candidate::FibQuantProfileV1::paper_default(8, 2, 8, 7)?;
    profile.training_samples = 128;
    profile.lloyd_restarts = 1;
    profile.lloyd_iterations = 2;
    let q = candidate::FibQuantizer::new(profile)?;
    let code = q.encode(&[1., 2., 3., 4., 5., 6., 7., 8.])?;
    let digest = candidate::codec::encoded_digest(&code)?;
    let old: beta::FibCodeV1 = serde_json::from_value(serde_json::to_value(&code)?)?;
    for wire in [
        old.to_compact_bytes(),
        old.to_compact_v2_bytes(beta::codec::CompactFeatureFlags::NONE),
    ] {
        assert_eq!(q.decode_compact(&wire, &digest)?, q.decode(&code)?);
    }
    Ok(())
}
