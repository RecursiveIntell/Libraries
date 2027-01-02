# Changelog

## [Unreleased]

### Security

- A quantizer that is loaded from its stored form goes through the checks of its constructor. Until
  now a stored `FastHadamardRotation` or `QjlQuantizer` with sizes that do not fit each other, also
  inside a `TurboQuantizer`, `TurboSidecarIndex` or `KvCacheCompressor`, made the C kernels read or
  write outside their buffers. Such a file is now an error. The stored form has not changed, and
  files written by earlier versions load as before.
- The signs and the QJL projection matrix are built again from the stored seed. The dense QR rotation
  keeps its stored matrix, after a check of its shape.
- Lengths are checked again right before every C call that takes a pointer.

## 0.2.4

- Reconciles main with the published 0.2.3 C-kernel acceleration: FWHT, polar
  encode/decode, and QJL sketch/project/ip-estimate now call the reviewed
  `c-kernels/*.c` implementations; original Rust bodies stay in `src/archive/`.
- Keeps the M-17 guard: a non-finite polar squared distance is refused with
  `MalformedCode` instead of returning `Ok(inf)`.
- Keeps `build.rs` target-SIMD flag detection (avx2/fma when present).

## 0.2.3

- Added C kernels for FWHT (2.75x speedup), polar encode/decode, and QJL
  sketch/project/IP estimate, compiled at build time via the `cc` crate.
- Bitpack C kernel reverted to Rust (FFI overhead).
- Original Rust implementations preserved in `src/archive/`.

## 0.2.0

- Preserved the `0.1.0` public struct literal shapes for legacy code.
- Added packed sidecar payload types without replacing legacy logical structs.
- Added deterministic wire encoding and strict decode validation for TurboCode.
- Added codec profiles, compression receipts, benchmark receipts, and sidecar
  search receipts.
- Added explicit QJL source-norm provenance APIs and removed hidden process-global
  norm dependence from legacy QJL scoring.
- Added KV shadow-mode runtime configuration and exact-shadow comparison helpers.
- Added semantic-memory reference harness support for local retrieval drift
  validation with exact rerank.
- Reworked public docs around experimental sidecar semantics and caller-owned
  exact-vector authority.
