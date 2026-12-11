use crate::adapters::fibquant::FibQuantValueCodec;
use crate::pool::{EncodedBlock, SharedKvPool, SharedKvPoolInner};
use crate::{DType, KvLayout, KvRole, LayerId, PolyKvError};
use std::cmp::Ordering;
use std::sync::{Arc, Weak};

/// A candidate from the FibQuant embedding projection, not an attention result.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct FibEmbeddingCandidate {
    /// Position in the originating pool's embedding rows.
    pub token_index: usize,
    /// Approximate FibQuant inner product, before any exact reranking.
    pub score: f32,
}

/// An opaque, in-memory index for one admitted FibQuant embedding pool.
///
/// Pool clones can use it. Separately loaded or built pools must prepare their own
/// index, even when the persisted manifest is identical.
pub struct PreparedFibEmbeddingIndex {
    owner: Weak<SharedKvPoolInner>,
    head_dim: usize,
    fib_profile_digest: String,
    codes: Vec<fib_quant::FibCodeV1>,
    scorer: fib_quant::FibScorer,
}

impl PreparedFibEmbeddingIndex {
    pub fn fib_profile_digest(&self) -> &str {
        &self.fib_profile_digest
    }

    pub fn num_tokens(&self) -> usize {
        self.codes.len()
    }
}

impl SharedKvPool {
    /// Prepare a one-layer, one-head embedding projection with bit-identical
    /// exact K/V rows and one admitted Fib code at every row position.
    ///
    /// This scores Fib value codes, not transformer keys. Non-Fib rows (including
    /// raw fallback slots) make the entire index inadmissible. The caller may
    /// choose authoritative exact retrieval when preparation fails.
    pub fn prepare_fib_embedding_index(&self) -> Result<PreparedFibEmbeddingIndex, PolyKvError> {
        let shape = &self.inner.manifest.shape;
        if shape.layers != 1
            || shape.key_heads != 1
            || shape.value_heads != 1
            || shape.dtype != DType::F32
            || !matches!(
                shape.layout,
                KvLayout::LayersHeadsTokensDim | KvLayout::LayersTokensHeadsDim
            )
        {
            return Err(PolyKvError::InvalidShape {
                reason: "Fib embedding projection requires one layer and one K/V head with a canonical F32 layout"
                    .into(),
            });
        }
        let exact_key = self
            .inner
            .fallback
            .find(KvRole::Key, LayerId(0))
            .ok_or(PolyKvError::MissingFallback)?;
        let exact_value = self
            .inner
            .fallback
            .find(KvRole::Value, LayerId(0))
            .ok_or(PolyKvError::MissingFallback)?;
        let expected_elements = shape.layer_element_count(KvRole::Value)?;
        if &exact_key.shape != shape
            || &exact_value.shape != shape
            || exact_key.data.len() != expected_elements
            || exact_value.data.len() != expected_elements
            || exact_key
                .data
                .iter()
                .zip(&exact_value.data)
                .any(|(key, value)| key.to_bits() != value.to_bits())
        {
            return Err(PolyKvError::Manifest(
                "Fib embedding projection requires identical exact K/V rows".into(),
            ));
        }

        let adapter = self
            .inner
            .value_codec
            .as_any()
            .downcast_ref::<FibQuantValueCodec>()
            .ok_or_else(|| {
                PolyKvError::Codec(
                    "Fib embedding projection requires an admitted FibQuant value codec".into(),
                )
            })?;

        let mut blocks = self
            .inner
            .encoded_blocks
            .iter()
            .filter(|block| block.role == KvRole::Value);
        let block = blocks
            .next()
            .filter(|block| block.layer == LayerId(0) && block.exact_len == expected_elements)
            .ok_or_else(|| {
                PolyKvError::Manifest("Fib embedding projection needs layer 0 values".into())
            })?;
        let EncodedBlock::Value(wire) = &block.encoded else {
            return Err(PolyKvError::Manifest(
                "Fib embedding projection needs a value wire block".into(),
            ));
        };
        if blocks.next().is_some() {
            return Err(PolyKvError::Manifest(
                "Fib embedding projection requires exactly one value block".into(),
            ));
        }

        let codes = adapter.decode_embedding_codes(wire, &exact_value.data)?;
        if u64::try_from(codes.len()).ok() != Some(shape.seq_len) {
            return Err(PolyKvError::ShapeMismatch {
                reason: "Fib value codec vector boundaries do not match embedding rows".into(),
            });
        }
        Ok(PreparedFibEmbeddingIndex {
            owner: Arc::downgrade(&self.inner),
            head_dim: shape.head_dim as usize,
            fib_profile_digest: adapter.fib_profile_digest().to_string(),
            codes,
            scorer: adapter.build_scorer()?,
        })
    }

    /// Rank embedding rows by the admitted Fib value-code score.
    ///
    /// Ties use ascending row indices. The returned shortlist has no decoded
    /// vectors or transformer attention receipt.
    pub fn fib_embedding_topk_prepared(
        &self,
        index: &PreparedFibEmbeddingIndex,
        query: &[f32],
        top_k: usize,
    ) -> Result<Vec<FibEmbeddingCandidate>, PolyKvError> {
        if !Weak::ptr_eq(&index.owner, &Arc::downgrade(&self.inner)) {
            return Err(PolyKvError::Manifest(
                "Fib embedding index was prepared by a different pool instance".into(),
            ));
        }
        if query.len() != index.head_dim {
            return Err(PolyKvError::ShapeMismatch {
                reason: format!("query dim {} != head_dim {}", query.len(), index.head_dim),
            });
        }
        if query.iter().any(|value| !value.is_finite()) {
            return Err(PolyKvError::Codec(
                "Fib embedding query contains a non-finite value".into(),
            ));
        }
        if top_k == 0 {
            return Ok(Vec::new());
        }

        let prepared = index
            .scorer
            .prepare_query(query)
            .map_err(|error| PolyKvError::Codec(format!("fib prepare: {error}")))?;
        let mut scored = Vec::with_capacity(index.codes.len());
        for (token_index, code) in index.codes.iter().enumerate() {
            let score = index
                .scorer
                .score_prepared(&prepared, code)
                .map_err(|error| PolyKvError::Codec(format!("fib score: {error}")))?;
            if !score.is_finite() {
                return Err(PolyKvError::Codec("non-finite Fib embedding score".into()));
            }
            scored.push(FibEmbeddingCandidate { token_index, score });
        }
        scored.sort_unstable_by(|left, right| {
            right
                .score
                .partial_cmp(&left.score)
                .unwrap_or(Ordering::Equal)
                .then_with(|| left.token_index.cmp(&right.token_index))
        });
        scored.truncate(top_k);
        Ok(scored)
    }
}
