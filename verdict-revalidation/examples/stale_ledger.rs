//! JSON-lines driver for the real `RevalidatingLedger`, always contained.
//!
//! One request per line: `{"op":"evaluate"|"rerun","project":..,"patch":..,
//! "deps":[{"path":..,"kind":"read"|"closure"|"requirement"}]}`, `{"op":"restart"}` (keeps the
//! hash-chained entries, loses the in-memory snapshots) or `{"op":"entries"}`.
//! There is no unsandboxed mode: without a container runtime the owner refuses.
#![allow(clippy::expect_used, clippy::unwrap_used)]

use agent_graph::applicability::DependencyKind;
use llm_patch_loop::LoopConfig;
use patch_verdict_ledger::{Outcome, VerdictLedger};
use serde_json::{json, Value};
use std::io::{BufRead, Write};
use std::path::{Path, PathBuf};
use verdict_revalidation::{DeclaredDep, RevalidatingLedger, RevalidationReport};

fn outcome(o: &Outcome) -> Value {
    match o {
        Outcome::Passed => json!("passed"),
        Outcome::Failed { effect_hashes } => json!({"failed": effect_hashes.len()}),
        Outcome::Rejected(why) => json!({"rejected": why}),
    }
}

fn report(r: &RevalidationReport) -> Value {
    json!({"key": r.key.to_string(), "graph_decision": format!("{:?}", r.graph_decision),
        "prior_outcome": outcome(&r.prior_outcome), "reasons": r.reasons.iter().map(|x| format!("{x:?}")).collect::<Vec<_>>(),
        "changed_inputs": r.changed_inputs, "fresh_outcome": r.fresh_outcome.as_ref().map(outcome),
        "requires_rerun": r.requires_rerun})
}

fn deps(v: &Value) -> Vec<DeclaredDep> {
    v.as_array()
        .map(|a| {
            a.iter()
                .map(|d| DeclaredDep {
                    path: PathBuf::from(d["path"].as_str().unwrap()),
                    kind: match d["kind"].as_str() {
                        Some("read") => DependencyKind::ReadFootprint,
                        Some("closure") => DependencyKind::Closure,
                        Some("requirement") => DependencyKind::Requirement,
                        other => panic!("unknown dependency kind {other:?}"),
                    },
                })
                .collect()
        })
        .unwrap_or_default()
}

#[tokio::main]
async fn main() {
    let image = std::env::args().nth(1).expect("usage: stale_ledger IMAGE");
    let config = LoopConfig::container(check_runner::BackendConfig {
        mode: "sealed_local".into(),
        execution_backend_preference: "container".into(),
        container_runtime_preference: "podman".into(),
        sealed_allow_host_backend: false,
        rust_image: image,
        command_timeout_secs: 30,
        memory_limit: "512m".into(),
        cpu_limit: "1".into(),
    });
    let mut ledger = RevalidatingLedger::default();
    for line in std::io::stdin().lock().lines() {
        let req: Value = serde_json::from_str(&line.unwrap()).expect("one JSON request per line");
        let out = match req["op"].as_str() {
            Some(op @ ("evaluate" | "rerun")) => {
                let project = Path::new(req["project"].as_str().unwrap());
                let (patch, d) = (req["patch"].as_str().unwrap(), deps(&req["deps"]));
                let r = if op == "evaluate" {
                    ledger.evaluate(project, patch, &d, &config).await
                } else {
                    ledger.rerun(project, patch, &d, &config).await
                };
                r.map_or_else(|e| json!({"error": e.to_string()}), |r| report(&r))
            }
            Some("restart") => {
                let entries = std::mem::take(&mut ledger.ledger.entries);
                let n = entries.len();
                ledger = RevalidatingLedger::default();
                ledger.ledger = VerdictLedger::from_entries(entries).expect("verified chain");
                json!({"restarted_with_entries": n})
            }
            Some("entries") => json!({"entries": ledger.ledger.entries}),
            other => json!({"error": format!("unknown op {other:?}")}),
        };
        println!("{out}");
        std::io::stdout().flush().unwrap();
    }
}
