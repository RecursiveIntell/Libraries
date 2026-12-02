use crate::adapters::fibquant::FibQuantValueCodec;
use crate::codecs::key::{decode_custom_keys, KeyCodecAdmission};
use crate::pool::{
    CompressedAttentionHit, CompressedAttentionSelection, EncodedBlock, EncodedPoolBlock,
    SharedKvPool, SharedKvPoolInner,
};
use crate::{
    CompressedAttentionSelectionReceipt, DType, DecodedKeyFibAttentionReceipt, KvLayout, KvRole,
    LayerId, PolyKvError, COMPRESSED_ATTENTION_SELECTION_RECEIPT_SCHEMA,
    DECODED_KEY_FIB_ATTENTION_RECEIPT_SCHEMA,
};
use std::sync::{Arc, Weak};

/// Pool-bound cache of validated compressed value codes for one layer and KV head.
///
/// A clone of the same pool can use it. A separately built or reopened pool
/// must prepare its own index, even if its manifest is identical.
pub struct PreparedQ8FibAttentionIndex(PreparedFibAttention);

/// Pool-bound Fib value index for the decoded custom-key reference scorer.
/// Preparation validates value codes without materializing the key layer.
pub struct PreparedDecodedKeyFibAttentionIndex(PreparedFibAttention);

/// A decoded custom-key shortlist, with explicit key and value reconstruction counts.
#[derive(Debug, Clone)]
pub struct DecodedKeyFibAttentionSelection {
    pub hits: Vec<CompressedAttentionHit>,
    pub receipt: DecodedKeyFibAttentionReceipt,
}

#[derive(Clone, Copy)]
enum KeyScoringMode {
    Q8,
    DecodedCustom,
}

struct PreparedFibAttention {
    owner: Weak<SharedKvPoolInner>,
    coordinates: AttentionCoordinates,
    key_block: usize,
    value_codes: Vec<fib_quant::FibCodeV1>,
    decoder: fib_quant::FibQuantizer,
}

struct AttentionCoordinates {
    layer: LayerId,
    head: u32,
    tokens: u32,
    heads: u32,
    head_dim: usize,
    first_slot: usize,
    token_stride: usize,
}

impl AttentionCoordinates {
    fn slot(&self, token: usize) -> usize {
        // Preparation checks the total vector and scalar extents; head and token
        // are in range. The greatest reachable slot is strictly below the extent.
        self.first_slot + token * self.token_stride
    }
}

impl SharedKvPool {
    /// Rank one layer's tokens by Q8 key inner product and decode matching Fib values.
    ///
    /// Requires the legacy Q8 key codec and one of the two built-in F32 layouts
    /// with equal K/V head counts.
    /// This returns a shortlist, not softmax, masking, or a model attention output.
    pub fn attention_topk_q8_fib(
        &self,
        layer_idx: usize,
        head_idx: usize,
        query: &[f32],
        top_k: usize,
    ) -> Result<CompressedAttentionSelection, PolyKvError> {
        let index = self.prepare_q8_fib_attention_index(layer_idx, head_idx)?;
        self.attention_topk_q8_fib_prepared(&index, query, top_k)
    }

    /// Admit an exact layer/head pair and validate its value wire without reconstructing values.
    ///
    /// This parses compressed codes and checks them against the admitted exact value
    /// source. Raw fallback rows and unsupported layouts are rejected.
    pub fn prepare_q8_fib_attention_index(
        &self,
        layer_idx: usize,
        head_idx: usize,
    ) -> Result<PreparedQ8FibAttentionIndex, PolyKvError> {
        if !matches!(&self.inner.key_codec, KeyCodecAdmission::LegacyQ8(_)) {
            return Err(PolyKvError::UnsupportedAdapter {
                adapter: "q8-fib-attention",
                reason: "requires the legacy Q8 key codec; use decoded-key Fib reference attention for custom keys".into(),
            });
        }
        let prepared = self.prepare_fib_attention(layer_idx, head_idx, KeyScoringMode::Q8)?;
        Ok(PreparedQ8FibAttentionIndex(prepared))
    }

    /// Reference ranking over a fully reconstructed layer of custom codec keys.
    /// Only selected matching Fib value vectors are reconstructed. This is not a
    /// compressed-domain scorer, softmax, masking, or model attention output.
    pub fn attention_topk_decoded_key_fib(
        &self,
        layer_idx: usize,
        head_idx: usize,
        query: &[f32],
        top_k: usize,
    ) -> Result<DecodedKeyFibAttentionSelection, PolyKvError> {
        let index = self.prepare_decoded_key_fib_attention_index(layer_idx, head_idx)?;
        self.attention_topk_decoded_key_fib_prepared(&index, query, top_k)
    }

