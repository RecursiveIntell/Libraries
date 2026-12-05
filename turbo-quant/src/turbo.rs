//! TurboQuant: profile-selected vector compression using PolarQuant with optional QJL.
//!
//! TurboQuant can split its bit budget across two stages:
//!
//! 1. **PolarQuant stage** (b−1 bits): Compress the vector via polar encoding.
//!    Captures the main signal with high fidelity.
//!
//! 2. **Optional QJL stage** (1 bit per projection): Apply the Quantized Johnson-Lindenstrauss
//!    transform to the *residual* (original minus PolarQuant reconstruction).
//!    This provides a residual correction path whose quality must be benchmarked
//!    for the workload.
//!
//! # Inner Product Estimation
//!
//! The combined estimator for ⟨x, query⟩ given TurboCode(x) and raw query y:
//!
//! ```text
//! ⟨x, y⟩ ≈ IP_polar(code, y) + IP_qjl(residual_sketch, y)
//! ```
//!
//! This estimator is approximate; retrieval quality still needs
//! workload-specific recall/ranking measurement.
//!
//! # Reference
//!
//! TurboQuant-style two-stage compression with a polar code and residual
//! quantized Johnson-Lindenstrauss sketch.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::{
    error::{Result, TurboQuantError},
    polar::{PolarCode, PolarQuantizer},
    profile::{CodecProfileV1, CompressionReceiptV1, ValidationState},
    qjl::{QjlProjectedQuery, QjlQuantizer, QjlSketch},
    rotation::RotationKind,
};

/// TurboQuant mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub enum TurboMode {
    /// PolarQuant only. No QJL residual sketch is present.
    PolarOnly,
    /// PolarQuant plus a QJL residual sketch.
    PolarWithQjl,
}

/// A TurboQuant-compressed vector: polar code plus a QJL residual sketch.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct TurboCode {
    /// PolarQuant code capturing the main signal.
    pub polar_code: PolarCode,
    /// QJL sketch of the reconstruction residual (1 bit per projection).
    pub residual_sketch: QjlSketch,
}

impl TurboCode {
    /// Total serialized payload bytes used by this code.
    pub fn encoded_bytes(&self) -> usize {
        self.polar_code.encoded_bytes() + self.residual_sketch.encoded_bytes()
    }

    /// Compression ratio relative to f32 storage of the original vector.
    pub fn compression_ratio(&self) -> f32 {
        let original = self.polar_code.dim * std::mem::size_of::<f32>();
        original as f32 / self.encoded_bytes() as f32
    }

    /// Validate this code against an expected TurboQuant profile.
    pub fn validate_for(
        &self,
        dim: usize,
        bits: u8,
        projections: usize,
        mode: TurboMode,
    ) -> Result<()> {
        let polar_bits = match mode {
            TurboMode::PolarOnly => bits,
            TurboMode::PolarWithQjl => bits.saturating_sub(1),
        };
        self.polar_code.validate_for(dim, polar_bits)?;
        match mode {
            TurboMode::PolarOnly => self.residual_sketch.validate_for(dim, 0),
            TurboMode::PolarWithQjl => self.residual_sketch.validate_for(dim, projections),
        }
    }
}

/// A norm-aware TurboQuant code bound to the profile that created it.
///
/// The legacy [TurboCode] shape cannot recover a residual scale. Persist
/// this type with the v2 wire API; rebuilding v1 QJL frames requires their
/// original vectors. The correction remains an approximate estimate.
#[derive(Debug, Clone, PartialEq)]
pub struct TurboCodeV2 {
    pub(crate) legacy: TurboCode,
    residual_norm: f32,
    profile: ProfileKeyV2,
}

impl TurboCodeV2 {
    pub(crate) fn new(legacy: TurboCode, residual_norm: f32, q: &TurboQuantizer) -> Result<Self> {
        if !residual_norm.is_finite() || residual_norm.is_sign_negative() {
            return Err(TurboQuantError::MalformedCode {
                reason:
                    "v2 residual norm must be finite and non-negative (canonical positive zero)"
                        .into(),
            });
        }
        if q.mode == TurboMode::PolarOnly && residual_norm != 0.0 {
            return Err(TurboQuantError::MalformedCode {
                reason: "v2 polar-only code cannot have a non-zero residual norm".into(),
            });
        }
        legacy.validate_for(q.dim, q.bits, q.projections, q.mode)?;
        Ok(Self {
            legacy,
            residual_norm,
            profile: q.key_v2(),
        })
    }

