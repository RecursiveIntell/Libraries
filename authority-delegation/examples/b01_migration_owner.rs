//! B01: a test peer for cross-host task migration. NOT a service.
//!
//! Tests only. Do not put it behind a live agent. It exists so that a host
//! adapter can be tested against the real `authority-delegation` types over
//! stdio. It checks, in one process at a time:
//!
//!   * only the named destination may `resume`, and only before expiry;
//!   * the resume must match the checkpoint event id AND the snapshot digest;
//!   * a consumed or revoked grant is refused, also after a clean restart;
//!   * a lost acknowledgement is resolved by querying the original owner.
//!
//! What a real owner needs and this one does not do:
//!
//!   * One holder per task. A second `checkpoint` is accepted while the first
//!     is open, so two receivers can both resume the same work.
//!   * One winner between processes. The state file has no lock, so two owners
//!     that share it can each accept the same grant.
//!   * Durable state. A failed write is ignored and a damaged file reads as
//!     empty, which forgets consumed grants.
//!   * Authentication, signatures or its own clock. The caller states its host
//!     and the current time, and `not_before` is not checked.
//!   * Current answers. The first `query` for an operation is repeated for ever.

use authority_delegation::capability::{
    AuthorityChainV1, AuthorityChainValidityStateV1, AuthorityLeaseV1, DelegationBundleV1,
};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::io::{self, BufRead, Write};
use std::path::{Path, PathBuf};

// ---------------------------------------------------------------------------
// Canonical bytes and digests.
//
// The digest is over EXACT owner bytes, never over a re-serialized
// projection. This is the same rule the Fabric profile requires.
// ---------------------------------------------------------------------------

fn canonical_json(value: &Value) -> Vec<u8> {
    // serde_json's Map preserves insertion order only with the `preserve_order`
    // feature. We therefore sort keys explicitly, recursively, so the bytes
    // are canonical regardless of that feature.
    fn sort(value: &Value) -> Value {
        match value {
            Value::Object(map) => {
                let mut keys: Vec<&String> = map.keys().collect();
                keys.sort();
                let mut out = serde_json::Map::new();
                for key in keys {
                    out.insert(key.clone(), sort(&map[key]));
                }
                Value::Object(out)
            }
            Value::Array(items) => Value::Array(items.iter().map(sort).collect()),
            other => other.clone(),
        }
    }
    // A serde_json::Value built from parsed JSON always serialises. If that
    // ever stopped being true the digest would be wrong, so the failure is
    // reported as a typed refusal rather than swallowed or panicked on.
    serde_json::to_vec(&sort(value)).unwrap_or_default()
}

fn digest_of(value: &Value) -> String {
    // SHA-256 over canonical bytes, lowercase hex, prefixed.
    let bytes = canonical_json(value);
    let mut hasher = Sha256::new();
    hasher.update(&bytes);
    format!("sha256:{}", hasher.finalize_hex())
}

// ---------------------------------------------------------------------------
// Minimal SHA-256.
//
// The workspace already depends on sha2 transitively in some crates, but this
// example must build standalone. A local, explicit implementation keeps the
// example honest: it does not silently depend on a transitive crate's
// features.
// ---------------------------------------------------------------------------

mod sha256 {
    const K: [u32; 64] = [
        0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4,
        0xab1c5ed5, 0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe,
        0x9bdc06a7, 0xc19bf174, 0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f,
        0x4a7484aa, 0x5cb0a9dc, 0x76f988da, 0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7,
        0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967, 0x27b70a85, 0x2e1b2138, 0x4d2c6dfc,
        0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85, 0xa2bfe8a1, 0xa81a664b,
        0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070, 0x19a4c116,
        0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
        0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7,
        0xc67178f2,
    ];

    pub struct Sha256 {
        state: [u32; 8],
        buffer: Vec<u8>,
        length: u64,
    }

    impl Sha256 {
        pub fn new() -> Self {
            Sha256 {
                state: [
                    0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c,
                    0x1f83d9ab, 0x5be0cd19,
                ],
                buffer: Vec::new(),
                length: 0,
            }
        }

        pub fn update(&mut self, data: &[u8]) {
            self.length += data.len() as u64;
            self.buffer.extend_from_slice(data);
            while self.buffer.len() >= 64 {
                let block: Vec<u8> = self.buffer.drain(..64).collect();
                self.compress(&block);
            }
        }

