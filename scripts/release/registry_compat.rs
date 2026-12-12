use new::registry_v1 as compat;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    for input in [
        r#"{"z":1.0,"a":0.0000005}"#,
        r#"{"\uE000":1,"😀":2}"#,
        r#"[null,true,"\u0000",-0.0,1e28]"#,
    ] {
        let a = old::BoundaryProfile::rfc8785().parse(input)?;
        let b = compat::BoundaryProfile::rfc8785().parse(input)?;
        assert_eq!(a.canonical_bytes, b.canonical_bytes);
        assert_eq!(
            serde_json::to_value(a.receipt)?,
            serde_json::to_value(b.receipt)?
        );
        assert_eq!(
            old::ContentDigest::compute(&a.value)?.hex(),
            compat::ContentDigest::compute(&b.value)?.hex()
        );
    }
    let duplicate = r#"{"k":1,"\u006b":2}"#;
    assert!(old::BoundaryProfile::rfc8785().parse(duplicate).is_err());
    assert!(compat::BoundaryProfile::rfc8785().parse(duplicate).is_err());
    let writer = turbo::TurboQuantizer::new(64, 8, 32, 42)?;
    let code = writer.encode(&[0.1; 64])?;
    let bytes = turbo::TurboCodeWireV1::encode(&code, &writer)?;
    let h = local::TurboCodeWireV1::parse_header(&bytes)?;
    let reader = local::TurboQuantizer::new(h.dim, 8, h.qjl_projections, h.seed)?;
    let decoded = local::TurboCodeWireV1::decode(&bytes, &reader)?;
    assert_eq!(local::TurboCodeWireV1::encode(&decoded, &reader)?, bytes);
    println!("Verified 0.1.1 canonical bytes, receipts and digests and 0.2.3 wire round trip");
    Ok(())
}