    /// Validate the selected layer/head and cache its Fib value codes. Only
    /// custom key codecs are supported; use the Q8 API for legacy Q8 pools.
    pub fn prepare_decoded_key_fib_attention_index(
        &self,
        layer_idx: usize,
        head_idx: usize,
    ) -> Result<PreparedDecodedKeyFibAttentionIndex, PolyKvError> {
        if !matches!(&self.inner.key_codec, KeyCodecAdmission::Custom(_)) {
            return Err(PolyKvError::UnsupportedAdapter {
                adapter: "decoded-key-fib-attention",
                reason: "requires an admitted custom key codec; use Q8/Fib attention for legacy Q8"
                    .into(),
            });
        }
        let prepared =
            self.prepare_fib_attention(layer_idx, head_idx, KeyScoringMode::DecodedCustom)?;
        Ok(PreparedDecodedKeyFibAttentionIndex(prepared))
    }

    fn prepare_fib_attention(
        &self,
        layer_idx: usize,
        head_idx: usize,
        mode: KeyScoringMode,
    ) -> Result<PreparedFibAttention, PolyKvError> {
        let shape = &self.inner.manifest.shape;
        if shape.key_heads != shape.value_heads || shape.dtype != DType::F32 {
            return Err(invalid_shape(
                "attention requires F32 and equal K/V head counts",
            ));
        }
        let layer = LayerId(
            u32::try_from(layer_idx)
                .ok()
                .filter(|layer| *layer < shape.layers)
                .ok_or_else(|| invalid_shape("attention layer is out of range"))?,
        );
        let head = u32::try_from(head_idx)
            .ok()
            .filter(|head| *head < shape.key_heads)
            .ok_or_else(|| invalid_shape("attention KV head is out of range"))?;
        let tokens = u32::try_from(shape.seq_len)
            .map_err(|_| invalid_shape("attention token count exceeds the receipt limit"))?;
        let heads = shape.key_heads as usize;
        let head_dim = shape.head_dim as usize;
        let vectors = (tokens as usize)
            .checked_mul(heads)
            .ok_or_else(|| invalid_shape("attention vector extent overflows"))?;
        let elements = vectors
            .checked_mul(head_dim)
            .ok_or_else(|| invalid_shape("attention scalar extent overflows"))?;
        let (first_slot, token_stride) = match shape.layout {
            KvLayout::LayersHeadsTokensDim => (head_idx * tokens as usize, 1),
            KvLayout::LayersTokensHeadsDim => (head_idx, heads),
            KvLayout::RuntimeSpecific(_) => {
                return Err(invalid_shape(
                    "attention does not support runtime-specific layouts",
                ));
            }
        };

        let (key_block, keys) = attention_block(&self.inner, KvRole::Key, layer, elements)?;
        match (&keys.encoded, mode) {
            (EncodedBlock::Q8Key(keys), KeyScoringMode::Q8) => {
                if keys.values.len() != elements || keys.original_len != elements as u64 {
                    return Err(PolyKvError::Manifest(
                        "attention Q8 key extent does not match its layer".into(),
                    ));
                }
                if !keys.scale.is_finite() || keys.scale <= 0.0 {
                    return Err(PolyKvError::Codec(
                        "attention Q8 key scale is invalid".into(),
                    ));
                }
            }
            (EncodedBlock::CustomKey(_), KeyScoringMode::DecodedCustom) => {}
            _ => {
                return Err(PolyKvError::Manifest(
                    "attention key block does not match its admitted scorer".into(),
                ))
            }
        }

        let (_, values) = attention_block(&self.inner, KvRole::Value, layer, elements)?;
        let EncodedBlock::Value(wire) = &values.encoded else {
            return Err(PolyKvError::Manifest(
                "attention value block is not a value wire block".into(),
            ));
        };
        let exact = self
            .inner
            .fallback
            .find(KvRole::Value, layer)
            .ok_or(PolyKvError::MissingFallback)?;
        if &exact.shape != shape || exact.data.len() != elements {
            return Err(PolyKvError::Manifest(
                "attention value source does not match its layer".into(),
            ));
        }
        let adapter = self
            .inner
            .value_codec
            .as_any()
            .downcast_ref::<FibQuantValueCodec>()
            .ok_or_else(|| {
                PolyKvError::Codec("attention requires an admitted FibQuant value codec".into())
            })?;
        // The adapter treats one encoded value block as flat consecutive vectors.
        // Use the outer pool's layout, not its internal one-head FQKV layout.
        let codes = adapter.decode_strict_fib_rows(wire, &exact.data)?;
        if codes.len() != vectors {
            return Err(PolyKvError::ShapeMismatch {
                reason: "Fib code count does not match the attention layer's value slots".into(),
            });
        }
        let coordinates = AttentionCoordinates {
            layer,
            head,
            tokens,
            heads: shape.key_heads,
            head_dim,
            first_slot,
            token_stride,
        };
        let value_codes = codes
            .into_iter()
            .skip(first_slot)
            .step_by(token_stride)
            .take(tokens as usize)
            .collect();
        Ok(PreparedFibAttention {
            owner: Arc::downgrade(&self.inner),
            coordinates,
            key_block,
            value_codes,
            decoder: adapter.build_quantizer()?,
        })
    }