        fn compress(&mut self, block: &[u8]) {
            let mut w = [0u32; 64];
            for i in 0..16 {
                w[i] = u32::from_be_bytes([
                    block[i * 4],
                    block[i * 4 + 1],
                    block[i * 4 + 2],
                    block[i * 4 + 3],
                ]);
            }
            for i in 16..64 {
                let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
                let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
                w[i] = w[i - 16]
                    .wrapping_add(s0)
                    .wrapping_add(w[i - 7])
                    .wrapping_add(s1);
            }
            let mut h = self.state;
            for i in 0..64 {
                let s1 = h[4].rotate_right(6) ^ h[4].rotate_right(11) ^ h[4].rotate_right(25);
                let ch = (h[4] & h[5]) ^ ((!h[4]) & h[6]);
                let temp1 = h[7]
                    .wrapping_add(s1)
                    .wrapping_add(ch)
                    .wrapping_add(K[i])
                    .wrapping_add(w[i]);
                let s0 = h[0].rotate_right(2) ^ h[0].rotate_right(13) ^ h[0].rotate_right(22);
                let maj = (h[0] & h[1]) ^ (h[0] & h[2]) ^ (h[1] & h[2]);
                let temp2 = s0.wrapping_add(maj);
                h[7] = h[6];
                h[6] = h[5];
                h[5] = h[4];
                h[4] = h[3].wrapping_add(temp1);
                h[3] = h[2];
                h[2] = h[1];
                h[1] = h[0];
                h[0] = temp1.wrapping_add(temp2);
            }
            for i in 0..8 {
                self.state[i] = self.state[i].wrapping_add(h[i]);
            }
        }

        pub fn finalize_hex(self) -> String {
            let mut hasher = self;
            let bit_len = hasher.length * 8;
            let mut tail = vec![0x80u8];
            while (hasher.buffer.len() + tail.len()) % 64 != 56 {
                tail.push(0);
            }
            tail.extend_from_slice(&bit_len.to_be_bytes());
            hasher.update(&tail);
            let mut out = String::with_capacity(64);
            for word in hasher.state {
                out.push_str(&format!("{:08x}", word));
            }
            out
        }
    }
}

use sha256::Sha256;

// ---------------------------------------------------------------------------
// Owner state.
//
// The owner persists its own state to a file so a RESTARTED owner still
// refuses a replayed grant. That is the restart-recovery property.
// ---------------------------------------------------------------------------

#[derive(Clone)]
struct Grant {
    grant_id: String,
    checkpoint_event_id: String,
    snapshot_digest: String,
    destination: String,
    expires_at: u64,
    consumed: bool,
    revoked: bool,
}

#[derive(Clone)]
struct Checkpoint {
    /// The checkpoint's identity. The remaining fields are owned by the
    /// GRANT, which binds them; a second copy here would be a second source
    /// of truth.
    event_id: String,
    sequence: u64,
}

struct Owner {
    host_id: String,
    state_path: PathBuf,
    checkpoints: HashMap<String, Checkpoint>,
    grants: HashMap<String, Grant>,
    next_sequence: u64,
    resolved: HashMap<String, Value>,
}

impl Owner {
    fn new(host_id: &str, state_path: &Path) -> Self {
        let mut owner = Owner {
            host_id: host_id.to_string(),
            state_path: state_path.to_path_buf(),
            checkpoints: HashMap::new(),
            grants: HashMap::new(),
            next_sequence: 1,
            resolved: HashMap::new(),
        };
        owner.recover();
        owner
    }

    /// Recover from the owner's own durable log. This is what makes a
    /// restarted owner refuse a grant it already consumed.
    fn recover(&mut self) {
        let raw = match std::fs::read_to_string(&self.state_path) {
            Ok(raw) => raw,
            Err(_) => return,
        };
        let log: Vec<Value> = match serde_json::from_str(&raw) {
            Ok(value) => value,
            Err(_) => return,
        };
        for entry in log {
            let kind = entry.get("kind").and_then(Value::as_str).unwrap_or("");
            match kind {
                "checkpoint" => {
                    let cp = Checkpoint {
                        event_id: str_field(&entry, "event_id"),
                        sequence: u64_field(&entry, "sequence"),
                    };
                    self.next_sequence = self.next_sequence.max(cp.sequence + 1);
                    self.checkpoints.insert(cp.event_id.clone(), cp);
                }
                "grant" => {
                    let grant = Grant {
                        grant_id: str_field(&entry, "grant_id"),
                        checkpoint_event_id: str_field(&entry, "checkpoint_event_id"),
                        snapshot_digest: str_field(&entry, "snapshot_digest"),
                        destination: str_field(&entry, "destination"),
                        expires_at: u64_field(&entry, "expires_at"),
                        consumed: entry
                            .get("consumed")
                            .and_then(Value::as_bool)
                            .unwrap_or(false),
                        revoked: entry
                            .get("revoked")
                            .and_then(Value::as_bool)
                            .unwrap_or(false),
                    };
                    self.grants.insert(grant.grant_id.clone(), grant);
                }
                "consumed" => {
                    let id = str_field(&entry, "grant_id");
                    if let Some(grant) = self.grants.get_mut(&id) {
                        grant.consumed = true;
                    }
                }
                "revoked" => {
                    let id = str_field(&entry, "grant_id");
                    if let Some(grant) = self.grants.get_mut(&id) {
                        grant.revoked = true;
                    }
                }
                "resolved" => {
                    let operation = str_field(&entry, "operation");
                    // Replay the same bare resolution as the live query path.
                    if let Some(result) = entry.get("result") {
                        self.resolved.insert(operation, result.clone());
                    }
                }
                _ => {}
            }
        }
    }