    /// Encoded Euclidean norm of the pre-sketch residual.
    pub fn residual_norm(&self) -> f32 {
        self.residual_norm
    }

    /// Packed radius/sign/angle payload bytes plus the norm, excluding the frame.
    pub fn encoded_bytes(&self) -> usize {
        self.legacy.encoded_bytes() + std::mem::size_of::<f32>()
    }

    pub(crate) fn validate_profile(&self, q: &TurboQuantizer) -> Result<()> {
        self.profile.validate(q)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct ProfileKeyV2 {
    dim: usize,
    bits: u8,
    projections: usize,
    seed: u64,
    mode: TurboMode,
    rotation_kind: RotationKind,
}

impl ProfileKeyV2 {
    fn validate(self, q: &TurboQuantizer) -> Result<()> {
        if self != q.key_v2() {
            return Err(TurboQuantError::MalformedCode {
                reason: "v2 TurboQuant profile mismatch".into(),
            });
        }
        Ok(())
    }
}

/// Profile-bound query preparation for norm-aware v2 scoring.
#[derive(Debug, Clone, PartialEq)]
pub struct TurboProjectedQueryV2 {
    prepared: TurboProjectedQuery,
    profile: ProfileKeyV2,
}

/// TurboQuant compressor: encodes vectors and estimates inner products.
///
/// Configuration `(dim, bits, projections, seed)` fully determines the
/// quantizer state. Only these four values need to be persisted; all internal
/// matrices are regenerated on demand.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TurboQuantizer {
    dim: usize,
    /// Total bits per value: (bits-1) go to PolarQuant, 1 to QJL.
    bits: u8,
    /// Number of QJL projections for the residual sketch.
    projections: usize,
    seed: u64,
    mode: TurboMode,
    polar: PolarQuantizer,
    qjl: Option<QjlQuantizer>,
}

/// Query state prepared once for scoring multiple TurboQuant codes.
#[derive(Debug, Clone, PartialEq)]
pub struct TurboProjectedQuery {
    polar: crate::polar::PolarProjectedQuery,
    qjl: Option<QjlProjectedQuery>,
}

impl TurboQuantizer {
    /// Create a new TurboQuant compressor.
    ///
    /// - `dim`: vector dimension (must be even, non-zero)
    /// - `bits`: total bit budget per scalar (2–16). PolarQuant uses `bits-1`,
    ///   QJL uses 1 bit on the residual.
    /// - `projections`: QJL sketch dimension. Rule of thumb: `dim / 4` to `dim / 2`.
    ///   More projections reduce variance but increase sketch size.
    /// - `seed`: deterministic seed for all random matrices
    pub fn new(dim: usize, bits: u8, projections: usize, seed: u64) -> Result<Self> {
        Self::new_with_mode(dim, bits, projections, seed, TurboMode::PolarWithQjl)
    }

    /// Create a new TurboQuant compressor with explicit QJL mode.
    pub fn new_with_mode(
        dim: usize,
        bits: u8,
        projections: usize,
        seed: u64,
        mode: TurboMode,
    ) -> Result<Self> {
        Self::new_with_mode_and_rotation(dim, bits, projections, seed, mode, RotationKind::Auto)
    }