    /// Score Q8 keys with a finite query. Equal scores prefer earlier token indices.
    ///
    /// Key scalars are dequantized as they are scored, with no key-layer buffer;
    /// only selected Fib value vectors are reconstructed.
    pub fn attention_topk_q8_fib_prepared(
        &self,
        index: &PreparedQ8FibAttentionIndex,
        query: &[f32],
        top_k: usize,
    ) -> Result<CompressedAttentionSelection, PolyKvError> {
        let index = &index.0;
        self.validate_fib_attention_query(index, query)?;
        let coord = &index.coordinates;
        let EncodedBlock::Q8Key(keys) = &self.inner.encoded_blocks[index.key_block].encoded else {
            return Err(PolyKvError::Manifest(
                "attention key block is not Q8".into(),
            ));
        };
        let hits = index.score_and_decode_values(top_k, |offset| {
            // Match Q8KeyCodec's f32 scalar reconstruction, then use a wider
            // sum/product to avoid intermediate f32 overflow.
            keys.values[offset..offset + coord.head_dim]
                .iter()
                .zip(query)
                .map(|(&k, &q)| f64::from(f32::from(k) * keys.scale) * f64::from(q))
                .sum::<f64>() as f32
        })?;
        let full_decode_value_count = u64::from(coord.tokens) * u64::from(coord.heads);
        let selected_count = hits.len() as u32; // bounded by the checked token count
        let receipt = CompressedAttentionSelectionReceipt {
            schema_version: COMPRESSED_ATTENTION_SELECTION_RECEIPT_SCHEMA,
            pool_id: self.inner.manifest.manifest_digest.to_string(),
            layer_idx: coord.layer.0,
            head_idx: coord.head,
            total_candidates: coord.tokens,
            selected_count,
            full_layer_decoded: u64::from(selected_count) == full_decode_value_count,
            decoded_value_vectors: u64::from(selected_count),
            full_decode_value_count,
            claim_boundary: "q8_key_dot_topk_selected_fib_value_vectors".into(),
            codec_used: "q8-symmetric-per-block-keys+fibquant-values".into(),
            timestamp: std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |duration| duration.as_secs()),
        };
        receipt.validate().map_err(PolyKvError::Manifest)?;
        Ok(CompressedAttentionSelection { hits, receipt })
    }

    /// Run the reference scorer against an index from this exact pool instance.
    /// For nonempty selections the entire key layer is decoded once per query.
    pub fn attention_topk_decoded_key_fib_prepared(
        &self,
        index: &PreparedDecodedKeyFibAttentionIndex,
        query: &[f32],
        top_k: usize,
    ) -> Result<DecodedKeyFibAttentionSelection, PolyKvError> {
        let index = &index.0;
        self.validate_fib_attention_query(index, query)?;
        let coord = &index.coordinates;
        let block = &self.inner.encoded_blocks[index.key_block];
        let (KeyCodecAdmission::Custom(codec), EncodedBlock::CustomKey(bytes)) =
            (&self.inner.key_codec, &block.encoded)
        else {
            return Err(PolyKvError::Manifest(
                "reference attention requires the admitted custom key block".into(),
            ));
        };
        let layer_vectors = u64::from(coord.tokens) * u64::from(coord.heads);
        let (hits, decoded_key_vectors) = if top_k == 0 {
            (Vec::new(), 0)
        } else {
            let keys = decode_custom_keys(
                codec.as_ref(),
                &self.inner.manifest.shape,
                coord.layer,
                bytes,
                block.exact_len,
            )?;
            let hits = index.score_and_decode_values(top_k, |offset| {
                keys[offset..offset + coord.head_dim]
                    .iter()
                    .zip(query)
                    .map(|(&key, &q)| f64::from(key) * f64::from(q))
                    .sum::<f64>() as f32
            })?;
            (hits, layer_vectors)
        };
        let selected_count = hits.len() as u32;
        let receipt = DecodedKeyFibAttentionReceipt {
            schema_version: DECODED_KEY_FIB_ATTENTION_RECEIPT_SCHEMA,
            pool_id: self.manifest().manifest_digest,
            layer_idx: coord.layer.0,
            head_idx: coord.head,
            total_candidates: coord.tokens,
            selected_count,
            layer_key_vectors: layer_vectors,
            decoded_key_vectors,
            layer_value_vectors: layer_vectors,
            decoded_value_vectors: u64::from(selected_count),
            key_codec_id: codec.codec_id(),
            key_codec_version: codec.codec_version().to_owned(),
            key_profile_digest: codec.profile_digest(),
            value_codec_id: self.inner.value_codec.codec_id(),
        };
        receipt.validate().map_err(PolyKvError::Manifest)?;
        Ok(DecodedKeyFibAttentionSelection { hits, receipt })
    }

    fn validate_fib_attention_query(
        &self,
        index: &PreparedFibAttention,
        query: &[f32],
    ) -> Result<(), PolyKvError> {
        if !Weak::ptr_eq(&index.owner, &Arc::downgrade(&self.inner)) {
            return Err(PolyKvError::Manifest(
                "attention index was prepared by a different pool instance".into(),
            ));
        }
        if query.len() != index.coordinates.head_dim {
            return Err(PolyKvError::ShapeMismatch {
                reason: format!(
                    "query dim {} != head_dim {}",
                    query.len(),
                    index.coordinates.head_dim
                ),
            });
        }
        if query.iter().any(|value| !value.is_finite()) {
            return Err(PolyKvError::Codec(
                "attention query contains a non-finite value".into(),
            ));
        }
        Ok(())
    }
}

