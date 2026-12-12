//! Compatibility API for boundary-compiler 0.1.1 registry receipts.
//!
//! Use this namespace when the original producer used the registry's
//! domain-separated BLAKE3 digest and RFC 8785 resource receipt. The
//! unversioned workspace API and canonical V2 each have distinct preimages.
//! Do not retry verification under a different identity after a mismatch.
//!
//! The workspace parser handles duplicate keys. Explicitly retain the
//! registry number formatting and UTF-16 sorting rules for historical data.

pub mod canonicalizer;
pub mod digest;
pub use crate::error;
pub mod profile;
pub use crate::schema;

pub use canonicalizer::{
    canonicalize_flexible, parse_and_validate, parse_with_dup_check, Canonicalizer,
};
pub use digest::{
    ContentDigest, DigestMetadata, CANONICALIZATION_PROFILE, CANONICAL_JSON_DOMAIN,
    DEFAULT_SCHEMA_ID, DEFAULT_SCHEMA_VERSION, DIGEST_ALGORITHM,
};
pub use error::JcsError;
pub use profile::{
    BoundaryAdmission, BoundaryEnforcementReceipt, BoundaryProfile, EnforcedRule, ResourceCeilings,
};
pub use schema::SchemaValidator;
