//! Codec decision types and profile definitions.

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use crate::degradation::DegradationReceipt;
use crate::receipt::ExactFallbackReceipt;

/// Codec profiles available for governance selection.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum CodecProfile {
    /// Uncompressed representation
    Raw,
    /// 8-bit quantization
    Q8,
    /// 4-bit quantization
    Q4,
    /// Turbo-quant accelerated codec
    Turbo,
    /// Fibonacci-weighted precision codec
    Fib,
}

impl CodecProfile {
    /// Returns the default degradation threshold for this profile.
    pub fn default_degradation_threshold(&self) -> f64 {
        match self {
            CodecProfile::Raw => 0.0,
            CodecProfile::Q8 => 0.05,
            CodecProfile::Q4 => 0.10,
            CodecProfile::Turbo => 0.08,
            CodecProfile::Fib => 0.03,
        }
    }

    /// Returns true if this is a high-fidelity profile.
    pub fn is_high_fidelity(&self) -> bool {
        matches!(self, CodecProfile::Raw | CodecProfile::Fib)
    }

    /// Returns estimated compression ratio for this profile.
    pub fn estimated_compression_ratio(&self) -> f64 {
        match self {
            CodecProfile::Raw => 1.0,
            CodecProfile::Q8 => 2.0,
            CodecProfile::Q4 => 4.0,
            CodecProfile::Turbo => 3.0,
            CodecProfile::Fib => 2.5,
        }
    }
}

impl std::fmt::Display for CodecProfile {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            CodecProfile::Raw => write!(f, "raw"),
            CodecProfile::Q8 => write!(f, "q8"),
            CodecProfile::Q4 => write!(f, "q4"),
            CodecProfile::Turbo => write!(f, "turbo"),
            CodecProfile::Fib => write!(f, "fib"),
        }
    }
}

/// Outcome of policy evaluation containing selected codec and metadata.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CodecDecision {
    /// Selected codec profile
    pub codec: CodecProfile,

    /// True if exact fallback was triggered (compressed to raw)
    pub exact_fallback: bool,

    /// Routing allowance or selected profile threshold; not measured degradation.
    pub degradation_budget: f64,

    /// Receipt containing detailed tracking information
    pub receipt: CodecReceipt,
}

/// Reason for a direct, pre-compression policy selection.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DirectSelectionReason {
    /// The selected profile's heuristic threshold exceeds the policy limit.
    /// This is not an observation of actual degradation.
    PolicyDegradationLimit,
}

/// Receipt variants for codec decisions.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(untagged)]
pub enum CodecReceipt {
    /// Exact fallback receipt when degrading from compressed to raw
    ExactFallback(ExactFallbackReceipt),

    /// Degradation receipt when moving between non-raw profiles
    Degradation(DegradationReceipt),

    /// Direct encoding without fallback
    Direct {
        /// Timestamp of decision
        timestamp: DateTime<Utc>,
        /// Profile selected
        profile: CodecProfile,
        /// Optional reason for a pre-compression policy selection.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        selection_reason: Option<DirectSelectionReason>,
    },
}

impl CodecDecision {
    /// Create a direct codec decision without fallback.
    pub fn direct(codec: CodecProfile, degradation_budget: f64) -> Self {
        Self {
            codec,
            exact_fallback: false,
            degradation_budget,
            receipt: CodecReceipt::Direct {
                timestamp: Utc::now(),
                profile: codec,
                selection_reason: None,
            },
        }
    }

    /// Create a direct decision with an explicit pre-compression reason.
    pub fn direct_with_reason(
        codec: CodecProfile,
        degradation_budget: f64,
        reason: DirectSelectionReason,
    ) -> Self {
        let mut decision = Self::direct(codec, degradation_budget);
        if let CodecReceipt::Direct {
            selection_reason, ..
        } = &mut decision.receipt
        {
            *selection_reason = Some(reason);
        }
        decision
    }

    /// Create a codec decision with exact fallback.
    pub fn with_exact_fallback(
        codec: CodecProfile,
        degradation_budget: f64,
        receipt: ExactFallbackReceipt,
    ) -> Self {
        Self {
            codec,
            exact_fallback: true,
            degradation_budget,
            receipt: CodecReceipt::ExactFallback(receipt),
        }
    }

    /// Create a codec decision with degradation between profiles.
    pub fn with_degradation(
        codec: CodecProfile,
        degradation_budget: f64,
        receipt: DegradationReceipt,
    ) -> Self {
        Self {
            codec,
            exact_fallback: false,
            degradation_budget,
            receipt: CodecReceipt::Degradation(receipt),
        }
    }

    /// Returns true if this decision involved any form of fallback.
    pub fn had_fallback(&self) -> bool {
        self.exact_fallback || matches!(self.receipt, CodecReceipt::Degradation(_))
    }

    /// Returns the effective profile after any fallback.
    pub fn effective_profile(&self) -> CodecProfile {
        self.codec
    }
}

impl Default for CodecDecision {
    fn default() -> Self {
        Self::direct(CodecProfile::Raw, 0.0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn codec_profile_ordering() {
        assert!(CodecProfile::Raw.is_high_fidelity());
        assert!(CodecProfile::Fib.is_high_fidelity());
        assert!(!CodecProfile::Q4.is_high_fidelity());
    }

    #[test]
    fn codec_decision_direct() {
        let decision = CodecDecision::direct(CodecProfile::Q8, 0.05);
        assert_eq!(decision.codec, CodecProfile::Q8);
        assert!(!decision.exact_fallback);
        assert!(!decision.had_fallback());
    }

    #[test]
    fn direct_receipt_legacy_and_reasoned_roundtrip() {
        let legacy = serde_json::json!({"timestamp": "2026-01-01T00:00:00Z", "profile": "raw"});
        let parsed: CodecReceipt = serde_json::from_value(legacy.clone()).unwrap();
        assert_eq!(serde_json::to_value(&parsed).unwrap(), legacy);

        let reasoned = CodecDecision::direct_with_reason(
            CodecProfile::Raw,
            0.0,
            DirectSelectionReason::PolicyDegradationLimit,
        );
        let serialized = serde_json::to_value(&reasoned.receipt).unwrap();
        let decoded: CodecReceipt = serde_json::from_value(serialized.clone()).unwrap();
        assert_eq!(serde_json::to_value(decoded).unwrap(), serialized);
    }

    #[test]
    fn legacy_direct_reader_does_not_preserve_new_reason() {
        // Models the old Direct wire shape: older serde readers ignore unknown
        // fields. This is a compatibility limit, not a durable reason channel.
        #[derive(Serialize, Deserialize)]
        struct LegacyDirect {
            timestamp: DateTime<Utc>,
            profile: CodecProfile,
        }
        let receipt = CodecDecision::direct_with_reason(
            CodecProfile::Raw,
            0.0,
            DirectSelectionReason::PolicyDegradationLimit,
        );
        let new_wire = serde_json::to_value(receipt.receipt).unwrap();
        let old_reader: LegacyDirect = serde_json::from_value(new_wire).unwrap();
        let projected = serde_json::to_value(old_reader).unwrap();
        assert!(projected.get("selection_reason").is_none());
    }

    #[test]
    fn compression_ratios() {
        assert_eq!(CodecProfile::Raw.estimated_compression_ratio(), 1.0);
        assert_eq!(CodecProfile::Q4.estimated_compression_ratio(), 4.0);
        assert_eq!(CodecProfile::Turbo.estimated_compression_ratio(), 3.0);
    }
}