impl PreparedFibAttention {
    fn score_and_decode_values(
        &self,
        top_k: usize,
        mut score_at: impl FnMut(usize) -> f32,
    ) -> Result<Vec<CompressedAttentionHit>, PolyKvError> {
        let coord = &self.coordinates;
        let selected = top_k.min(coord.tokens as usize);
        if selected == 0 {
            return Ok(Vec::new());
        }
        let mut scores = Vec::with_capacity(coord.tokens as usize);
        for token in 0..coord.tokens as usize {
            let score = score_at(coord.slot(token) * coord.head_dim);
            if !score.is_finite() {
                return Err(PolyKvError::Codec(
                    "attention key score is not finite".into(),
                ));
            }
            scores.push((token, if score == 0.0 { 0.0 } else { score }));
        }
        scores.sort_unstable_by(|a, b| b.1.total_cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
        scores.truncate(selected);

        let mut hits = Vec::with_capacity(selected);
        for (token_index, score) in scores {
            let value = self
                .decoder
                .decode(&self.value_codes[token_index])
                .map_err(|error| {
                    PolyKvError::Codec(format!("attention Fib value decode: {error}"))
                })?;
            if value.len() != coord.head_dim || value.iter().any(|value| !value.is_finite()) {
                return Err(PolyKvError::Codec(
                    "attention decoded an invalid Fib value vector".into(),
                ));
            }
            hits.push(CompressedAttentionHit {
                token_index,
                score,
                value,
            });
        }
        Ok(hits)
    }
}

fn invalid_shape(reason: &str) -> PolyKvError {
    PolyKvError::InvalidShape {
        reason: reason.into(),
    }
}

fn attention_block(
    owner: &SharedKvPoolInner,
    role: KvRole,
    layer: LayerId,
    elements: usize,
) -> Result<(usize, &EncodedPoolBlock), PolyKvError> {
    let mut matches = owner
        .encoded_blocks
        .iter()
        .enumerate()
        .filter(|(_, block)| block.role == role && block.layer == layer);
    let (position, block) = matches.next().ok_or_else(|| PolyKvError::MissingBlock {
        reason: format!("attention {role:?} layer {} is missing", layer.0),
    })?;
    if block.exact_len != elements || matches.next().is_some() {
        return Err(PolyKvError::Manifest(format!(
            "attention {role:?} layer {} has invalid block coverage",
            layer.0
        )));
    }
    Ok((position, block))
}
