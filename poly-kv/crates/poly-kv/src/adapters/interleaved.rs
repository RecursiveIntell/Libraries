//! Rebuild typed exact blocks from the original 0.1 token corpus.
use crate::{DType, ExactKvBlock, KvLayout, KvRole, KvTensorShape, LayerId, PolyKvError};

/// IDs remain in input order. Blocks are ordered by layer, key before value.
#[derive(Debug, Clone, PartialEq)]
pub struct ImportedCorpus {
    pub token_ids: Vec<String>,
    pub blocks: Vec<ExactKvBlock>,
}

/// Import original f32 rows in [layer, head, key/value, dimension] order.
/// Callers must supply original inputs, never reconstructed compressed values.
pub fn import_interleaved(
    corpus: &[(String, Vec<f32>)],
    shape: &KvTensorShape,
) -> Result<ImportedCorpus, PolyKvError> {
    shape.validate()?;
    let mismatch = || PolyKvError::ShapeMismatch {
        reason: "expected interleaved f32 token rows with paired key and value heads".into(),
    };
    if shape.dtype != DType::F32
        || shape.key_heads != shape.value_heads
        || shape.seq_len != corpus.len() as u64
        || matches!(shape.layout, KvLayout::RuntimeSpecific(_))
    {
        return Err(mismatch());
    }
    let dim = shape.head_dim as usize;
    let heads = shape.key_heads as usize;
    let width = (shape.layers as usize)
        .checked_mul(heads)
        .and_then(|n| n.checked_mul(dim))
        .and_then(|n| n.checked_mul(2))
        .ok_or_else(mismatch)?;
    if corpus.iter().any(|(_, row)| row.len() != width) {
        return Err(mismatch());
    }
    let mut blocks = Vec::new();
    for layer in 0..shape.layers {
        for (side, role) in [KvRole::Key, KvRole::Value].into_iter().enumerate() {
            let mut data = vec![0.0; shape.layer_element_count(role)?];
            for (token, (_, row)) in corpus.iter().enumerate() {
                for head in 0..heads {
                    let source = ((layer as usize * heads + head) * 2 + side) * dim;
                    let target = match shape.layout {
                        KvLayout::LayersHeadsTokensDim => head * corpus.len() + token,
                        KvLayout::LayersTokensHeadsDim => token * heads + head,
                        KvLayout::RuntimeSpecific(_) => return Err(mismatch()),
                    } * dim;
                    data[target..target + dim].copy_from_slice(&row[source..source + dim]);
                }
            }
            blocks.push(ExactKvBlock::new(
                role,
                LayerId(layer),
                shape.clone(),
                data,
            )?);
        }
    }
    Ok(ImportedCorpus {
        token_ids: corpus.iter().map(|(id, _)| id.clone()).collect(),
        blocks,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preserves_interleaving_and_rejects_invalid_inputs() -> Result<(), PolyKvError> {
        let mut shape =
            KvTensorShape::gqa(2, 2, 2, 2, 1, KvLayout::LayersHeadsTokensDim, DType::F32)?;
        let mut rows = [
            ("b".into(), (1..=8).map(|x| x as f32).collect()),
            ("a".into(), (9..=16).map(|x| x as f32).collect()),
        ];
        let imported = import_interleaved(&rows, &shape)?;
        assert_eq!(imported.token_ids, ["b", "a"]);
        assert_eq!(imported.blocks[0].data, [1., 9., 3., 11.]);
        assert_eq!(imported.blocks[3].data, [6., 14., 8., 16.]);
        shape.layout = KvLayout::LayersTokensHeadsDim;
        let layer = import_interleaved(&rows, &shape)?;
        assert_eq!(layer.blocks[2].data, [5., 7., 13., 15.]);
        assert!(import_interleaved(&rows[..1], &shape).is_err());
        rows[0].1[0] = f32::NAN;
        assert!(import_interleaved(&rows, &shape).is_err());
        rows[0].1.clear();
        assert!(import_interleaved(&rows, &shape).is_err());
        Ok(())
    }
}
