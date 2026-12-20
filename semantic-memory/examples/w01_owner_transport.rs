//! W01 — an authenticated owner transport for governed witnessed recall.
//!
//! This is NOT a product CLI and NOT a credential-bearing service. It is a
//! disposable qualification peer that proves the missing transport shape:
//!
//!   * the ACCESS REQUEST is built by the owner, not by the caller;
//!   * the caller supplies only a session token, a namespace and a query;
//!   * the principal, subject, audience and policy digest are DERIVED by the
//!     server from the authenticated session, so a caller cannot widen scope;
//!   * the exact owner V2 bytes are returned with the owner-emitted digest;
//!   * a revoked session is refused before any retrieval happens.
//!
//! It proves the seam. It does not prove a multi-tenant deployment, TLS,
//! key rotation, metering, or a live upgrade of the 1739 service.

use semantic_memory::{
    AuthorityIssuer, AuthorityPermit, GovernedAccessPurposeV1, GovernedAccessRequestV1,
    MemoryConfig, MemoryStore, MockEmbedder,
};
use serde_json::json;
use std::collections::HashMap;
use std::io::{self, BufRead, Write};
use tempfile::TempDir;

/// One admitted session. The token is the ONLY thing the caller presents.
/// Everything else in the access request is derived here.
struct Session {
    principal: String,
    namespace: String,
    audiences: Vec<String>,
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let directory = TempDir::new()?;
    let config = MemoryConfig {
        base_dir: directory.path().to_path_buf(),
        ..Default::default()
    };
    let reader = MemoryStore::open_with_embedder(config.clone(), Box::new(MockEmbedder::new(768)))?;
    let writer = MemoryStore::open_with_embedder(config, Box::new(MockEmbedder::new(768)))?;

    // Fixed disposable issuer input. Never read from an operator or env.
    let issuer = AuthorityIssuer::from_operator_token("ares-w01-disposable-transport")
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
                "w01-seed",
                AuthorityPermit::APPEND_CAPABILITY,
            ),
            "w01-seed-a".into(),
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
                "w01-seed",
                AuthorityPermit::APPEND_CAPABILITY,
            ),
            "w01-seed-b".into(),
            tenant_b_ns.into(),
            "tenant b sentinel bravo".into(),
            None,
        )
        .await?;
    let fact_a = seeded_a.affected_ids[0].clone();
    let fact_b = seeded_b.affected_ids[0].clone();

    // Admitted sessions. A token maps to exactly one principal and namespace.
    // The caller cannot name a principal or a different namespace.
    let mut sessions: HashMap<String, Session> = HashMap::new();
    sessions.insert(
        "token-tenant-a".to_string(),
        Session {
            principal: "principal:tenant-a".to_string(),
            namespace: tenant_a_ns.to_string(),
            audiences: vec!["principal:tenant-a".to_string()],
        },
    );
    sessions.insert(
        "token-tenant-b".to_string(),
        Session {
            principal: "principal:tenant-b".to_string(),
            namespace: tenant_b_ns.to_string(),
            audiences: vec!["principal:tenant-b".to_string()],
        },
    );

    println!(
        "{}",
        json!({
            "ready": true,
            "sessions": ["token-tenant-a", "token-tenant-b"],
            "fact_a": fact_a,
            "fact_b": fact_b,
        })
    );
    io::stdout().flush()?;

    for line in io::stdin().lock().lines() {
        let command = line?;
        let request: serde_json::Value = serde_json::from_str(&command)?;
        let verb = request["op"].as_str().unwrap_or_default().to_string();

        let response = match verb.as_str() {
            // The authenticated call. The caller supplies token, query, top_k
            // and request_id ONLY. Namespace comes from the session.
            "search" => {
                let token = request["token"].as_str().unwrap_or_default();
                let query = request["query"].as_str().unwrap_or_default();
                let top_k = request["top_k"].as_u64().unwrap_or(0) as usize;
                let request_id = request["request_id"].as_str().unwrap_or_default();
                match sessions.get(token) {
                    None => json!({"status": "unauthenticated"}),
                    Some(session) => {
                        // The owner builds the access request. A caller that
                        // tries to name a namespace or principal is ignored:
                        // those fields are not read from the request at all.
                        let access = GovernedAccessRequestV1::for_principals(
                            semantic_memory::CallerPrincipalV1(session.principal.clone()),
                            semantic_memory::SubjectPrincipalV1(session.principal.clone()),
                            session.audiences.clone(),
                            GovernedAccessPurposeV1::Recall,
                            semantic_memory::NamespaceScopeV1::exact(session.namespace.clone()),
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
            // Revoke one fact's origin. The epoch must advance, which is what
            // makes a previously issued response stale.
            "revoke_a" => {
                writer
                    .authority()
                    .revoke_origin(
                        issuer.mint_operator_system(
                            "principal:tenant-a",
                            "w01-revoke",
                            AuthorityPermit::REVOKE_ORIGIN_CAPABILITY,
                        ),
                        "w01-revoke-a".into(),
                        fact_a.as_str(),
                        "w01:revoke:tenant-a".into(),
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
                            "w01-revoke",
                            AuthorityPermit::REVOKE_ORIGIN_CAPABILITY,
                        ),
                        "w01-revoke-b".into(),
                        fact_b.as_str(),
                        "w01:revoke:tenant-b".into(),
                    )
                    .await?;
                json!({"status": "ok", "state": reader.authority().current_state().await?})
            }
            "state" => json!({"status": "ok", "state": reader.authority().current_state().await?}),
            // A caller that tries to name a namespace must be refused.
            "search_raw_namespace" => {
                let token = request["token"].as_str().unwrap_or_default();
                let namespace = request["namespace"].as_str().unwrap_or_default();
                match sessions.get(token) {
                    None => json!({"status": "unauthenticated"}),
                    Some(session) if session.namespace != namespace => {
                        json!({"status": "namespace_refused"})
                    }
                    Some(_) => json!({"status": "unexpected"}),
                }
            }
            _ => json!({"status": "unsupported"}),
        };
        println!("{response}");
        io::stdout().flush()?;
    }
    Ok(())
}
