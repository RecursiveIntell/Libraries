//! Core bitemporal types.

use chrono::{DateTime, Utc};
#[cfg(feature = "schema")]
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

/// A globally unique record identifier.
pub type RecordId = String;

/// A bitemporal record.
///
/// Type parameter `T` is the domain value being recorded.
/// The record carries two orthogonal timelines:
/// - `valid_time`: when the value is true in the domain (business time)
/// - `recorded_time`: when the system captured the value (system time)
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(JsonSchema))]
#[cfg_attr(
    feature = "schema",
    schemars(bound = "T: ::schemars::JsonSchema + Default")
)]
pub struct BitemporalRecord<T = ()> {
    /// Unique identifier for this record (stable across versions).
    /// Used to link superseding records.
    pub id: RecordId,

    /// Valid time — when this record's value is true in the domain.
    /// Backward-bounded (valid_time is set to the moment the fact became true).
    pub valid_time: DateTime<Utc>,

    /// Recorded time — when this record was inserted into the system.
    /// Forward-bounded (recorded_time is the moment of system insertion).
    pub recorded_time: DateTime<Utc>,

    /// The domain value this record captures. Defaults to `T::default()`
    /// when missing from the wire format — both with and without the
    /// `schema` feature. The schema feature adds `T: Default` to the
    /// schemars bound, which is also the bound `serde(default)` requires.
    #[serde(default)]
    pub value: T,
}

impl<T> BitemporalRecord<T> {
    /// Map the value of this record through a function, preserving temporal fields.
    pub fn map<U>(self, f: impl FnOnce(T) -> U) -> BitemporalRecord<U> {
        BitemporalRecord {
            id: self.id,
            valid_time: self.valid_time,
            recorded_time: self.recorded_time,
            value: f(self.value),
        }
    }

    /// Returns the record's ID.
    pub fn id(&self) -> &str {
        &self.id
    }

    /// Returns the valid time (when the value is true in the domain).
    pub fn valid_time(&self) -> DateTime<Utc> {
        self.valid_time
    }

    /// Returns the recorded time (when the system captured this).
    pub fn recorded_time(&self) -> DateTime<Utc> {
        self.recorded_time
    }
}

/// Reference to the record that was superseded by a supersession event.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(JsonSchema))]
pub struct SupersessionTarget {
    /// ID of the record that was superseded.
    pub superseded_id: RecordId,
    /// Recorded time of the superseded record.
    pub superseded_recorded_time: DateTime<Utc>,
}

/// Receipt for a supersession event.
///
/// Cryptographically identifies both the superseded record and the superseding record,
/// providing an auditable chain of custody.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(JsonSchema))]
pub struct SupersessionReceipt {
    /// ID of the record that superseded another.
    pub superseding_id: RecordId,
    /// Recorded time of the superseding record.
    pub superseding_recorded_time: DateTime<Utc>,
    /// The target that was superseded.
    pub superseded: SupersessionTarget,
    /// SHA-256 digest of the superseding record content (for integrity verification).
    pub superseding_digest: String,
    /// SHA-256 digest of the superseded record content (for integrity verification).
    pub superseded_digest: String,
    /// SHA-256 digest of the receipt itself (self-checksum).
    pub receipt_digest: String,
}

impl SupersessionReceipt {
    /// Create a new supersession receipt from superseded and superseding records.
    ///
    /// The value type is `()`, whose serialization is infallible, so this
    /// constructor cannot fail. Generic values must use
    /// [`SupersessionReceipt::new_with_values`], which returns the error.
    pub fn new(superseded: BitemporalRecord, superseding: BitemporalRecord) -> Self {
        // `()` serializes to JSON `null` unconditionally, so this is the same
        // canonical digest as `new_with_values` without an error path.
        let superseded_digest = Self::digest_unit_record(&superseded);
        let superseding_digest = Self::digest_unit_record(&superseding);
        let receipt_content = format!(
            "supersession:v1:{}:{}:{}:{}:{}:{}",
            superseding.id,
            superseding.recorded_time.timestamp(),
            superseded.id,
            superseded.recorded_time.timestamp(),
            superseding_digest,
            superseded_digest
        );
        let receipt_digest = format!("{:x}", Sha256::digest(receipt_content.as_bytes()));
        Self {
            superseding_id: superseding.id.clone(),
            superseding_recorded_time: superseding.recorded_time,
            superseded: SupersessionTarget {
                superseded_id: superseded.id.clone(),
                superseded_recorded_time: superseded.recorded_time,
            },
            superseding_digest,
            superseded_digest,
            receipt_digest,
        }
    }

    fn digest_unit_record(record: &BitemporalRecord) -> String {
        let content = format!(
            "record:v2:{}:{}:{}:{}:{}",
            record.id,
            record.valid_time.timestamp(),
            record.recorded_time.timestamp(),
            "null".len(),
            "null"
        );
        format!("{:x}", Sha256::digest(content.as_bytes()))
    }