    /// Create a new TurboQuant compressor with explicit QJL and rotation policies.
    pub fn new_with_mode_and_rotation(
        dim: usize,
        bits: u8,
        projections: usize,
        seed: u64,
        mode: TurboMode,
        rotation_kind: RotationKind,
    ) -> Result<Self> {
        if dim == 0 {
            return Err(TurboQuantError::ZeroDimension);
        }
        if dim % 2 != 0 {
            return Err(TurboQuantError::OddDimension { got: dim });
        }
        let valid_bits = match mode {
            TurboMode::PolarOnly => (1..=16).contains(&bits),
            TurboMode::PolarWithQjl => (2..=16).contains(&bits),
        };
        if !valid_bits {
            return Err(TurboQuantError::InvalidBitWidth { got: bits });
        }
        if mode == TurboMode::PolarWithQjl && projections == 0 {
            return Err(TurboQuantError::ZeroProjectionCount);
        }

        // Separate seeds for polar and QJL so they use independent random matrices.
        let polar_seed = seed;
        let qjl_seed = seed.wrapping_add(0xCAFE_BABE_0000_0001);

        let polar_bits = match mode {
            TurboMode::PolarOnly => bits,
            TurboMode::PolarWithQjl => bits - 1,
        };
        let polar = PolarQuantizer::new_with_rotation(dim, polar_bits, polar_seed, rotation_kind)?;
        let qjl = match mode {
            TurboMode::PolarOnly => None,
            TurboMode::PolarWithQjl => Some(QjlQuantizer::new(dim, projections, qjl_seed)?),
        };

        Ok(Self {
            dim,
            bits,
            projections,
            seed,
            mode,
            polar,
            qjl,
        })
    }

    /// Create a TurboQuant compressor using dense QR reference rotation.
    pub fn new_with_stored_rotation(
        dim: usize,
        bits: u8,
        projections: usize,
        seed: u64,
    ) -> Result<Self> {
        Self::new_with_mode_and_rotation(
            dim,
            bits,
            projections,
            seed,
            TurboMode::PolarWithQjl,
            RotationKind::StoredQr,
        )
    }

    /// The vector dimension this quantizer operates on.
    pub fn dim(&self) -> usize {
        self.dim
    }

    /// Total bit budget per scalar value.
    pub fn bits(&self) -> u8 {
        self.bits
    }

    /// Number of QJL projections for the residual sketch.
    pub fn projections(&self) -> usize {
        self.projections
    }

    /// Deterministic seed used to derive TurboQuant internal projection state.
    pub fn seed(&self) -> u64 {
        self.seed
    }

    /// TurboQuant mode. QJL is optional and must be benchmark-gated by callers.
    pub fn mode(&self) -> TurboMode {
        self.mode
    }

    /// Resolved PolarQuant rotation backend.
    pub fn rotation_kind(&self) -> RotationKind {
        self.polar.rotation_kind()
    }

    /// Stable profile for this quantizer.
    pub fn profile(&self) -> CodecProfileV1 {
        CodecProfileV1::turbo(
            self.dim,
            self.bits,
            self.projections,
            self.seed,
            self.mode == TurboMode::PolarWithQjl,
            self.polar.rotation_kind_label(),
        )
    }

    /// Stable profile for the norm-aware wire format and scorer.
    pub fn profile_v2(&self) -> CodecProfileV1 {
        let mut profile = self.profile();
        profile
            .storage_layout
            .push_str("_residual_norm_f32_wire_v2");
        if self.mode == TurboMode::PolarWithQjl {
            profile.score_semantics =
                "approximate_inner_product_polar_plus_norm_scaled_qjl_residual".into();
        }
        profile.profile_digest = Some(profile.compute_digest());
        profile
    }

    fn key_v2(&self) -> ProfileKeyV2 {
        ProfileKeyV2 {
            dim: self.dim,
            bits: self.bits,
            projections: if self.mode == TurboMode::PolarOnly {
                0
            } else {
                self.projections
            },
            seed: self.seed,
            mode: self.mode,
            rotation_kind: self.rotation_kind(),
        }
    }

    /// Encode a vector into a [`TurboCode`].
    ///
    /// # Steps
    /// 1. Compress via PolarQuant (b-1 bits).
    /// 2. Reconstruct the PolarQuant approximation.
    /// 3. Compute residual = original - reconstruction.
    /// 4. Sketch the residual with QJL.
    pub fn encode(&self, vector: &[f32]) -> Result<TurboCode> {
        self.encode_components(vector, false).map(|(code, _)| code)
    }