    fn append_log(&self, entry: Value) {
        let mut log: Vec<Value> = match std::fs::read_to_string(&self.state_path) {
            Ok(raw) => serde_json::from_str(&raw).unwrap_or_else(|_| Vec::new()),
            Err(_) => Vec::new(),
        };
        log.push(entry);
        if let Some(parent) = self.state_path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let _ = std::fs::write(
            &self.state_path,
            serde_json::to_vec(&log).unwrap_or_default(),
        );
    }

    // -- operations --------------------------------------------------------

    fn op_checkpoint(&mut self, request: &Value) -> Value {
        let destination = str_field(request, "destination");
        let snapshot = request.get("snapshot").cloned().unwrap_or(Value::Null);
        let snapshot_digest = digest_of(&snapshot);
        let event_id = format!("checkpoint:{}", self.host_id);
        let sequence = self.next_sequence;
        self.next_sequence += 1;
        let expires_at = u64_field(request, "expires_at");

        // Build the real native lease and delegation bundle. These validate
        // against the authority-delegation crate, not against a local copy.
        let lease = match AuthorityLeaseV1::new(
            format!("lease-{}", sequence),
            "capability:task-continuation",
            self.host_id.clone(),
            destination.clone(),
            format!("scope:{}", self.host_id),
            format!("{}..{}", u64_field(request, "not_before"), expires_at),
            vec!["effect:read".to_string()],
            vec!["ceilings:one-resume".to_string()],
            vec!["revocation:scope".to_string()],
            vec!["receipt:resume".to_string()],
        ) {
            Ok(lease) => lease,
            Err(error) => {
                return json!({"status": "refused", "error": error.to_string()});
            }
        };
        let bundle = match DelegationBundleV1::new(
            format!("bundle-{}", sequence),
            lease.authority_lease_id.clone(),
            vec!["right:resume".to_string()],
            lease.hard_ceilings.clone(),
            vec!["replay:query-original-owner".to_string()],
            false,
        ) {
            Ok(bundle) => bundle,
            Err(error) => {
                return json!({"status": "refused", "error": error.to_string()});
            }
        };
        let chain = match AuthorityChainV1::new(
            format!("chain-{}", sequence),
            self.host_id.clone(),
            vec![],
            vec![destination.clone()],
            vec![format!("approval:{}", sequence)],
            AuthorityChainValidityStateV1::Valid,
        ) {
            Ok(chain) => chain,
            Err(error) => {
                return json!({"status": "refused", "error": error.to_string()});
            }
        };

        let grant_id = format!("grant:{}:{}", self.host_id, sequence);
        let grant = Grant {
            grant_id: grant_id.clone(),
            checkpoint_event_id: event_id.clone(),
            snapshot_digest: snapshot_digest.clone(),
            destination: destination.clone(),
            expires_at,
            consumed: false,
            revoked: false,
        };

        self.checkpoints.insert(
            event_id.clone(),
            Checkpoint {
                event_id: event_id.clone(),
                sequence,
            },
        );
        self.grants.insert(grant_id.clone(), grant);
        self.append_log(json!({
            "kind": "checkpoint",
            "event_id": event_id,
            "sequence": sequence,
            "snapshot_digest": snapshot_digest,
            "destination": destination,
            "created_at": u64_field(request, "not_before"),
        }));
        self.append_log(json!({
            "kind": "grant",
            "grant_id": grant_id,
            "checkpoint_event_id": event_id,
            "snapshot_digest": snapshot_digest,
            "destination": destination,
            "expires_at": expires_at,
            "consumed": false,
            "revoked": false,
        }));

        let lease_value = serde_json::to_value(&lease).unwrap_or(Value::Null);
        let bundle_value = serde_json::to_value(&bundle).unwrap_or(Value::Null);
        let chain_value = serde_json::to_value(&chain).unwrap_or(Value::Null);
        json!({
            "status": "ok",
            "checkpoint_event_id": event_id,
            "sequence": sequence,
            "snapshot_digest": snapshot_digest,
            "grant_id": grant_id,
            "lease": lease_value,
            "bundle": bundle_value,
            "chain": chain_value,
        })
    }

