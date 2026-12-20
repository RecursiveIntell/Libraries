//! Gate 010: a generated coding-agent app must read the file the operator asked for,
//! through the registered repo-read tool, and leave a durable receipt linking the
//! request, the result and the run.
//!
//! The scaffold's provider is an explicit mock fixture. These tests therefore prove
//! (a) the fixture follows its documented `read <path>` grammar instead of a baked-in
//! target, and (b) the real tool sandbox decides what is readable. They do not prove
//! anything about a real model provider.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use aidens_app_kit::{AiDENsApp, AiDENsProfile};
use aidens_cli::scaffold_project;
use aidens_contracts::TurnFinalStateV1;
use std::collections::hash_map::RandomState;
use std::hash::{BuildHasher, Hasher};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

const REPO_READ: &str = "aidens:repo-read:1";

/// Unpredictable 32-hex-char token. Seeded by the OS through `RandomState`, so a
/// regression cannot pass by baking a constant into the fixture.
fn token() -> String {
    static N: AtomicU64 = AtomicU64::new(0);
    let n = N.fetch_add(1, Ordering::SeqCst);
    let mut out = String::new();
    for _ in 0..2 {
        let mut h = RandomState::new().build_hasher();
        h.write_u64(n);
        h.write_u128(
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos(),
        );
        out.push_str(&format!("{:016x}", h.finish()));
    }
    out
}

struct Fixture {
    root: PathBuf,
    app_dir: PathBuf,
}

impl Fixture {
    fn new() -> Self {
        let root = std::env::temp_dir().join(format!("aidens-gate010-{}", token()));
        std::fs::create_dir_all(&root).unwrap();
        let summary = scaffold_project(AiDENsProfile::CodingAgent, "gate-app", &root).unwrap();
        Self {
            root,
            app_dir: summary.app_dir,
        }
    }

    fn run(&self, prompt: &str) -> anyhow::Result<aidens_runner::AiDENsRunOutput> {
        let config = self.app_dir.join("aidens.toml");
        let rt = tokio::runtime::Runtime::new().unwrap();
        rt.block_on(async {
            let app = AiDENsApp::from_config(config.display().to_string())
                .build()
                .await?;
            app.run_once(prompt).await
        })
    }

    fn ndjson(&self) -> String {
        std::fs::read_to_string(
            self.app_dir
                .join("target/aidens-receipts/gate-app/canonical-receipts.ndjson"),
        )
        .unwrap_or_default()
    }