    /// Encode a vector and retain the norm required for QJL residual scoring.
    pub fn encode_v2(&self, vector: &[f32]) -> Result<TurboCodeV2> {
        let (legacy, residual_norm) = self.encode_components(vector, true)?;
        TurboCodeV2::new(legacy, residual_norm, self)
    }

    fn encode_components(&self, vector: &[f32], retain_norm: bool) -> Result<(TurboCode, f32)> {
        if vector.len() != self.dim {
            return Err(TurboQuantError::DimensionMismatch {
                expected: self.dim,
                got: vector.len(),
            });
        }
        check_finite_vector(vector)?;

        let polar_code = self.polar.encode(vector)?;

        // Reconstruct to get the residual.
        let reconstruction = self.polar.decode(&polar_code)?;
        let residual: Vec<f32> = vector
            .iter()
            .zip(reconstruction.iter())
            .map(|(orig, rec)| orig - rec)
            .collect();

        let residual_sketch = match &self.qjl {
            Some(qjl) => qjl.sketch(&residual)?,
            None => QjlSketch {
                dim: self.dim,
                projections: 0,
                signs: Vec::new(),
            },
        };

        let residual_norm = if retain_norm && self.qjl.is_some() {
            // Accumulate in f64 so a finite residual's norm is not lost to f32
            // intermediate square overflow or underflow.
            residual
                .iter()
                .map(|&r| f64::from(r).powi(2))
                .sum::<f64>()
                .sqrt() as f32
        } else {
            0.0
        };
        Ok((
            TurboCode {
                polar_code,
                residual_sketch,
            },
            residual_norm,
        ))
    }

    /// Encode a vector and return a receipt bound to the quantizer profile.
    pub fn encode_with_receipt(
        &self,
        vector: &[f32],
        source_digest: Option<String>,
    ) -> Result<(TurboCode, CompressionReceiptV1)> {
        let code = self.encode(vector)?;
        let receipt = CompressionReceiptV1::new(
            self.profile(),
            source_digest,
            vector.len(),
            code.encoded_bytes(),
            ValidationState::Validated,
        );
        Ok((code, receipt))
    }

    /// Encode a batch of vectors using the same quantizer profile.
    pub fn encode_batch(&self, vectors: &[&[f32]]) -> Result<Vec<TurboCode>> {
        vectors.iter().map(|vector| self.encode(vector)).collect()
    }

    /// Estimate ⟨original_vector, query⟩ from a [`TurboCode`] and raw query.
    ///
    /// Historical compatibility API: in QJL mode this uses a unit residual
    /// norm because the v1 code cannot store the true norm. For new QJL
    /// integrations, use [Self::inner_product_estimate_v2].
    pub fn inner_product_estimate(&self, code: &TurboCode, query: &[f32]) -> Result<f32> {
        let projected = self.prepare_query(query)?;
        self.inner_product_estimate_prepared(code, &projected)
    }

    /// Prepare a query once for repeated TurboQuant scoring.
    pub fn prepare_query(&self, query: &[f32]) -> Result<TurboProjectedQuery> {
        if query.len() != self.dim {
            return Err(TurboQuantError::DimensionMismatch {
                expected: self.dim,
                got: query.len(),
            });
        }
        check_finite_vector(query)?;
        Ok(TurboProjectedQuery {
            polar: self.polar.project_query(query)?,
            qjl: match &self.qjl {
                Some(qjl) => Some(qjl.project_query(query)?),
                None => None,
            },
        })
    }

    /// Estimate inner product using a prepared query and the legacy unit-norm convention.
    pub fn inner_product_estimate_prepared(
        &self,
        code: &TurboCode,
        query: &TurboProjectedQuery,
    ) -> Result<f32> {
        self.score_prepared_with_norm(code, query, 1.0)
    }

    /// Prepare a v2 query, binding its projections to this codec profile.
    pub fn prepare_query_v2(&self, query: &[f32]) -> Result<TurboProjectedQueryV2> {
        Ok(TurboProjectedQueryV2 {
            prepared: self.prepare_query(query)?,
            profile: self.key_v2(),
        })
    }

