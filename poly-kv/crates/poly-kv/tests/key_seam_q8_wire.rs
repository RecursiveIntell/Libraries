mod common;

use common::{build_pool, shape_mha};
use poly_kv::{encode_pool_bundle, ArtifactDigest, KvPoolStore};
use std::fs;

#[test]
fn q8_fixture_retains_legacy_policy_manifest_bundle_receipt_and_disk_block_bytes() {
    let pool = build_pool(shape_mha());
    let manifest = pool.manifest();
    let bundle = encode_pool_bundle(&pool).unwrap();
    let dir = std::env::temp_dir().join(format!("poly-kv-q8-wire-fixture-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    let store = KvPoolStore::open(&dir).unwrap();
    let persisted = store.persist(&pool).unwrap();
    let fingerprint = |bytes: &[u8]| ArtifactDigest::from_canonical_bytes(bytes).to_string();
    let mut fingerprints = vec![
        manifest.policy.profile_digest.to_string(),
        manifest.manifest_digest.to_string(),
        fingerprint(&bundle),
        fingerprint(&serde_json::to_vec(pool.build_receipt()).unwrap()),
    ];
    fingerprints.extend(
        persisted
            .blocks
            .iter()
            .map(|path| fingerprint(&fs::read(path).unwrap())),
    );
    fs::remove_dir_all(dir).unwrap();
    // Captured against unmodified fe7f9d1 with the same deterministic raw-value fixture.
    assert_eq!(
        fingerprints,
        [
            "990b0182de7d728c793bd666379a7e53b580bdbde3d1ab56a4cfdf0c17caa314",
            "4e693c345664aba2519bb096eb2fe5c6f96a3ec0997506d0220745da0c69c78a",
            "9d3d6994f1d3c935e9b16b418823ffe8c64261785ce46696d84843cd69375e3e",
            "27f7a85f114de3e9544698376c11278a484706c44234d43ae58e46598653bad8",
            "663e7b1266b58ed371ade6d324212b794f5ec1f5c7f203d9aed9b456c85b896f",
            "3d36d2b6fe3b1abbeaa6a9b6ea329660b4b6d4e9e8dadce4959d706f81cb835e",
            "0c06925ec4c433e6ec8721f3ecfe8ed2dc2751d1cd066bbeb59ffd754f1fac56",
            "f726bc3e8fa77162b39eae1cd241090be298054abdf2bdbd158d503aaa35e4b9",
        ]
    );
}
