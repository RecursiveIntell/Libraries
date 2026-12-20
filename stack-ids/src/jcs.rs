//! RFC 8785 (JSON Canonicalization Scheme) v2 digests.
//!
//! The legacy `ContentDigest::compute_json` path is intentionally unchanged:
//! persisted digests depend on its exact bytes. This module adds the
//! RFC 8785 path as an explicit, versioned alternative:
//!
//! - object keys sorted by UTF-16 code units (not UTF-8 bytes or code points),
//! - numbers formatted per ECMAScript `Number.prototype.toString` (via `ryu-js`),
//! - duplicate object keys rejected when parsing source text.

use crate::digest::{ContentDigest, DigestError};
use serde::de::{DeserializeSeed, Deserializer};
use serde_json::Value;

/// Largest integer that is exactly representable as an IEEE-754 double.
const MAX_SAFE_INTEGER: i128 = 9_007_199_254_740_991;

/// Serialize a JSON value to RFC 8785 canonical bytes (as a UTF-8 string).
///
/// Object keys are sorted by UTF-16 code units. Output contains no whitespace.
pub fn canonical_json_v2(value: &Value) -> String {
    let mut out = String::new();
    write_jcs(value, &mut out);
    out
}

fn write_jcs(value: &Value, out: &mut String) {
    match value {
        Value::Null => out.push_str("null"),
        Value::Bool(true) => out.push_str("true"),
        Value::Bool(false) => out.push_str("false"),
        Value::Number(n) => write_number(n, out),
        Value::String(s) => write_string(s, out),
        Value::Array(items) => {
            out.push('[');
            for (i, item) in items.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                write_jcs(item, out);
            }
            out.push(']');
        }
        Value::Object(map) => {
            let mut entries: Vec<(&String, &Value)> = map.iter().collect();
            entries.sort_by(|a, b| a.0.encode_utf16().cmp(b.0.encode_utf16()));
            out.push('{');
            for (i, (key, val)) in entries.into_iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                write_string(key, out);
                out.push(':');
                write_jcs(val, out);
            }
            out.push('}');
        }
    }
}

fn write_number(n: &serde_json::Number, out: &mut String) {
    // Integers that are exact doubles print as integers; anything larger is
    // a double under RFC 8785 and is formatted as one.
    if let Some(i) = n
        .as_i64()
        .map(i128::from)
        .or_else(|| n.as_u64().map(i128::from))
    {
        if i.abs() <= MAX_SAFE_INTEGER {
            out.push_str(&i.to_string());
            return;
        }
    }
    if let Some(f) = n.as_f64() {
        out.push_str(ryu_js::Buffer::new().format_finite(f));
    } else {
        // serde_json numbers are always finite; reaching this is a bug.
        out.push_str("null");
    }
}

fn write_string(s: &str, out: &mut String) {
    // serde_json's string escaping matches RFC 8785 section 3.2.2.2 for the
    // characters JCS escapes (quote, backslash, and U+0000-U+001F).
    out.push_str(&serde_json::to_string(s).unwrap_or_else(|_| "\"\"".to_string()));
}

impl ContentDigest {
    /// Digest a serializable value using RFC 8785 canonical bytes (v2).
    ///
    /// This is a different digest space from [`ContentDigest::compute_json`].
    /// Callers must version the schema that records it.
    pub fn compute_json_v2<T: serde::Serialize>(value: &T) -> Result<Self, DigestError> {
        let value = serde_json::to_value(value).map_err(|e| DigestError::SerializationFailed {
            reason: e.to_string(),
        })?;
        Ok(Self::compute_str(&canonical_json_v2(&value)))
    }

    /// Digest raw JSON text using RFC 8785 canonical bytes (v2).
    ///
    /// Unlike [`ContentDigest::compute_json_v2`], this inspects the source text,
    /// so duplicate object keys are rejected instead of silently collapsing.
    pub fn compute_json_str_v2(input: &str) -> Result<Self, DigestError> {
        let value = parse_json_reject_duplicates(input)?;
        Ok(Self::compute_str(&canonical_json_v2(&value)))
    }
}

/// Parse JSON text, rejecting duplicate object keys at any depth.
pub fn parse_json_reject_duplicates(input: &str) -> Result<Value, DigestError> {
    let mut de = serde_json::Deserializer::from_str(input);
    let value = NoDupSeed
        .deserialize(&mut de)
        .map_err(|e| DigestError::SerializationFailed {
            reason: e.to_string(),
        })?;
    de.end().map_err(|e| DigestError::SerializationFailed {
        reason: e.to_string(),
    })?;
    Ok(value)
}

struct NoDupSeed;