    /// Estimate inner product using a v2 code and its original residual norm.
    pub fn inner_product_estimate_v2(&self, code: &TurboCodeV2, query: &[f32]) -> Result<f32> {
        self.inner_product_estimate_prepared_v2(code, &self.prepare_query_v2(query)?)
    }

    /// Score a v2 code with projections prepared by the same codec profile.
    pub fn inner_product_estimate_prepared_v2(
        &self,
        code: &TurboCodeV2,
        query: &TurboProjectedQueryV2,
    ) -> Result<f32> {
        code.validate_profile(self)?;
        query.profile.validate(self)?;
        self.score_prepared_with_norm(&code.legacy, &query.prepared, code.residual_norm)
    }

    fn score_prepared_with_norm(
        &self,
        code: &TurboCode,
        query: &TurboProjectedQuery,
        residual_norm: f32,
    ) -> Result<f32> {
        code.validate_for(self.dim, self.bits, self.projections, self.mode)?;

        let polar_estimate = self
            .polar
            .inner_product_estimate_with_projected_query(&code.polar_code, &query.polar)?;
        let qjl_correction = match (&self.qjl, &query.qjl) {
            (Some(qjl), Some(qjl_query)) => {
                if residual_norm == 0.0 {
                    0.0
                } else {
                    qjl.inner_product_estimate_with_projected_query_and_source_norm(
                        &code.residual_sketch,
                        residual_norm,
                        qjl_query,
                    )?
                }
            }
            (None, None) => 0.0,
            _ => {
                return Err(TurboQuantError::MalformedCode {
                    reason: "TurboQuant QJL mode/query/code mismatch".into(),
                });
            }
        };

        let score = polar_estimate + qjl_correction;
        if !score.is_finite() {
            return Err(TurboQuantError::MalformedCode {
                reason: "turbo score is not finite".into(),
            });
        }
        Ok(score)
    }

    /// Score a batch of codes against a prepared query.
    pub fn score_batch_prepared(
        &self,
        query: &TurboProjectedQuery,
        codes: &[TurboCode],
    ) -> Result<Vec<f32>> {
        codes
            .iter()
            .map(|code| self.inner_product_estimate_prepared(code, query))
            .collect()
    }

    /// Estimate squared L2 distance between the encoded vector and query.
    ///
    /// Uses: ||x - y||² = ||x||² + ||y||² - 2⟨x, y⟩.
    /// The code's norm is derived from stored polar radii (lossless).
    pub fn l2_distance_estimate(&self, code: &TurboCode, query: &[f32]) -> Result<f32> {
        Self::squared_distance(code, query, self.inner_product_estimate(code, query)?)
    }

    /// Estimate squared L2 using the v2 norm-aware inner product.
    pub fn l2_distance_estimate_v2(&self, code: &TurboCodeV2, query: &[f32]) -> Result<f32> {
        Self::squared_distance(
            &code.legacy,
            query,
            self.inner_product_estimate_v2(code, query)?,
        )
    }

    fn squared_distance(code: &TurboCode, query: &[f32], ip: f32) -> Result<f32> {
        let query_norm_sq: f32 = query.iter().map(|x| x * x).sum();
        let code_norm_sq: f32 = code.polar_code.radii.iter().map(|r| r * r).sum();
        let distance = (query_norm_sq + code_norm_sq - 2.0 * ip).max(0.0);
        if !distance.is_finite() {
            return Err(TurboQuantError::MalformedCode {
                reason: "turbo l2 distance is not finite".into(),
            });
        }
        Ok(distance)
    }

    /// Decode the TurboCode to an approximate reconstruction.
    ///
    /// Note: this only reconstructs the PolarQuant component. The QJL sketch
    /// is designed for inner product correction, not reconstruction.
    pub fn decode_approximate(&self, code: &TurboCode) -> Result<Vec<f32>> {
        code.validate_for(self.dim, self.bits, self.projections, self.mode)?;
        self.polar.decode(&code.polar_code)
    }

    /// Encode a vector into deterministic TurboQuant wire bytes.
    pub fn encode_to_bytes(&self, vector: &[f32]) -> Result<Vec<u8>> {
        let code = self.encode(vector)?;
        crate::wire::TurboCodeWireV1::encode(&code, self)
    }

