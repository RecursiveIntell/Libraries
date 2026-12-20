//! Strict import of digest-bound compact envelopes from the beta line.
use crate::codec::{encoded_digest, CODE_SCHEMA};
use crate::{FibCodeV1, FibQuantError, FibQuantizer, NormFormat, Result};

impl FibQuantizer {
    /// Decode FB1 or unflagged FB2 using a trusted receipt's encoded digest.
    /// These envelopes omit identity fields. Never derive the expected digest
    /// from the untrusted input or assume a different codebook is compatible.
    pub fn decode_compact(&self, bytes: &[u8], expected_digest: &str) -> Result<Vec<f32>> {
        let invalid = || FibQuantError::CorruptPayload("invalid compact envelope".into());
        let fields = bytes
            .strip_prefix(b"FB1\x01")
            .or_else(|| bytes.strip_prefix(b"FB2\x01\x00"))
            .ok_or_else(invalid)?;
        let [bits, a, b, c, d, lo, hi, payload @ ..] = fields else {
            return Err(invalid());
        };
        let count = u32::from_le_bytes([*a, *b, *c, *d]);
        let norm_len = usize::from(u16::from_le_bytes([*lo, *hi]));
        let profile = self.profile();
        let expected_norm = match profile.norm_format {
            NormFormat::Fp16Paper => 2,
            NormFormat::F32Reference => 4,
        };
        if *bits != profile.wire_index_bits
            || count != profile.block_count()
            || norm_len != expected_norm
        {
            return Err(invalid());
        }
        let packed = (count as usize)
            .checked_mul(usize::from(*bits))
            .ok_or_else(invalid)?
            .div_ceil(8);
        if payload.len().checked_sub(norm_len) != Some(packed) {
            return Err(invalid());
        }
        let code = FibCodeV1 {
            schema_version: CODE_SCHEMA.into(),
            profile_digest: profile.digest()?,
            codebook_digest: self.codebook().codebook_digest.clone(),
            rotation_digest: self.codebook().rotation_digest.clone(),
            ambient_dim: profile.ambient_dim,
            block_dim: profile.block_dim,
            norm_format: profile.norm_format.clone(),
            norm_payload: payload[..norm_len].to_vec(),
            wire_index_bits: *bits,
            block_count: count,
            indices: payload[norm_len..].to_vec(),
        };
        if encoded_digest(&code)? != expected_digest {
            return Err(FibQuantError::CorruptPayload(
                "compact artifact digest mismatch".into(),
            ));
        }
        self.decode(&code)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::FibQuantProfileV1;

    #[test]
    fn compact_requires_exact_bytes_and_receipt() -> Result<()> {
        let mut profile = FibQuantProfileV1::paper_default(8, 2, 8, 7)?;
        profile.training_samples = 128;
        profile.lloyd_restarts = 1;
        profile.lloyd_iterations = 2;
        let q = FibQuantizer::new(profile)?;
        let code = q.encode(&[0.5; 8])?;
        let digest = encoded_digest(&code)?;
        let mut bytes = b"FB2\x01\x00".to_vec();
        bytes.push(code.wire_index_bits);
        bytes.extend(code.block_count.to_le_bytes());
        bytes.extend((code.norm_payload.len() as u16).to_le_bytes());
        bytes.extend(&code.norm_payload);
        bytes.extend(&code.indices);
        assert_eq!(q.decode_compact(&bytes, &digest)?, q.decode(&code)?);
        assert!(q.decode_compact(&bytes, "").is_err());
        for i in 0..bytes.len() {
            assert!(q.decode_compact(&bytes[..i], &digest).is_err());
            bytes[i] ^= 1;
            assert!(q.decode_compact(&bytes, &digest).is_err());
            bytes[i] ^= 1;
        }
        bytes.push(0);
        assert!(q.decode_compact(&bytes, &digest).is_err());
        Ok(())
    }
}
