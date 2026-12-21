# quant-codec-core

Shared low-level codec, profile, shape, and digest contracts for RecursiveIntell compression experiments.

## Status

Experimental prerelease `0.2.0-alpha.1`. APIs and wire contracts may change before a stable release.

## Contents

- Codec traits and capability descriptors: `CodecProfile`, `CodecCapabilities`, `KvCacheCodec`, `VectorCodec`, `ScoreSemantics`
- KV cache shapes and requests: `KvCacheShapeV2`, `KvLayout`, `KvSliceRequest`, `DType`
- Identity types: `CodecId`, `CodecProfileDigest`, `ArtifactDigest`, `ModelFingerprint`, `TokenizerFingerprint`
- Evaluation and error types: `EvalReport`, `QuantCodecError`

This crate defines contracts; concrete codec implementations live in sibling crates such as `poly-kv`, `fib-quant`, and `turbo-quant`.

## Install

```toml
[dependencies]
quant-codec-core = "=0.2.0-alpha.1"
```

## License

MIT OR Apache-2.0. See `LICENSE-MIT` and `LICENSE-APACHE`.