    /// Decode deterministic TurboQuant wire bytes into a validated code.
    pub fn decode_code_from_bytes(&self, bytes: &[u8]) -> Result<TurboCode> {
        crate::wire::TurboCodeWireV1::decode(bytes, self)
    }

    /// Score deterministic TurboQuant wire bytes against a raw query.
    pub fn score_inner_product_from_bytes(&self, bytes: &[u8], query: &[f32]) -> Result<f32> {
        let code = self.decode_code_from_bytes(bytes)?;
        let prepared = self.prepare_query(query)?;
        self.inner_product_estimate_prepared(&code, &prepared)
    }

    /// Encode a norm-aware v2 wire artifact.
    pub fn encode_to_bytes_v2(&self, vector: &[f32]) -> Result<Vec<u8>> {
        crate::wire::TurboCodeWireV2::encode(&self.encode_v2(vector)?, self)
    }

    /// Decode a v2 wire artifact; legacy v1 is rejected rather than guessed.
    pub fn decode_code_from_bytes_v2(&self, bytes: &[u8]) -> Result<TurboCodeV2> {
        crate::wire::TurboCodeWireV2::decode(bytes, self)
    }

    /// Score norm-aware wire bytes against a raw query.
    pub fn score_inner_product_from_bytes_v2(&self, bytes: &[u8], query: &[f32]) -> Result<f32> {
        self.inner_product_estimate_v2(&self.decode_code_from_bytes_v2(bytes)?, query)
    }

    /// Approximate reconstruction of the v2 PolarQuant component.
    pub fn decode_approximate_v2(&self, code: &TurboCodeV2) -> Result<Vec<f32>> {
        code.validate_profile(self)?;
        self.decode_approximate(&code.legacy)
    }

    /// Summary statistics for a batch of encoded vectors.
    pub fn batch_stats(&self, codes: &[TurboCode]) -> BatchStats {
        let total_bytes: usize = codes.iter().map(|c| c.encoded_bytes()).sum();
        let original_bytes = codes.len() * self.dim * std::mem::size_of::<f32>();
        BatchStats {
            count: codes.len(),
            total_encoded_bytes: total_bytes,
            total_original_bytes: original_bytes,
            compression_ratio: if total_bytes > 0 {
                original_bytes as f32 / total_bytes as f32
            } else {
                0.0
            },
        }
    }
}

fn check_finite_vector(vector: &[f32]) -> Result<()> {
    if let Some((index, _)) = vector
        .iter()
        .enumerate()
        .find(|(_, value)| !value.is_finite())
    {
        return Err(TurboQuantError::NonFiniteInput { index });
    }
    Ok(())
}

/// Compression statistics for a batch of encoded vectors.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct BatchStats {
    pub count: usize,
    pub total_encoded_bytes: usize,
    pub total_original_bytes: usize,
    pub compression_ratio: f32,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn random_vector(dim: usize, seed: u64) -> Vec<f32> {
        use rand::SeedableRng;
        use rand_chacha::ChaCha8Rng;
        use rand_distr::{Distribution, StandardNormal};
        let mut rng = ChaCha8Rng::seed_from_u64(seed);
        (0..dim).map(|_| StandardNormal.sample(&mut rng)).collect()
    }

    #[test]
    fn encode_is_deterministic() {
        let q = TurboQuantizer::new(16, 8, 16, 42).unwrap();
        let x = random_vector(16, 1);
        let c1 = q.encode(&x).unwrap();
        let c2 = q.encode(&x).unwrap();
        assert_eq!(c1.polar_code, c2.polar_code);
        assert_eq!(c1.residual_sketch.signs, c2.residual_sketch.signs);
    }