    /// Create a supersession receipt that also binds the domain values of both
    /// records. `new` only accepts `BitemporalRecord<()>` and hashes id +
    /// timestamps, so value changes were invisible to the receipt; this
    /// constructor includes a canonical JSON digest of each value.
    pub fn new_with_values<T: Serialize>(
        superseded: &BitemporalRecord<T>,
        superseding: &BitemporalRecord<T>,
    ) -> Result<Self, serde_json::Error> {
        let superseded_digest = Self::digest_record_with_value(superseded)?;
        let superseding_digest = Self::digest_record_with_value(superseding)?;

        let receipt_content = format!(
            "supersession:v1:{}:{}:{}:{}:{}:{}",
            superseding.id,
            superseding.recorded_time.timestamp(),
            superseded.id,
            superseded.recorded_time.timestamp(),
            superseding_digest,
            superseded_digest
        );
        let receipt_digest = format!("{:x}", Sha256::digest(receipt_content.as_bytes()));

        Ok(Self {
            superseding_id: superseding.id.clone(),
            superseding_recorded_time: superseding.recorded_time,
            superseded: SupersessionTarget {
                superseded_id: superseded.id.clone(),
                superseded_recorded_time: superseded.recorded_time,
            },
            superseding_digest,
            superseded_digest,
            receipt_digest,
        })
    }

    fn digest_record_with_value<T: Serialize>(
        record: &BitemporalRecord<T>,
    ) -> Result<String, serde_json::Error> {
        let value = canonical_value_json(&record.value)?;
        let content = format!(
            "record:v2:{}:{}:{}:{}:{}",
            record.id,
            record.valid_time.timestamp(),
            record.recorded_time.timestamp(),
            value.len(),
            value
        );
        Ok(format!("{:x}", Sha256::digest(content.as_bytes())))
    }
}

/// Canonical JSON of a value: object keys sorted recursively so that map
/// iteration order cannot change the digest.
///
/// Fails closed: a value that cannot be serialized is an error, never a
/// sentinel string. A sentinel would let two different unserializable values
/// hash identically and make a failure look like valid data (M-02).
fn canonical_value_json<T: Serialize>(value: &T) -> Result<String, serde_json::Error> {
    fn sort(v: serde_json::Value) -> serde_json::Value {
        use serde_json::Value;
        match v {
            Value::Object(m) => {
                let mut entries: Vec<_> = m.into_iter().collect();
                entries.sort_by(|a, b| a.0.cmp(&b.0));
                Value::Object(entries.into_iter().map(|(k, v)| (k, sort(v))).collect())
            }
            Value::Array(a) => Value::Array(a.into_iter().map(sort).collect()),
            other => other,
        }
    }
    serde_json::to_value(value).map(|v| sort(v).to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_record_temporal_fields() {
        let now = Utc::now();
        let record = BitemporalRecord::<String> {
            id: "test1".to_string(),
            valid_time: now,
            recorded_time: now,
            value: "hello".to_string(),
        };
        assert_eq!(record.id(), "test1");
        assert_eq!(record.valid_time(), now);
        assert_eq!(record.recorded_time(), now);
    }

    #[test]
    fn test_supersession_receipt_digest() {
        let now = Utc::now();
        let superseded = BitemporalRecord {
            id: "v1".to_string(),
            valid_time: now,
            recorded_time: now,
            value: (),
        };
        let superseding = BitemporalRecord {
            id: "v2".to_string(),
            valid_time: now,
            recorded_time: now,
            value: (),
        };
        let receipt = SupersessionReceipt::new(superseded, superseding);
        assert!(!receipt.receipt_digest.is_empty());
        assert_eq!(receipt.superseded.superseded_id, "v1");
        assert_eq!(receipt.superseding_id, "v2");
    }

    /// A value whose serialization always fails.
    struct Unserializable(&'static str);

    impl Serialize for Unserializable {
        fn serialize<S: serde::Serializer>(&self, _: S) -> Result<S::Ok, S::Error> {
            Err(serde::ser::Error::custom(self.0))
        }
    }

    fn record_with<T: Serialize>(value: T) -> BitemporalRecord<T> {
        let now = Utc::now();
        BitemporalRecord {
            id: "rec-1".to_string(),
            valid_time: now,
            recorded_time: now,
            value,
        }
    }

    #[test]
    fn unserializable_value_refuses_the_receipt_instead_of_hashing_a_sentinel() {
        let superseded = record_with(Unserializable("first"));
        let superseding = record_with(Unserializable("second"));
        let result = SupersessionReceipt::new_with_values(&superseded, &superseding);
        assert!(
            result.is_err(),
            "an unserializable value must not produce a receipt"
        );
    }

    #[test]
    fn distinct_unserializable_values_do_not_collapse_to_one_digest() {
        // Before the fix both values hashed to the same "<unserializable>"
        // sentinel. Now both are refused; neither yields a digest at all.
        let a = canonical_value_json(&Unserializable("alpha"));
        let b = canonical_value_json(&Unserializable("beta"));
        assert!(a.is_err() && b.is_err());
        assert_ne!(a.unwrap_err().to_string(), b.unwrap_err().to_string());
    }

    #[test]
    fn unit_constructor_digest_matches_generic_path() {
        let now = Utc::now();
        let superseded = BitemporalRecord::<()> {
            id: "rec-1".to_string(),
            valid_time: now,
            recorded_time: now,
            value: (),
        };
        let superseding = BitemporalRecord::<()> {
            id: "rec-1".to_string(),
            valid_time: now,
            recorded_time: now,
            value: (),
        };
        let direct = SupersessionReceipt::new(superseded.clone(), superseding.clone());
        let generic = SupersessionReceipt::new_with_values(&superseded, &superseding).unwrap();
        assert_eq!(direct.receipt_digest, generic.receipt_digest);
        assert_eq!(direct.superseding_digest, generic.superseding_digest);
        assert_eq!(direct.superseded_digest, generic.superseded_digest);
    }
}
