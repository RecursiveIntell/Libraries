# Changelog

## 0.2.0

### Breaking

- The 0.1.1 root API moved to `boundary_compiler::registry_v1`. That module still exposes the previous canonicalizer, `DigestMetadata`, domain constants, `BoundaryAdmission`, `BoundaryEnforcementReceipt`, and `EnforcedRule` so existing receipt bytes can be verified.
- Root `ContentDigest` is now a blake3 tuple newtype. `DigestMetadata` and the `CANONICAL_*` / `DIGEST_ALGORITHM` constants are no longer re-exported from the crate root.
- Root `BoundaryProfile` is the v2 profile (`Dialect`, `CanonicalizationProfile`, `UnknownFieldPolicy`, resource ceilings). It is not the 0.1.1 admission profile.

### Added

- `canonical_v2`: `canonicalize_v2`, `canonicalize_json_v2`, `VersionedDigestV2`, and `CanonicalV2Error`.
- RFC 8785 fixture coverage for arrays, strings, unicode, and nested values.
- Crate metadata now points at the public Libraries repository.

## 0.1.1

- Published registry release of the original JCS canonicalizer, content digest, and boundary admission profile.

## 0.1.0

- Initial RFC 8785 canonicalizer with duplicate-key rejection.