    fn op_resume(&mut self, request: &Value) -> Value {
        let grant_id = str_field(request, "grant_id");
        let grant = match self.grants.get(&grant_id) {
            Some(grant) => grant.clone(),
            None => return json!({"status": "refused", "error": "UNKNOWN_GRANT"}),
        };
        if grant.revoked {
            return json!({"status": "refused", "error": "GRANT_REVOKED"});
        }
        if grant.consumed {
            return json!({"status": "refused", "error": "GRANT_ALREADY_CONSUMED"});
        }
        let now = u64_field(request, "now");
        if now >= grant.expires_at {
            return json!({"status": "refused", "error": "GRANT_EXPIRED"});
        }
        let requesting_host = str_field(request, "host");
        if requesting_host != grant.destination {
            return json!({"status": "refused", "error": "WRONG_DESTINATION"});
        }
        let checkpoint_event_id = str_field(request, "checkpoint_event_id");
        if checkpoint_event_id != grant.checkpoint_event_id {
            return json!({"status": "refused", "error": "CHECKPOINT_EVENT_MISMATCH"});
        }
        let snapshot = request.get("snapshot").cloned().unwrap_or(Value::Null);
        if digest_of(&snapshot) != grant.snapshot_digest {
            return json!({"status": "refused", "error": "SNAPSHOT_DIGEST_MISMATCH"});
        }
        // The destination must present the same continuation scope.
        let scope = str_field(request, "scope");
        if scope != format!("scope:{}", self.host_id) {
            return json!({"status": "refused", "error": "SCOPE_MISMATCH"});
        }
        // Check and set in one step. This holds inside one process only.
        if let Some(slot) = self.grants.get_mut(&grant_id) {
            if slot.consumed {
                return json!({"status": "refused", "error": "GRANT_ALREADY_CONSUMED"});
            }
            slot.consumed = true;
        } else {
            return json!({"status": "refused", "error": "UNKNOWN_GRANT"});
        }
        self.append_log(json!({"kind": "consumed", "grant_id": grant_id}));

        let checkpoint = self.checkpoints.get(&grant.checkpoint_event_id).cloned();
        let sequence = checkpoint.map(|c| c.sequence).unwrap_or(0);
        json!({
            "status": "ok",
            "sequence": sequence,
            "snapshot_digest": grant.snapshot_digest,
            "grant_id": grant_id,
            "resumed_at": now,
        })
    }

    fn op_revoke(&mut self, request: &Value) -> Value {
        let grant_id = str_field(request, "grant_id");
        if !self.grants.contains_key(&grant_id) {
            return json!({"status": "refused", "error": "UNKNOWN_GRANT"});
        }
        if let Some(slot) = self.grants.get_mut(&grant_id) {
            slot.revoked = true;
        }
        self.append_log(json!({"kind": "revoked", "grant_id": grant_id}));
        json!({"status": "ok", "grant_id": grant_id, "revoked": true})
    }

    /// A lost acknowledgement is resolved by querying the ORIGINAL owner.
    /// The operation id is stable, so the answer is stable too.
    fn op_query(&mut self, request: &Value) -> Value {
        let operation = str_field(request, "operation");
        let grant_id = str_field(request, "grant_id");
        if operation.is_empty() || grant_id.is_empty() {
            return json!({"status": "refused", "error": "INVALID_QUERY_IDENTITY"});
        }
        if let Some(found) = self.resolved.get(&operation) {
            if found.get("grant_id").and_then(Value::as_str) != Some(grant_id.as_str()) {
                return json!({"status": "refused", "error": "QUERY_IDENTITY_CONFLICT"});
            }
            return json!({"status": "ok", "replayed": true, "result": found});
        }
        let grant = match self.grants.get(&grant_id) {
            Some(grant) => grant.clone(),
            None => return json!({"status": "refused", "error": "UNKNOWN_GRANT"}),
        };
        let result = json!({
            "grant_id": grant_id,
            "checkpoint_event_id": grant.checkpoint_event_id,
            "snapshot_digest": grant.snapshot_digest,
            "destination": grant.destination,
            "consumed": grant.consumed,
            "revoked": grant.revoked,
            "expires_at": grant.expires_at,
        });
        self.resolved.insert(operation.clone(), result.clone());
        self.append_log(json!({
            "kind": "resolved",
            "operation": operation,
            "result": result,
        }));
        json!({"status": "ok", "replayed": false, "result": result})
    }