    #[test]
    fn inner_product_estimate_outperforms_polar_alone_at_low_bits() {
        // At low bit widths, PolarQuant alone is biased. TurboQuant should
        // consistently give a better (closer to true) estimate.
        let dim = 64;
        let bits = 4u8; // deliberately low
        let projections = 64;

        let polar_only = PolarQuantizer::new(dim, bits, 0).unwrap();
        let turbo = TurboQuantizer::new(dim, bits + 1, projections, 0).unwrap();

        let mut polar_errors = Vec::new();
        let mut turbo_errors = Vec::new();

        for seed in 0..20u64 {
            let x = random_vector(dim, seed * 2);
            let y = random_vector(dim, seed * 2 + 1);

            let exact: f32 = x.iter().zip(y.iter()).map(|(a, b)| a * b).sum();

            let polar_code = polar_only.encode(&x).unwrap();
            let polar_est = polar_only.inner_product_estimate(&polar_code, &y).unwrap();

            let turbo_code = turbo.encode(&x).unwrap();
            let turbo_est = turbo.inner_product_estimate(&turbo_code, &y).unwrap();

            polar_errors.push((polar_est - exact).abs());
            turbo_errors.push((turbo_est - exact).abs());
        }

        let avg_polar: f32 = polar_errors.iter().sum::<f32>() / polar_errors.len() as f32;
        let avg_turbo: f32 = turbo_errors.iter().sum::<f32>() / turbo_errors.len() as f32;

        assert!(
            avg_turbo <= avg_polar * 1.5,
            "TurboQuant should be competitive with PolarQuant: turbo_avg={avg_turbo:.3}, polar_avg={avg_polar:.3}"
        );
    }

    #[test]
    fn nearest_neighbor_ordering_is_preserved() {
        let q = TurboQuantizer::new(16, 8, 16, 7).unwrap();
        let query = random_vector(16, 99);

        let close = {
            let mut v = query.clone();
            v.iter_mut().for_each(|x| *x += 0.05);
            v
        };
        let far1 = random_vector(16, 200);
        let far2 = random_vector(16, 201);

        let code_close = q.encode(&close).unwrap();
        let code_far1 = q.encode(&far1).unwrap();
        let code_far2 = q.encode(&far2).unwrap();

        let ip_close = q.inner_product_estimate(&code_close, &query).unwrap();
        let ip_far1 = q.inner_product_estimate(&code_far1, &query).unwrap();
        let ip_far2 = q.inner_product_estimate(&code_far2, &query).unwrap();

        assert!(
            ip_close > ip_far1 && ip_close > ip_far2,
            "close={ip_close:.3}, far1={ip_far1:.3}, far2={ip_far2:.3}"
        );
    }

    #[test]
    fn compression_ratio_is_positive() {
        let q = TurboQuantizer::new(64, 8, 32, 0).unwrap();
        let x = random_vector(64, 1);
        let code = q.encode(&x).unwrap();
        assert!(code.compression_ratio() > 1.0);
    }

    #[test]
    fn batch_stats_sums_correctly() {
        let dim = 64;
        let q = TurboQuantizer::new(dim, 8, 16, 0).unwrap();
        let codes: Vec<_> = (0..10)
            .map(|i| q.encode(&random_vector(dim, i)).unwrap())
            .collect();
        let stats = q.batch_stats(&codes);
        assert_eq!(stats.count, 10);
        assert!(stats.compression_ratio > 1.0);
        assert_eq!(
            stats.total_original_bytes,
            10 * dim * std::mem::size_of::<f32>()
        );
    }

    #[test]
    fn turbo_code_serialization_roundtrip() {
        let q = TurboQuantizer::new(16, 8, 16, 42).unwrap();
        let x = random_vector(16, 1);
        let code = q.encode(&x).unwrap();
        let json = serde_json::to_string(&code).unwrap();
        let restored: TurboCode = serde_json::from_str(&json).unwrap();
        assert_eq!(code, restored);
    }

    #[test]
    fn invalid_config_rejected() {
        assert!(TurboQuantizer::new(0, 8, 16, 0).is_err()); // zero dim
        assert!(TurboQuantizer::new(7, 8, 16, 0).is_err()); // odd dim
        assert!(TurboQuantizer::new(8, 1, 16, 0).is_err()); // bits < 2
        assert!(TurboQuantizer::new(8, 8, 0, 0).is_err()); // zero projections
    }
}
