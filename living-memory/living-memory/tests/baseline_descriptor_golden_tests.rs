//! P7 S4: Python toolchain provenance is a separate versioned record.
//!
//! - Golden pins prove the Rust-shaped `BaselineDescriptor` serializes to exactly
//!   the bytes (and fingerprint) recorded before this change.
//! - `toolchain_identity_violations` keeps the old rule when no side carries a
//!   record, and uses only the record when any side does.
use forge_engine::{
    toolchain_identity_violations, BaselineDescriptor, BaselineSourceKind, ToolchainEcosystemV1,
    ToolchainProvenanceV1, TOOLCHAIN_PROVENANCE_SCHEMA_V1,
};

// Captured on the unchanged tree (origin/main 6d2151d) before this change.
const GOLDEN_JSON: &str = r#"{"source_kind":"git_commit","commit_sha":"abc123","dirty":false,"untracked_count":0,"lockfile_hash":"hash123","rustc_version":"rustc 1.78.0","cargo_version":"cargo 1.78.0","target_triple":"x86_64-unknown-linux-gnu","env_fingerprint":"envhash","submodule_state":[["vendor/x","deadbeef"]]}"#;
const GOLDEN_FP: &str = "9e71e2f0a423243a057ea22fe0deed3966076c5b3d78a3f420b9c0821d1087e3";

fn fixed_descriptor() -> BaselineDescriptor {
    BaselineDescriptor {
        source_kind: BaselineSourceKind::GitCommit,
        commit_sha: Some("abc123".into()),
        dirty: false,
        untracked_count: 0,
        lockfile_hash: Some("hash123".into()),
        rustc_version: "rustc 1.78.0".into(),
        cargo_version: "cargo 1.78.0".into(),
        target_triple: "x86_64-unknown-linux-gnu".into(),
        env_fingerprint: "envhash".into(),
        submodule_state: vec![("vendor/x".into(), "deadbeef".into())],
    }
}

fn no_rust_descriptor() -> BaselineDescriptor {
    BaselineDescriptor {
        rustc_version: "unknown".into(),
        cargo_version: "unknown".into(),
        target_triple: "unknown".into(),
        lockfile_hash: None,
        ..fixed_descriptor()
    }
}

fn python_record() -> ToolchainProvenanceV1 {
    ToolchainProvenanceV1 {
        schema: TOOLCHAIN_PROVENANCE_SCHEMA_V1.into(),
        ecosystem: ToolchainEcosystemV1::Python,
        interpreter_version: "Python 3.14.8".into(),
        checker_version: "ruff 0.15.0".into(),
        manifest_name: "pyproject.toml".into(),
        manifest_blake3: Some("aa".repeat(32)),
    }
}

#[test]
fn rust_descriptor_bytes_and_fingerprint_are_unchanged() {
    let desc = fixed_descriptor();
    assert_eq!(serde_json::to_string(&desc).unwrap(), GOLDEN_JSON);
    assert_eq!(desc.fingerprint(), GOLDEN_FP);
}

#[test]
fn previously_written_descriptor_still_decodes_to_the_same_fingerprint() {
    let decoded: BaselineDescriptor = serde_json::from_str(GOLDEN_JSON).unwrap();
    assert_eq!(decoded.fingerprint(), GOLDEN_FP);
}

#[test]
fn rust_only_runs_keep_the_old_rule() {
    assert!(toolchain_identity_violations(&fixed_descriptor(), &[None, None]).is_empty());
    assert_eq!(
        toolchain_identity_violations(&no_rust_descriptor(), &[None, None]),
        vec!["toolchain provenance unavailable".to_string()]
    );
    let mut empty = fixed_descriptor();
    empty.cargo_version.clear();
    assert_eq!(
        toolchain_identity_violations(&empty, &[None, None]),
        vec!["toolchain provenance unavailable".to_string()]
    );
}

#[test]
fn python_pair_is_comparable_without_any_rust_toolchain() {
    let record = python_record();
    assert!(toolchain_identity_violations(
        &no_rust_descriptor(),
        &[Some(record.clone()), Some(record)]
    )
    .is_empty());
}

#[test]
fn python_record_missing_on_one_side_is_a_violation() {
    let v = toolchain_identity_violations(&fixed_descriptor(), &[Some(python_record()), None]);
    assert!(
        v.iter()
            .any(|x| x == "toolchain provenance missing on a side"),
        "{v:?}"
    );
}

#[test]
fn python_record_drift_between_sides_is_a_violation() {
    let mut other = python_record();
    other.checker_version = "ruff 0.15.1".into();
    let v =
        toolchain_identity_violations(&fixed_descriptor(), &[Some(python_record()), Some(other)]);
    assert!(v.iter().any(|x| x == "toolchain provenance drift"), "{v:?}");
}

#[test]
fn python_manifest_drift_between_sides_is_a_violation() {
    let mut other = python_record();
    other.manifest_blake3 = Some("bb".repeat(32));
    let v =
        toolchain_identity_violations(&fixed_descriptor(), &[Some(python_record()), Some(other)]);
    assert!(v.iter().any(|x| x == "toolchain provenance drift"), "{v:?}");
}

#[test]
fn unknown_or_foreign_python_records_are_violations() {
    for (label, mutate) in [
        (
            "unknown interpreter",
            (|r: &mut ToolchainProvenanceV1| r.interpreter_version = "unknown".into())
                as fn(&mut ToolchainProvenanceV1),
        ),
        ("empty checker", |r: &mut ToolchainProvenanceV1| {
            r.checker_version = " ".into()
        }),
        ("foreign schema", |r: &mut ToolchainProvenanceV1| {
            r.schema = "forge-engine.toolchain-provenance/v0".into()
        }),
        ("no manifest name", |r: &mut ToolchainProvenanceV1| {
            r.manifest_name.clear()
        }),
    ] {
        let mut record = python_record();
        mutate(&mut record);
        assert!(record.defect().is_some(), "{label}");
        let v = toolchain_identity_violations(
            &fixed_descriptor(),
            &[Some(record.clone()), Some(record)],
        );
        assert!(
            v.iter()
                .any(|x| x.starts_with("toolchain provenance invalid:")),
            "{label}: {v:?}"
        );
    }
}

#[test]
fn python_record_rejects_unknown_fields_and_round_trips() {
    let record = python_record();
    let json = serde_json::to_string(&record).unwrap();
    let back: ToolchainProvenanceV1 = serde_json::from_str(&json).unwrap();
    assert_eq!(back, record);
    assert_eq!(back.fingerprint(), record.fingerprint());
    let mut value: serde_json::Value = serde_json::from_str(&json).unwrap();
    value["smuggled"] = serde_json::json!(true);
    assert!(serde_json::from_value::<ToolchainProvenanceV1>(value).is_err());
}

#[test]
fn python_constructor_reads_the_manifest_digest() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("pyproject.toml"), b"[project]\nname='x'\n").unwrap();
    let record = ToolchainProvenanceV1::python("Python 3.14.8", "ruff 0.15.0", dir.path());
    assert_eq!(record.schema, TOOLCHAIN_PROVENANCE_SCHEMA_V1);
    assert_eq!(record.ecosystem, ToolchainEcosystemV1::Python);
    assert_eq!(
        record.manifest_blake3.as_deref(),
        Some(blake3::hash(b"[project]\nname='x'\n").to_hex().as_str())
    );
    assert!(record.defect().is_none());
    let missing =
        ToolchainProvenanceV1::python("Python 3.14.8", "ruff 0.15.0", &dir.path().join("nope"));
    assert!(missing.manifest_blake3.is_none());
}
