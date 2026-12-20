#![doc = "Shared KV-cache pool primitives for receipt-bearing compression experiments."]

pub mod adapters;
#[cfg(feature = "fibquant-adapter")]
mod attention;
pub mod codecs;
#[cfg(feature = "fibquant-adapter")]
mod embedding;
pub mod error;
pub mod manifest;
pub mod memory;
pub mod metrics;
pub mod pool;
pub mod reader;
pub mod receipts;
pub mod store;

#[cfg(feature = "fibquant-adapter")]
pub use attention::{
    DecodedKeyFibAttentionSelection, PreparedDecodedKeyFibAttentionIndex,
    PreparedQ8FibAttentionIndex,
};
pub use codecs::key::KeyCodec;
pub use codecs::q8_keys::{Q8KeyBlock, Q8KeyCodec};
pub use codecs::raw_exact::{ExactFallback, ExactFallbackRef, ExactKvBlock, RawExactCodec};
pub use codecs::value::{RawExactValueCodec, ValueCodec};
#[cfg(feature = "fibquant-adapter")]
pub use embedding::{FibEmbeddingCandidate, PreparedFibEmbeddingIndex};
pub use error::PolyKvError;
pub use manifest::{
    BlockManifestEntryV1, CompressionPolicyV1, KvPoolManifestV1, QualityGateResultV1,
};
pub use memory::MemoryAccounting;
pub use pool::{
    BranchConfig, BranchHandle, DecodedKvSlice, DecodedLayer, PoolBuilder, SharedKvPool,
};
pub use reader::{PoolReader, ReaderConfig};
pub use receipts::{
    CompressedAttentionSelectionReceipt, CompressionEvalReceiptV1, DecodeReceiptV1,
    FallbackReceiptV1, PoolBuildReceiptV1, ReaderInjectionReceiptV1,
    COMPRESSED_ATTENTION_SELECTION_RECEIPT_SCHEMA,
};
#[cfg(feature = "fibquant-adapter")]
pub use receipts::{DecodedKeyFibAttentionReceipt, DECODED_KEY_FIB_ATTENTION_RECEIPT_SCHEMA};
#[cfg(feature = "fibquant-adapter")]
pub use store::decode_fibquant_pool_bundle;
pub use store::{
    decode_pool_bundle_with_codecs, decode_pool_bundle_with_value_codec, encode_pool_bundle,
    KvPoolStore, PersistedPool,
};

pub use quant_codec_core::*;
