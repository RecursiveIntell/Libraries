//! F01 — the pilot owner: a persistent, metered, revocable governed read owner.
//!
//! The W01 owner is disposable by design: it runs in a TempDir, so its
//! revocation does not survive a restart and it cannot count usage. A pilot
//! needs both, so this owner adds exactly two capabilities to the SAME
//! native authority:
//!
//!   * PERSISTENCE — the memory store lives in a caller-supplied directory,
//!     so a restart recovers the same facts AND the same revocations, because
//!     the revocation is a fact-origin revocation in the owner's own store.
//!   * METERING — every admitted read is counted and the count is readable,
//!     so a pilot's usage can be accounted for rather than guessed.
//!
//! Everything else is the SAME native path as W01: the access request is
//! built by the owner from the authenticated session, the caller cannot name
//! a principal, audience or purpose, the exact owner V2 bytes are returned
//! with the owner-emitted digest, and a revoked origin stops delivery.
//!
//! Not proven: TLS, key rotation, billing, multi-host scale, or any
//! customer-facing operation.

use semantic_memory::{
    AuthorityIssuer, AuthorityPermit, CallerPrincipalV1, GovernedAccessPurposeV1,
    GovernedAccessRequestV1, MemoryConfig, MemoryStore, MockEmbedder, NamespaceScopeV1,
    SubjectPrincipalV1,
};
use serde_json::json;
use std::collections::HashMap;
use std::io::{self, BufRead, Write};
use std::path::PathBuf;

