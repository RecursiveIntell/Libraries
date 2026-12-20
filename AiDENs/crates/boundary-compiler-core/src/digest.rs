use stack_ids::ContentDigest;

/// Digest bytes with the stack's canonical content digest (BLAKE3, hex).
pub fn content_digest(bytes: &[u8]) -> ContentDigest {
    ContentDigest::compute(bytes)
}