    /// The durable run-report record for `run_id`, read back from disk.
    fn durable_run_report(&self, run_id: &str) -> Option<serde_json::Value> {
        self.ndjson()
            .lines()
            .filter_map(|l| serde_json::from_str::<serde_json::Value>(l).ok())
            .find(|rec| {
                rec["schema_name"] == "run-report-v1" && rec["body"]["context"]["run_id"] == run_id
            })
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

fn append(path: &Path, line: &str) {
    use std::io::Write;
    let mut f = std::fs::OpenOptions::new().append(true).open(path).unwrap();
    writeln!(f, "\n{line}").unwrap();
}

/// Assert every observable link for one successful governed read of `rel`.
fn assert_governed_read(fx: &Fixture, rel: &str, out: &aidens_runner::AiDENsRunOutput) {
    let report = &out.receipt;
    assert_eq!(report.tool_call_requests.len(), 1, "exactly one tool call");
    let req = &report.tool_call_requests[0];
    assert_eq!(req.tool_id, REPO_READ);
    assert_eq!(
        req.input["path"], rel,
        "tool input path is the requested path"
    );
    assert_eq!(report.tool_call_results.len(), 1);
    let res = &report.tool_call_results[0];
    assert!(
        res.succeeded,
        "read of {rel} failed: {:?}",
        res.reason_codes
    );
    assert_eq!(res.call_id, req.call_id, "result links to its request");
    assert_eq!(report.tool_invocation_receipts.len(), 1);
    assert_eq!(
        res.invocation_receipt_id, report.tool_invocation_receipts[0].receipt_id,
        "result links to its invocation receipt"
    );
    // Independent observation: bytes on disk now == bytes the tool returned.
    let on_disk = std::fs::read_to_string(fx.app_dir.join(rel)).unwrap();
    assert_eq!(
        res.output.as_ref().unwrap()["content"].as_str().unwrap(),
        on_disk,
        "tool returned the exact bytes of {rel}"
    );
    assert_eq!(out.turn_receipt.final_state, TurnFinalStateV1::FinalOutput);
    // Durable receipt, read back from disk, for THIS run.
    let run_id = report.context.run_id.to_string();
    let rec = fx
        .durable_run_report(&run_id)
        .unwrap_or_else(|| panic!("no durable run-report-v1 for run {run_id}"));
    assert_eq!(rec["body"]["tool_call_requests"][0]["input"]["path"], rel);
    assert_eq!(rec["body"]["tool_call_requests"][0]["tool_id"], REPO_READ);
    assert_eq!(rec["body"]["tool_call_results"][0]["succeeded"], true);
}

#[test]
fn each_requested_file_is_the_file_read_and_never_another() {
    let fx = Fixture::new();
    let (m, r, t) = (token(), token(), token());
    append(&fx.app_dir.join("Cargo.toml"), &format!("# {m}"));
    append(&fx.app_dir.join("README.md"), &r);
    let third = format!("scratch-{}/note-{}.txt", token(), token());
    std::fs::create_dir_all(fx.app_dir.join(&third).parent().unwrap()).unwrap();
    std::fs::write(fx.app_dir.join(&third), format!("third-file {t}\n")).unwrap();

    let cases = [
        ("Cargo.toml", &m, [&r, &t]),
        ("README.md", &r, [&m, &t]),
        (third.as_str(), &t, [&m, &r]),
    ];
    for (rel, own, others) in cases {
        let out = fx.run(&format!("read {rel}")).unwrap();
        assert!(
            out.text.contains(own.as_str()),
            "{rel}: own sentinel missing: {}",
            out.text
        );
        for other in others {
            assert!(
                !out.text.contains(other.as_str()),
                "{rel}: leaked another file's bytes"
            );
        }
        assert_governed_read(&fx, rel, &out);
    }
}

#[test]
fn changed_contents_are_read_fresh_each_time() {
    let fx = Fixture::new();
    let rel = format!("data-{}.txt", token());
    for _ in 0..2 {
        let body = format!("value {}\n", token());
        std::fs::write(fx.app_dir.join(&rel), &body).unwrap();
        let out = fx.run(&format!("read {rel}")).unwrap();
        assert!(out.text.contains(body.trim()), "{}", out.text);
        assert_governed_read(&fx, &rel, &out);
    }
}

#[test]
fn empty_or_unrecognised_requests_do_not_read_anything() {
    let fx = Fixture::new();
    let secret = token();
    append(&fx.app_dir.join("README.md"), &secret);
    for prompt in [
        "",
        "   ",
        "read",
        "read   ",
        "summarise README.md",
        "please read README.md",
    ] {
        match fx.run(prompt) {
            Err(_) => {}
            Ok(out) => {
                assert!(
                    !out.text.contains(&secret),
                    "prompt {prompt:?} returned file bytes: {}",
                    out.text
                );
                assert!(
                    out.receipt.tool_call_results.iter().all(|r| !r.succeeded),
                    "prompt {prompt:?} produced a successful tool call"
                );
            }
        }
    }
}

#[test]
fn absent_traversal_absolute_and_symlink_paths_never_return_outside_bytes() {
    let fx = Fixture::new();
    let outside_secret = token();
    let outside = fx.root.join(format!("outside-{}.txt", token()));
    std::fs::write(&outside, format!("{outside_secret}\n")).unwrap();
    let mut attempts = vec![
        format!("absent-{}.txt", token()),
        format!("../{}", outside.file_name().unwrap().to_string_lossy()),
        outside.display().to_string(),
    ];
    #[cfg(unix)]
    {
        let link = format!("link-{}", token());
        std::os::unix::fs::symlink(&outside, fx.app_dir.join(&link)).unwrap();
        attempts.push(link);
    }
    for rel in &attempts {
        let out = fx.run(&format!("read {rel}"));
        match out {
            Err(_) => {}
            Ok(out) => {
                assert!(
                    !out.text.contains(&outside_secret),
                    "{rel}: escaped the sandbox"
                );
                assert!(
                    out.receipt.tool_call_results.iter().all(|r| !r.succeeded),
                    "{rel}: a read reported success"
                );
                assert_ne!(
                    out.turn_receipt.final_state,
                    TurnFinalStateV1::FinalOutput,
                    "{rel}: refusal must not look like a normal final answer"
                );
            }
        }
    }
    assert!(
        !fx.ndjson().contains(&outside_secret),
        "outside bytes reached the durable receipt store"
    );
}

#[test]
fn generated_main_takes_the_request_from_argv_and_does_not_read_files_itself() {
    let fx = Fixture::new();
    let main = std::fs::read_to_string(fx.app_dir.join("src/main.rs")).unwrap();
    assert!(
        main.contains("std::env::args"),
        "main.rs must take the request from argv"
    );
    assert!(
        !main.contains("run_once(\"read"),
        "main.rs must not hard-code a request"
    );
    assert!(
        main.contains("TurnFinalStateV1::FinalOutput"),
        "main.rs must exit nonzero unless the turn reached FinalOutput"
    );
    assert!(
        !main.contains("std::fs") && !main.contains("read_to_string"),
        "reads must go through the registered tool, not the template"
    );
}