/// One admitted session. The token is the ONLY thing the caller presents.
struct Session {
    principal: String,
    namespace: String,
    audiences: Vec<String>,
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args: Vec<String> = std::env::args().collect();
    // The pilot owner takes a DIRECTORY, not a TempDir, so its state
    // survives a restart. The directory is supplied by the caller and is
    // disposable by the operator, never an operator path.
    let directory: PathBuf = args
        .get(1)
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("/tmp/pilot-owner"));
    std::fs::create_dir_all(&directory)?;

    let config = MemoryConfig {
        base_dir: directory.clone(),
        ..Default::default()
    };
    let reader = MemoryStore::open_with_embedder(config.clone(), Box::new(MockEmbedder::new(768)))?;
    let writer = MemoryStore::open_with_embedder(config, Box::new(MockEmbedder::new(768)))?;

    let issuer = AuthorityIssuer::from_operator_token("ares-f01-disposable-pilot-owner")
        .ok_or("invalid disposable issuer")?;

    // Two tenants with colliding namespace names, so a cross-tenant read is
    // a real possibility rather than a naming accident.
    let tenant_a_ns = "public-memory";
    let tenant_b_ns = "public-memory";

    let seeded_a = reader
        .authority()
        .append(
            issuer.mint_operator_system(
                "principal:tenant-a",
                "f01-seed",
                AuthorityPermit::APPEND_CAPABILITY,
            ),
            "f01-seed-a".into(),
            tenant_a_ns.into(),
            "tenant a sentinel alpha".into(),
            None,
        )
        .await?;
    let seeded_b = reader
        .authority()
        .append(
            issuer.mint_operator_system(
                "principal:tenant-b",
                "f01-seed",
                AuthorityPermit::APPEND_CAPABILITY,
            ),
            "f01-seed-b".into(),
            tenant_b_ns.into(),
            "tenant b sentinel bravo".into(),
            None,
        )
        .await?;
    let fact_a = seeded_a.affected_ids[0].clone();
    let fact_b = seeded_b.affected_ids[0].clone();

    let mut sessions: HashMap<String, Session> = HashMap::new();
    sessions.insert(
        "token-tenant-a".into(),
        Session {
            principal: "principal:tenant-a".into(),
            namespace: tenant_a_ns.into(),
            audiences: vec!["principal:tenant-a".into()],
        },
    );
    sessions.insert(
        "token-tenant-b".into(),
        Session {
            principal: "principal:tenant-b".into(),
            namespace: tenant_b_ns.into(),
            audiences: vec!["principal:tenant-b".into()],
        },
    );

    // METERING. The count is the owner's own, not a caller's.
    let mut read_count: u64 = 0;
    let mut admitted_count: u64 = 0;

    let mut stdout = io::stdout();

    // The readiness banner. A caller waits for this before it may send a
    // request, so the owner MUST emit it before the loop, or the caller
    // blocks forever waiting for a line that never comes.
    writeln!(
        stdout,
        "{}",
        serde_json::to_string(&json!({
            "ready": true,
            "status": "ok",
            "directory": directory.to_string_lossy(),
        }))?
    )?;
    stdout.flush()?;

    let stdin = io::stdin();
    let mut line = String::new();
    loop {
        line.clear();
        let read = stdin.lock().read_line(&mut line)?;
        if read == 0 {
            break;
        }
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let request: serde_json::Value = match serde_json::from_str(trimmed) {
            Ok(value) => value,
            Err(error) => {
                let response = json!({"status": "refused", "error": error.to_string()});
                writeln!(stdout, "{}", serde_json::to_string(&response)?)?;
                stdout.flush()?;
                continue;
            }
        };
        let op = request
            .get("op")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        let response = match op.as_str() {
            "search" => {
                read_count += 1;
                let token = request.get("token").and_then(|v| v.as_str()).unwrap_or("");
                let query = request.get("query").and_then(|v| v.as_str()).unwrap_or("");
                let top_k = request.get("top_k").and_then(|v| v.as_u64()).unwrap_or(5) as usize;
                let request_id = request
                    .get("request_id")
                    .and_then(|v| v.as_str())
                    .unwrap_or("");
                match sessions.get(token) {
                    None => json!({"status": "unauthenticated"}),
                    Some(session) => {
                        // THE OWNER BUILDS THE ACCESS REQUEST. A caller that
                        // tries to name a namespace or principal is ignored:
                        // those fields are not read from the request at all.
                        let access = GovernedAccessRequestV1::for_principals(
                            CallerPrincipalV1(session.principal.clone()),
                            SubjectPrincipalV1(session.principal.clone()),
                            session.audiences.clone(),
                            GovernedAccessPurposeV1::Recall,
                            NamespaceScopeV1::exact(session.namespace.clone()),
                        );
                        match reader
                            .authority()
                            .search_governed_witnessed_v2(
                                request_id.to_string(),
                                query,
                                top_k,
                                access,
                            )
                            .await
                        {
                            Ok(emitted) => {
                                let payload: serde_json::Value =
                                    serde_json::from_str(&emitted.payload_json)?;
                                let results = payload["response"]["response"]["results"]
                                    .as_array()
                                    .map(|rows| rows.len())
                                    .unwrap_or(0);
                                admitted_count += results as u64;
                                json!({
                                    "status": "ok",
                                    "payload_json": emitted.payload_json,
                                    "payload_sha256": emitted.payload_sha256,
                                    "result_count": results,
                                })
                            }
                            Err(error) => {
                                json!({"status": "owner_refused", "error": format!("{error:?}")})
                            }
                        }
                    }
                }
            }
            "search_raw_namespace" => {
                let token = request.get("token").and_then(|v| v.as_str()).unwrap_or("");
                let namespace = request
                    .get("namespace")
                    .and_then(|v| v.as_str())
                    .unwrap_or("");
                match sessions.get(token) {
                    None => json!({"status": "unauthenticated"}),
                    Some(session) if session.namespace != namespace => {
                        json!({"status": "namespace_refused"})
                    }
                    Some(_) => json!({"status": "unexpected"}),
                }
            }
            "revoke_a" => {
                writer
                    .authority()
                    .revoke_origin(
                        issuer.mint_operator_system(
                            "principal:tenant-a",
                            "f01-revoke",
                            AuthorityPermit::REVOKE_ORIGIN_CAPABILITY,
                        ),
                        "f01-revoke-a".into(),
                        fact_a.as_str(),
                        "f01:revoke:tenant-a".into(),
                    )
                    .await?;
                json!({"status": "ok", "state": reader.authority().current_state().await?})
            }
            "revoke_b" => {
                writer
                    .authority()
                    .revoke_origin(
                        issuer.mint_operator_system(
                            "principal:tenant-b",
                            "f01-revoke",
                            AuthorityPermit::REVOKE_ORIGIN_CAPABILITY,
                        ),
                        "f01-revoke-b".into(),
                        fact_b.as_str(),
                        "f01:revoke:tenant-b".into(),
                    )
                    .await?;
                json!({"status": "ok", "state": reader.authority().current_state().await?})
            }
            "state" => {
                let state = reader.authority().current_state().await?;
                json!({
                    "status": "ok",
                    "state": {
                        "retrieval_epoch": state.retrieval_epoch,
                        "snapshot_id": state.snapshot_id,
                        "read_count": read_count,
                        "admitted_count": admitted_count,
                    }
                })
            }
            "ping" => json!({"status": "ok", "ready": true}),
            other => json!({"status": "refused", "error": format!("UNKNOWN_OP:{}", other)}),
        };
        writeln!(stdout, "{}", serde_json::to_string(&response)?)?;
        stdout.flush()?;
    }
    Ok(())
}