impl<'de> DeserializeSeed<'de> for NoDupSeed {
    type Value = Value;
    fn deserialize<D: Deserializer<'de>>(self, d: D) -> Result<Value, D::Error> {
        d.deserialize_any(NoDupVisitor)
    }
}

struct NoDupVisitor;

impl<'de> serde::de::Visitor<'de> for NoDupVisitor {
    type Value = Value;
    fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("any JSON value")
    }
    fn visit_unit<E>(self) -> Result<Value, E> {
        Ok(Value::Null)
    }
    fn visit_none<E>(self) -> Result<Value, E> {
        Ok(Value::Null)
    }
    fn visit_bool<E>(self, v: bool) -> Result<Value, E> {
        Ok(Value::Bool(v))
    }
    fn visit_i64<E>(self, v: i64) -> Result<Value, E> {
        Ok(Value::Number(v.into()))
    }
    fn visit_u64<E>(self, v: u64) -> Result<Value, E> {
        Ok(Value::Number(v.into()))
    }
    fn visit_f64<E: serde::de::Error>(self, v: f64) -> Result<Value, E> {
        serde_json::Number::from_f64(v)
            .map(Value::Number)
            .ok_or_else(|| E::custom("non-finite JSON number"))
    }
    fn visit_str<E>(self, v: &str) -> Result<Value, E> {
        Ok(Value::String(v.to_owned()))
    }
    fn visit_string<E>(self, v: String) -> Result<Value, E> {
        Ok(Value::String(v))
    }
    fn visit_seq<A: serde::de::SeqAccess<'de>>(self, mut seq: A) -> Result<Value, A::Error> {
        let mut items = Vec::new();
        while let Some(v) = seq.next_element_seed(NoDupSeed)? {
            items.push(v);
        }
        Ok(Value::Array(items))
    }
    fn visit_map<A: serde::de::MapAccess<'de>>(self, mut map: A) -> Result<Value, A::Error> {
        let mut obj = serde_json::Map::new();
        while let Some(k) = map.next_key::<String>()? {
            let v = map.next_value_seed(NoDupSeed)?;
            if obj.contains_key(&k) {
                return Err(serde::de::Error::custom(format!(
                    "duplicate object key {k:?}"
                )));
            }
            obj.insert(k, v);
        }
        Ok(Value::Object(obj))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn keys_sort_by_utf16_code_units_not_code_points() {
        // U+1F600 (surrogate 0xD83D) must precede U+FB33 under UTF-16 order,
        // but follows it under code-point order.
        let v = json!({"\u{fb33}": 1, "\u{1f600}": 2});
        assert_eq!(canonical_json_v2(&v), "{\"\u{1f600}\":2,\"\u{fb33}\":1}");
    }

    #[test]
    fn numbers_follow_es6_formatting() {
        assert_eq!(canonical_json_v2(&json!(1.0)), "1");
        assert_eq!(canonical_json_v2(&json!(-0.0)), "0");
        assert_eq!(canonical_json_v2(&json!(1e21)), "1e+21");
        assert_eq!(canonical_json_v2(&json!(0.000001)), "0.000001");
        assert_eq!(canonical_json_v2(&json!(1e-7)), "1e-7");
    }

    #[test]
    fn large_integers_become_doubles() {
        // 2^53 + 1 is not exact as a double; ES6 prints the rounded value.
        assert_eq!(
            canonical_json_v2(&json!(9_007_199_254_740_993u64)),
            "9007199254740992"
        );
    }

    #[test]
    fn duplicate_keys_are_rejected_at_every_depth() {
        assert!(compute_dup("{\"a\":1,\"a\":2}").is_err());
        assert!(compute_dup("{\"x\":{\"a\":1,\"a\":2}}").is_err());
        assert!(compute_dup("{\"a\":1,\"b\":2}").is_ok());
    }

    #[test]
    fn v2_matches_legacy_on_plain_ascii_and_differs_where_rfc_differs() {
        // Plain ASCII: both canonical forms agree, so existing digests on such
        // inputs keep meaning the same thing.
        let plain = json!({"a": 1, "b": [true, null]});
        assert_eq!(
            ContentDigest::compute_json_v2(&plain).unwrap().hex(),
            ContentDigest::compute_json(&plain).unwrap().hex()
        );
        // Astral vs BMP key: legacy sorts by UTF-8 bytes, RFC 8785 by UTF-16
        // units, so the canonical bytes (and digests) must differ.
        let astral = json!({"\u{fb33}": 1, "\u{1f600}": 2});
        assert_ne!(
            ContentDigest::compute_json_v2(&astral).unwrap().hex(),
            ContentDigest::compute_json(&astral).unwrap().hex()
        );
    }

    fn compute_dup(input: &str) -> Result<ContentDigest, DigestError> {
        ContentDigest::compute_json_str_v2(input)
    }
}
