use crate::{PolyKvError, Q8KeyCodec};
use quant_codec_core::{CodecId, CodecProfile, KvTensorShape, LayerId};
use std::sync::Arc;

/// Object-safe extension point for owner-supplied key codecs.
///
/// The compressed output is one canonical, opaque byte string per layer's
/// key block, in the pool's declared input layout. Implementations must decode
/// exactly the supplied output extent in that layout, or return an error.
/// Every compatible decoder configuration must use the same ID, version and
/// complete profile digest; incompatible configurations must not share them.
/// Pool admission independently measures decoded key MSE.
pub trait KeyCodec: CodecProfile + std::fmt::Debug + Send + Sync {
    fn encode_keys(
        &self,
        shape: &KvTensorShape,
        layer: LayerId,
        input: &[f32],
    ) -> Result<Vec<u8>, PolyKvError>;

    fn decode_keys(
        &self,
        shape: &KvTensorShape,
        layer: LayerId,
        block: &[u8],
        out: &mut [f32],
    ) -> Result<(), PolyKvError>;
}

#[derive(Debug, Clone)]
pub(crate) enum KeyCodecAdmission {
    LegacyQ8(Q8KeyCodec),
    Custom(Arc<dyn KeyCodec>),
}

impl Default for KeyCodecAdmission {
    fn default() -> Self {
        Self::LegacyQ8(Q8KeyCodec::symmetric_per_block())
    }
}

impl KeyCodecAdmission {
    pub(crate) fn custom<K: KeyCodec + 'static>(codec: K) -> Self {
        Self::Custom(Arc::new(codec))
    }

    pub(crate) fn validate(&self) -> Result<(), PolyKvError> {
        if let Self::Custom(codec) = self {
            if codec.codec_id() == Q8KeyCodec::symmetric_per_block().codec_id() {
                return Err(PolyKvError::Manifest(
                    "custom key codec cannot claim the reserved legacy Q8 ID".into(),
                ));
            }
            if codec.codec_version().trim().is_empty() {
                return Err(PolyKvError::Manifest(
                    "custom key codec must declare a version".into(),
                ));
            }
        }
        Ok(())
    }

    pub(crate) fn codec_id(&self) -> CodecId {
        match self {
            Self::LegacyQ8(codec) => codec.codec_id(),
            Self::Custom(codec) => codec.codec_id(),
        }
    }

    pub(crate) fn fixed_rate_bits(&self) -> Option<u16> {
        match self {
            Self::LegacyQ8(codec) => codec.fixed_rate_bits(),
            Self::Custom(codec) => codec.fixed_rate_bits(),
        }
    }

    pub(crate) fn is_lossy(&self) -> bool {
        match self {
            Self::LegacyQ8(codec) => codec.is_lossy(),
            Self::Custom(codec) => codec.is_lossy(),
        }
    }
}

/// Fill with NaNs before calling the plugin so incomplete writes fail closed.
pub(crate) fn decode_custom_keys(
    codec: &dyn KeyCodec,
    shape: &KvTensorShape,
    layer: LayerId,
    bytes: &[u8],
    len: usize,
) -> Result<Vec<f32>, PolyKvError> {
    if bytes.is_empty() {
        return Err(PolyKvError::Codec("custom key payload is empty".into()));
    }
    let mut out = vec![f32::NAN; len];
    codec.decode_keys(shape, layer, bytes, &mut out)?;
    if out.iter().any(|value| !value.is_finite()) {
        return Err(PolyKvError::Codec(
            "custom key decoder did not fill the output with finite values".into(),
        ));
    }
    Ok(out)
}