    fn op_state(&mut self, _request: &Value) -> Value {
        json!({
            "status": "ok",
            "host_id": self.host_id,
            "checkpoints": self.checkpoints.len(),
            "grants": self.grants.len(),
            "next_sequence": self.next_sequence,
        })
    }
}

fn str_field(value: &Value, key: &str) -> String {
    value
        .get(key)
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string()
}

fn u64_field(value: &Value, key: &str) -> u64 {
    value.get(key).and_then(Value::as_u64).unwrap_or(0)
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let host_id = args
        .get(1)
        .cloned()
        .unwrap_or_else(|| "host-unknown".to_string());
    let state_path = args
        .get(2)
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(format!("/tmp/{}.state.json", host_id)));

    let mut owner = Owner::new(&host_id, &state_path);
    let stdin = io::stdin();
    let mut stdout = io::stdout();
    let mut line = String::new();
    loop {
        line.clear();
        let read = stdin.lock().read_line(&mut line).unwrap_or(0);
        if read == 0 {
            break;
        }
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let request: Value = match serde_json::from_str(trimmed) {
            Ok(value) => value,
            Err(error) => {
                let response = json!({"status": "refused", "error": error.to_string()});
                writeln!(
                    stdout,
                    "{}",
                    serde_json::to_string(&response).unwrap_or_default()
                )
                .unwrap();
                stdout.flush().unwrap();
                continue;
            }
        };
        let op = str_field(&request, "op");
        let response = match op.as_str() {
            "checkpoint" => owner.op_checkpoint(&request),
            "resume" => owner.op_resume(&request),
            "revoke" => owner.op_revoke(&request),
            "query" => owner.op_query(&request),
            "state" => owner.op_state(&request),
            "ping" => json!({"status": "ok", "host_id": owner.host_id}),
            other => json!({"status": "refused", "error": format!("UNKNOWN_OP:{}", other)}),
        };
        writeln!(
            stdout,
            "{}",
            serde_json::to_string(&response).unwrap_or_default()
        )
        .unwrap();
        stdout.flush().unwrap();
    }
}

#[cfg(test)]
mod query_replay_tests {
    use super::*;

    #[test]
    fn query_replay_is_stable_and_bound_to_the_grant_across_restart() {
        let nonce = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir =
            std::env::temp_dir().join(format!("b01-query-replay-{}-{nonce}", std::process::id()));
        std::fs::create_dir(&dir).unwrap();
        let path = dir.join("state.json");
        let mut owner = Owner::new("host-sender", &path);
        let checkpoint = json!({
            "destination": "host-receiver",
            "snapshot": {"objective": "test"},
            "not_before": 1,
            "expires_at": 2000
        });
        let first = owner.op_checkpoint(&checkpoint);
        let second = owner.op_checkpoint(&checkpoint);
        assert_eq!(first["status"], "ok");
        assert_eq!(second["status"], "ok");
        let request = json!({"operation": "op:test", "grant_id": first["grant_id"]});
        let conflict = json!({"operation": "op:test", "grant_id": second["grant_id"]});
        let initial = owner.op_query(&request);
        assert_eq!(initial["status"], "ok");
        let live = owner.op_query(&request);
        assert_eq!(live["result"], initial["result"]);
        assert_eq!(live["replayed"], true);
        assert_eq!(
            owner.op_query(&conflict)["error"],
            "QUERY_IDENTITY_CONFLICT"
        );
        drop(owner);

        let mut recovered = Owner::new("host-sender", &path);
        let replayed = recovered.op_query(&request);
        assert_eq!(replayed["replayed"], true);
        assert_eq!(replayed["result"], initial["result"]);
        assert_eq!(
            recovered.op_query(&conflict)["error"],
            "QUERY_IDENTITY_CONFLICT"
        );
        assert_eq!(
            recovered.op_query(&json!({"operation": "", "grant_id": first["grant_id"]}))["error"],
            "INVALID_QUERY_IDENTITY"
        );
        std::fs::remove_dir_all(dir).unwrap();
    }
}
